//! Watch <-> Phone sync state machine, CanopusConnect transport, and WAV export.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

use crate::astrobox::psys_host_v4::{
    canopusconnect::{self, Payload},
    device,
    dialog::{self, FilterConfig},
    timer,
};
use crate::control;
use crate::persist::{self, FsPersistStore, PersistStore, StoredSegment};
use crate::transfer::Transfer;
use crate::wire;

pub const MODULE_ID: &str = "daily_record";
pub const SYNC_TIMER_PAYLOAD: &str = "daily_record_sync_tick";
pub const SEGMENTS_DIR: &str = "/data/segments";

static PERSIST: LazyLock<FsPersistStore> =
    LazyLock::new(|| FsPersistStore::new(persist::DEFAULT_PERSIST_ROOT));
static LISTENING: Mutex<Option<HashSet<String>>> = Mutex::new(None);
static STATE: Mutex<Option<SyncState>> = Mutex::new(None);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub addr: String,
    pub name: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListAwait {
    Hello,
    Page,
}

struct ListSession {
    addr: String,
    transfer_id: u64,
    request: u32,
    cursor: u32,
    pending_request: u32,
    pending_frame: Vec<u8>,
    retries: u8,
    entries: Vec<control::Entry>,
    awaiting: ListAwait,
}

struct ActiveTransfer {
    addr: String,
    entry: control::Entry,
    transfer: Transfer,
    timer_gen: u64,
}

pub struct SyncState {
    pub root: Option<String>,
    pub devices: Vec<DeviceInfo>,
    pub selected_addr: String,
    pub watch_entries: Vec<control::Entry>,
    pub status: String,
    pub last_error: Option<String>,
    pub syncing: bool,
    pub exporting: bool,
    pub current_seq: Option<u64>,
    pub current_bytes_done: u32,
    pub current_bytes_total: u32,
    list_session: Option<ListSession>,
    active_transfer: Option<ActiveTransfer>,
    active_transfer_id: u64,
    active_request: u32,
    queue: Vec<control::Entry>,
    timer_gen: u64,
}

impl SyncState {
    fn new() -> Self {
        Self {
            root: None,
            devices: Vec::new(),
            selected_addr: String::new(),
            watch_entries: Vec::new(),
            status: "Ready".to_string(),
            last_error: None,
            syncing: false,
            exporting: false,
            current_seq: None,
            current_bytes_done: 0,
            current_bytes_total: 0,
            list_session: None,
            active_transfer: None,
            active_transfer_id: 0,
            active_request: 1,
            queue: Vec::new(),
            timer_gen: 0,
        }
    }
}

pub fn with_state<R>(f: impl FnOnce(&mut SyncState) -> R) -> R {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(SyncState::new);
    f(state)
}

pub fn downloaded_segments() -> Vec<StoredSegment> {
    PERSIST.list_segments()
}

pub fn has_downloaded(id: &[u8; 16]) -> bool {
    PERSIST.has_segment(id)
}

fn rand_u64() -> u64 {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    let v = u64::from_le_bytes(b);
    if v == 0 { 1 } else { v }
}

fn hex_id(id: &[u8; 16]) -> String {
    id.iter().map(|b| format!("{b:02x}")).collect()
}

pub async fn refresh_devices() {
    let devices = device::get_connected_device_list()
        .await
        .into_iter()
        .map(|d| DeviceInfo {
            addr: d.addr,
            name: d.name,
        })
        .collect::<Vec<_>>();
    let known: HashSet<String> = devices.iter().map(|d| d.addr.clone()).collect();
    with_state(|s| {
        s.devices = devices;
        if !s.devices.iter().any(|d| d.addr == s.selected_addr) {
            s.selected_addr = s.devices.first().map(|d| d.addr.clone()).unwrap_or_default();
            s.watch_entries.clear();
            s.list_session = None;
            s.active_transfer = None;
            s.queue.clear();
            s.syncing = false;
        }
    });
    if let Ok(mut guard) = LISTENING.lock() {
        if let Some(set) = guard.as_mut() {
            set.retain(|addr| known.contains(addr));
        }
    }
}

async fn ensure_listening(addr: &str) -> Result<(), String> {
    let already = LISTENING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|set| set.contains(addr));
    if already {
        return Ok(());
    }
    canopusconnect::listen(addr.to_string(), MODULE_ID.to_string()).await?;
    LISTENING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashSet::new)
        .insert(addr.to_string());
    Ok(())
}

async fn send_frame(addr: &str, bytes: Vec<u8>) -> Result<(), String> {
    if bytes.len() > 480 {
        return Err("frame exceeds 480 bytes".to_string());
    }
    canopusconnect::send(addr.to_string(), MODULE_ID.to_string(), Payload::Binary(bytes)).await
}

fn schedule_timer() {
    let _ = timer::set_timeout(1500, SYNC_TIMER_PAYLOAD);
}

pub async fn start_sync() {
    let addr = with_state(|s| s.selected_addr.clone());
    if addr.is_empty() {
        with_state(|s| {
            s.last_error = Some("No connected device selected".to_string());
            s.status = "No device connected".to_string();
        });
        return;
    }

    if let Err(e) = ensure_listening(&addr).await {
        with_state(|s| {
            s.last_error = Some(format!("listen failed: {e}"));
            s.status = "Connect listen failed".to_string();
            s.syncing = false;
        });
        return;
    }

    let transfer_id = rand_u64();
    let frame = wire::Frame {
        opcode: 1,
        transfer: transfer_id,
        request: 1,
        segment: 0,
        offset: 0,
        flags: 0,
        payload: control::hello(),
    };
    let Ok(bytes) = wire::encode(&frame) else {
        return;
    };

    with_state(|s| {
        s.syncing = true;
        s.last_error = None;
        s.status = "Connecting to watch...".to_string();
        s.active_transfer = None;
        s.queue.clear();
        s.current_seq = None;
        s.current_bytes_done = 0;
        s.current_bytes_total = 0;
        s.timer_gen = s.timer_gen.wrapping_add(1);
        s.list_session = Some(ListSession {
            addr: addr.clone(),
            transfer_id,
            request: 2,
            cursor: 0,
            pending_request: 1,
            pending_frame: bytes.clone(),
            retries: 0,
            entries: Vec::new(),
            awaiting: ListAwait::Hello,
        });
    });

    if let Err(e) = send_frame(&addr, bytes).await {
        with_state(|s| {
            s.list_session = None;
            s.syncing = false;
            s.last_error = Some(format!("send HELLO failed: {e}"));
            s.status = "Send failed".to_string();
        });
        return;
    }
    schedule_timer();
}

pub async fn on_message(addr: &str, module: &str, payload: Payload) {
    if module != MODULE_ID {
        return;
    }
    let Payload::Binary(bytes) = payload else {
        return;
    };
    let Ok(frame) = wire::decode(&bytes) else {
        return;
    };

    enum NextAction {
        None,
        Send(String, Vec<u8>),
        StartNextTransfer,
    }

    let action = with_state(|s| -> NextAction {
        if let Some(ls) = &mut s.list_session {
            if ls.addr != addr || frame.transfer != ls.transfer_id || frame.request != ls.pending_request {
                return NextAction::None;
            }
            if frame.opcode == 255 {
                let msg = match control::error(&frame.payload) {
                    Ok((_, 2)) => "Watch export disabled or unverified".to_string(),
                    Ok((op, code)) => format!("Watch error op={op} code={code}"),
                    Err(_) => "Watch protocol error".to_string(),
                };
                s.list_session = None;
                s.syncing = false;
                s.last_error = Some(msg.clone());
                s.status = msg;
                return NextAction::None;
            }
            match ls.awaiting {
                ListAwait::Hello if frame.opcode == 129 => {
                    match control::caps(&frame.payload) {
                        Ok(true) => {
                            let req = ls.request;
                            ls.request = ls.request.saturating_add(1);
                            ls.pending_request = req;
                            ls.awaiting = ListAwait::Page;
                            ls.retries = 0;
                            let next_frame = wire::Frame {
                                opcode: 2,
                                transfer: ls.transfer_id,
                                request: req,
                                segment: 0,
                                offset: 0,
                                flags: 0,
                                payload: control::list(0),
                            };
                            if let Ok(encoded) = wire::encode(&next_frame) {
                                ls.pending_frame = encoded.clone();
                                s.status = "Listing recordings...".to_string();
                                return NextAction::Send(addr.to_string(), encoded);
                            }
                        }
                        Ok(false) => {
                            s.list_session = None;
                            s.syncing = false;
                            s.last_error = Some("Watch export disabled".to_string());
                            s.status = "Enable export on watch first".to_string();
                        }
                        Err(_) => {
                            s.list_session = None;
                            s.syncing = false;
                            s.last_error = Some("Invalid CAPS from watch".to_string());
                            s.status = "Protocol error".to_string();
                        }
                    }
                    return NextAction::None;
                }
                ListAwait::Page if frame.opcode == 130 => {
                    let Ok((next_cursor, entries)) = control::page(&frame.payload) else {
                        s.list_session = None;
                        s.syncing = false;
                        s.last_error = Some("Invalid PAGE from watch".to_string());
                        s.status = "Protocol error".to_string();
                        return NextAction::None;
                    };
                    ls.entries.extend(entries);
                    if next_cursor != 0 {
                        ls.cursor = next_cursor;
                        let req = ls.request;
                        ls.request = ls.request.saturating_add(1);
                        ls.pending_request = req;
                        ls.retries = 0;
                        let next_frame = wire::Frame {
                            opcode: 2,
                            transfer: ls.transfer_id,
                            request: req,
                            segment: 0,
                            offset: 0,
                            flags: 0,
                            payload: control::list(next_cursor),
                        };
                        if let Ok(encoded) = wire::encode(&next_frame) {
                            ls.pending_frame = encoded.clone();
                            return NextAction::Send(addr.to_string(), encoded);
                        }
                        return NextAction::None;
                    } else {
                        let mut listed = ls.entries.clone();
                        listed.sort_by_key(|e| (e.session, e.seq));
                        s.active_transfer_id = ls.transfer_id;
                        s.active_request = ls.request;
                        s.list_session = None;
                        s.watch_entries = listed.clone();
                        s.queue = listed
                            .into_iter()
                            .filter(|e| !PERSIST.has_segment(&e.id))
                            .collect();
                        if s.queue.is_empty() {
                            s.syncing = false;
                            s.status = format!("Up to date ({} segments)", s.watch_entries.len());
                            return NextAction::None;
                        }
                        return NextAction::StartNextTransfer;
                    }
                }
                _ => return NextAction::None,
            }
        }

        if let Some(at) = &mut s.active_transfer {
            if at.addr != addr || frame.transfer != wire::decode(&bytes).map(|f| f.transfer).unwrap_or(0) {
                return NextAction::None;
            }
            match at.transfer.receive(&bytes) {
                Ok(()) => {
                    let (done, total) = at.transfer.bytes_progress();
                    s.current_bytes_done = done;
                    s.current_bytes_total = total;
                    if at.transfer.is_done() {
                        let entry = at.entry.clone();
                        let id_hex = hex_id(&entry.id);
                        let wav_path = PathBuf::from(SEGMENTS_DIR).join(format!("{id_hex}-1.wav"));
                        match std::fs::read(&wav_path) {
                            Ok(wav_bytes) => {
                                if let Err(e) = PERSIST.put_segment(StoredSegment {
                                    id: entry.id,
                                    session: entry.session,
                                    seq: entry.seq,
                                    start_ms: entry.start_ms,
                                    duration_ms: entry.duration_ms,
                                    wav_bytes,
                                }) {
                                    s.last_error = Some(format!("Persist segment failed: {e}"));
                                } else {
                                    let _ = std::fs::remove_file(&wav_path);
                                }
                            }
                            Err(e) => {
                                s.last_error = Some(format!("Read cached WAV failed: {e}"));
                            }
                        }
                        s.active_request = at.transfer.next_request_id();
                        s.active_transfer = None;
                        if s.last_error.is_some() {
                            s.status = "Persist failed".to_string();
                        }
                        return NextAction::StartNextTransfer;
                    }
                    match at.transfer.next() {
                        Ok(next_bytes) => {
                            at.timer_gen = at.timer_gen.wrapping_add(1);
                            return NextAction::Send(addr.to_string(), next_bytes);
                        }
                        Err(e) => {
                            let _ = at.transfer.cancel();
                            s.active_transfer = None;
                            s.syncing = false;
                            s.last_error = Some(format!("Transfer next failed: {e}"));
                            s.status = "Transfer failed".to_string();
                        }
                    }
                }
                Err("busy") => {
                    // Backpressure/busy: wait for timer tick to retry.
                    s.status = format!("Watch busy (segment {})...", at.entry.seq);
                }
                Err("stale") => {}
                Err(e) => {
                    let _ = at.transfer.cancel();
                    s.active_transfer = None;
                    s.syncing = false;
                    s.last_error = Some(format!("Transfer error: {e}"));
                    s.status = format!("Transfer error: {e}");
                }
            }
        }
        NextAction::None
    });

    match action {
        NextAction::None => {}
        NextAction::Send(target_addr, out) => {
            if let Err(e) = send_frame(&target_addr, out).await {
                with_state(|s| {
                    s.syncing = false;
                    s.list_session = None;
                    s.active_transfer = None;
                    s.last_error = Some(format!("send failed: {e}"));
                    s.status = "Send failed".to_string();
                });
            } else {
                schedule_timer();
            }
        }
        NextAction::StartNextTransfer => {
            start_next_transfer().await;
        }
    }
}

async fn start_next_transfer() {
    let next = with_state(|s| -> Option<(String, control::Entry, Vec<u8>)> {
        if s.queue.is_empty() {
            s.syncing = false;
            s.current_seq = None;
            s.current_bytes_done = 0;
            s.current_bytes_total = 0;
            if s.last_error.is_none() {
                s.status = format!("Synced {} segments", PERSIST.list_segments().len());
            }
            return None;
        }
        let entry = s.queue.remove(0);
        let root = PathBuf::from(SEGMENTS_DIR);
        let _ = std::fs::create_dir_all(&root);
        cleanup_staging_for_id(&root, &entry.id);
        let xfer_id = if s.active_transfer_id != 0 { s.active_transfer_id } else { rand_u64() };
        let req_id = if s.active_request != 0 { s.active_request } else { 1 };
        let mut transfer = match Transfer::new_listed(root, entry.id, xfer_id, req_id, entry.session, entry.seq) {
            Ok(t) => t,
            Err(e) => {
                s.syncing = false;
                s.last_error = Some(format!("Transfer init failed: {e}"));
                s.status = "Transfer init failed".to_string();
                return None;
            }
        };
        let first_bytes = match transfer.next() {
            Ok(b) => b,
            Err(e) => {
                s.syncing = false;
                s.last_error = Some(format!("Transfer start failed: {e}"));
                s.status = "Transfer start failed".to_string();
                return None;
            }
        };
        let addr = s.selected_addr.clone();
        s.current_seq = Some(entry.seq);
        s.current_bytes_done = 0;
        s.current_bytes_total = u32::try_from(entry.bytes).unwrap_or(0);
        s.status = format!("Downloading segment #{}...", entry.seq);
        s.timer_gen = s.timer_gen.wrapping_add(1);
        let tgen = s.timer_gen;
        s.active_transfer = Some(ActiveTransfer {
            addr: addr.clone(),
            entry: entry.clone(),
            transfer,
            timer_gen: tgen,
        });
        Some((addr, entry, first_bytes))
    });

    if let Some((addr, _, bytes)) = next {
        if let Err(e) = send_frame(&addr, bytes).await {
            with_state(|s| {
                s.syncing = false;
                s.active_transfer = None;
                s.last_error = Some(format!("send failed: {e}"));
                s.status = "Send failed".to_string();
            });
        } else {
            schedule_timer();
        }
    }
}

pub async fn on_timer_tick() {
    let retry = with_state(|s| -> Option<(String, Vec<u8>)> {
        if let Some(ls) = &mut s.list_session {
            if ls.retries >= 3 {
                s.list_session = None;
                s.syncing = false;
                s.last_error = Some("Watch list timed out".to_string());
                s.status = "Watch timed out".to_string();
                return None;
            }
            ls.retries += 1;
            return Some((ls.addr.clone(), ls.pending_frame.clone()));
        }
        if let Some(at) = &mut s.active_transfer {
            match at.transfer.retry() {
                Ok(bytes) => return Some((at.addr.clone(), bytes)),
                Err(_) => {
                    let _ = at.transfer.cancel();
                    s.active_transfer = None;
                    s.syncing = false;
                    s.last_error = Some("Transfer timed out".to_string());
                    s.status = "Transfer timed out".to_string();
                }
            }
        }
        None
    });

    if let Some((addr, bytes)) = retry {
        if send_frame(&addr, bytes).await.is_ok() {
            schedule_timer();
        } else {
            with_state(|s| {
                s.syncing = false;
                s.list_session = None;
                s.active_transfer = None;
                s.status = "Retry send failed".to_string();
            });
        }
    }
}

pub async fn export_stitched_wav() {
    let segs = PERSIST.list_segments();
    if segs.is_empty() {
        with_state(|s| {
            s.last_error = Some("No downloaded segments to export".to_string());
            s.status = "Sync recordings before exporting".to_string();
        });
        return;
    }
    let refs: Vec<&[u8]> = segs.iter().map(|s| s.wav_bytes.as_slice()).collect();
    let wav = match persist::stitch_wav_segments(&refs) {
        Ok(w) => w,
        Err(e) => {
            with_state(|s| {
                s.last_error = Some(e.clone());
                s.status = format!("Stitch failed: {e}");
            });
            return;
        }
    };
    export_wav_bytes("daily_record_stitched.wav", wav).await;
}

pub async fn export_single_wav(id: [u8; 16]) {
    let Some(seg) = PERSIST.get_segment(&id) else {
        with_state(|s| {
            s.last_error = Some("Segment not downloaded yet".to_string());
            s.status = "Segment not downloaded".to_string();
        });
        return;
    };
    let filename = format!("daily_record_seg_{}.wav", seg.seq);
    export_wav_bytes(&filename, seg.wav_bytes).await;
}

async fn export_wav_bytes(default_name: &str, wav_bytes: Vec<u8>) {
    with_state(|s| {
        s.exporting = true;
        s.last_error = None;
        s.status = format!("Saving {default_name}...");
    });
    let session = match dialog::save_file_start(FilterConfig {
        multiple: false,
        extensions: vec!["wav".to_string()],
        default_directory: String::new(),
        default_file_name: default_name.to_string(),
    })
    .await
    {
        Ok(s) => s,
        Err(e) => {
            with_state(|s| {
                s.exporting = false;
                s.last_error = Some(format!("Save dialog cancelled/failed: {e}"));
                s.status = "Export cancelled".to_string();
            });
            return;
        }
    };

    for chunk in wav_bytes.chunks(65_536) {
        if let Err(e) = dialog::save_file_write_chunk(session.session_id, chunk.to_vec()).await {
            dialog::save_file_abort(session.session_id).await;
            with_state(|s| {
                s.exporting = false;
                s.last_error = Some(format!("Write chunk failed: {e}"));
                s.status = "Export write failed".to_string();
            });
            return;
        }
    }

    match dialog::save_file_finish(session.session_id).await {
        Ok(()) => {
            with_state(|s| {
                s.exporting = false;
                s.status = format!("Exported {} ({} B)", session.name, wav_bytes.len());
            });
        }
        Err(e) => {
            with_state(|s| {
                s.exporting = false;
                s.last_error = Some(format!("Save finish failed: {e}"));
                s.status = "Export finish failed".to_string();
            });
        }
    }
}

fn cleanup_staging_for_id(root: &std::path::Path, id: &[u8; 16]) {
    let prefix = format!("{}-", hex_id(id));
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if name.starts_with(&prefix) && (name.ends_with(".part") || name.ends_with(".wav")) {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_staging_for_id_removes_only_matching_part_and_wav() {
        let mut r = [0u8; 4];
        let _ = getrandom::fill(&mut r);
        let dir = std::env::temp_dir().join(format!(
            "daily-record-sync-stage-{}-{:08x}",
            std::process::id(),
            u32::from_le_bytes(r)
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let id_a = [0xaa; 16];
        let id_b = [0xbb; 16];
        let hex_a = hex_id(&id_a);
        let hex_b = hex_id(&id_b);

        std::fs::write(dir.join(format!("{hex_a}-1.part")), b"partial").unwrap();
        std::fs::write(dir.join(format!("{hex_a}-1.wav")), b"stale-wav").unwrap();
        std::fs::write(dir.join(format!("{hex_b}-1.part")), b"other").unwrap();
        std::fs::write(dir.join("keep.txt"), b"keep").unwrap();

        cleanup_staging_for_id(&dir, &id_a);

        assert!(!dir.join(format!("{hex_a}-1.part")).exists());
        assert!(!dir.join(format!("{hex_a}-1.wav")).exists());
        assert!(dir.join(format!("{hex_b}-1.part")).exists());
        assert!(dir.join("keep.txt").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
