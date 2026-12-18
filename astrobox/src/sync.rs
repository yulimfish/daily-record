//! Watch <-> Phone sync state machine, CanopusConnect transport, and WAV export.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use crate::astrobox::psys_host_v4::{
    canopusconnect::{self, Payload},
    device,
    dialog::{self, FilterConfig},
    timer,
};
use crate::control;
use crate::persist::{self, FsPersistStore, PersistStore, StoredSegment};
use crate::transfer::{ReceiveError, Transfer};
use crate::wire;

pub const MODULE_ID: &str = "daily_record";
pub const SYNC_TIMER_PAYLOAD: &str = "daily_record_sync_tick";
pub const SEGMENTS_DIR: &str = "/data/segments";
pub const RETRY_TIMEOUT_MS: u64 = 1_500;
pub const AUTO_SYNC_INTERVAL_MS: u64 = 10_000;
const MAX_BATCH_ROUNDS: u32 = 512;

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
    reused_session: bool,
    entries: Vec<control::Entry>,
    awaiting: ListAwait,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TimerMode {
    None,
    Retry,
    AutoSync,
}

#[derive(Debug, PartialEq, Eq)]
enum NextAction {
    None,
    Send(String, Vec<u8>),
    StartNextTransfer,
    SyncFinished,
}

#[derive(Debug, PartialEq, Eq)]
enum TimerTickAction {
    None,
    SendRetry(String, Vec<u8>),
    RetryExhausted,
    TriggerAutoSync,
    RescheduleAutoSync,
}

struct ActiveTransfer {
    addr: String,
    entry: control::Entry,
    transfer: Transfer,
    timer_gen: u64,
    persisted: bool,
}

impl ActiveTransfer {
    fn validate_selected(&mut self, store: &dyn PersistStore) -> Result<(), String> {
        let Some((manifest, digest)) = self.transfer.selected_manifest() else { return Ok(()) };
        // Daily Record v1 publishes exactly one independent WAV per object.
        let [part] = manifest.segments.as_slice() else { return Err("invalid v1 segment count".into()) };
        let pcm16_size = part.frames.checked_mul(2).and_then(|n| n.checked_add(44));
        let adpcm2_size = (part.rate == crate::adpcm2::ADPCM2_RATE_HZ
            && part.frames % crate::adpcm2::BLOCK_SAMPLES as u64 == 0)
            .then(|| {
                (part.frames / crate::adpcm2::BLOCK_SAMPLES as u64)
                    .checked_mul(crate::adpcm2::BLOCK_BYTES as u64)
                    .and_then(|n| n.checked_add(44))
            })
            .flatten();
        if manifest.start_ms != self.entry.start_ms || u64::from(part.bytes) != self.entry.bytes
            || part.bytes as usize > persist::MAX_SEGMENT_BYTES
            || !matches!(part.rate, 8_000 | 16_000) || part.channels != 1
            || (pcm16_size != Some(self.entry.bytes) && adpcm2_size != Some(self.entry.bytes))
            || self.entry.duration_ms != part.frames.saturating_mul(1000) / u64::from(part.rate)
            || self.entry.interrupted != (manifest.reason != 0) {
            return Err("LIST and WAV manifest disagree".into());
        }
        if let Some(seg) = store.get_segment(&self.entry.id) {
            if !self.matches_recording(&seg) {
                return Err("saved recording changed".into());
            }
            store.verify_existing(&self.entry.id, &digest)?;
            self.transfer.resume_verified_commit()?;
            self.persisted = true;
        } else if store.has_segment(&self.entry.id) {
            return Err("saved recording is missing or damaged".into());
        }
        Ok(())
    }

    fn matches_recording(&self, seg: &StoredSegment) -> bool {
        let Some((manifest, _)) = self.transfer.selected_manifest() else { return false };
        seg.id == self.entry.id && seg.session == self.entry.session && seg.seq == self.entry.seq
            && seg.start_ms == self.entry.start_ms && seg.duration_ms == self.entry.duration_ms
            && seg.wav_bytes.len() as u64 == self.entry.bytes && persist::is_valid_wav(&seg.wav_bytes)
            && crate::storage::sha256(&seg.wav_bytes) == manifest.segments[0].hash
    }

    fn persist_staged(&self, store: &dyn PersistStore, dir: &Path) -> Result<(), String> {
        use std::io::Read;
        let (_, digest) = self.transfer.selected_manifest().ok_or("missing manifest")?;
        let path = dir.join(format!("{}-1.wav", hex_id(&self.entry.id)));
        let mut wav_bytes = Vec::with_capacity(self.entry.bytes as usize);
        std::fs::File::open(path).and_then(|file| file.take(self.entry.bytes + 1).read_to_end(&mut wav_bytes))
            .map_err(|e| format!("Read staged WAV failed: {e}"))?;
        let seg = StoredSegment {
            id: self.entry.id, session: self.entry.session, seq: self.entry.seq,
            start_ms: self.entry.start_ms, duration_ms: self.entry.duration_ms, wav_bytes,
        };
        if !self.matches_recording(&seg) { return Err("invalid staged WAV".into()); }
        store.put_verified(seg, digest)?;
        if !store.get_segment(&self.entry.id).is_some_and(|s| self.matches_recording(&s)) {
            return Err("persist verification failed".into());
        }
        Ok(())
    }
}

pub struct SyncState {
    pub root: Option<String>,
    pub devices: Vec<DeviceInfo>,
    pub selected_addr: String,
    pub watch_entries: Vec<control::Entry>,
    pub status: String,
    pub last_error: Option<String>,
    pub syncing: bool,
    pub auto_sync: bool,
    pub exporting: bool,
    pub current_seq: Option<u64>,
    pub current_bytes_done: u32,
    pub current_bytes_total: u32,
    list_session: Option<ListSession>,
    active_transfer: Option<ActiveTransfer>,
    active_transfer_id: u64,
    active_request: u32,
    hello_probe: Option<(u64, u32)>,
    queue: Vec<control::Entry>,
    timer_gen: u64,
    timer_id: Option<u64>,
    timer_mode: TimerMode,
    batch_synced: usize,
    batch_rounds: u32,
    seen_batches: HashSet<[u8; 32]>,
    total_synced_in_run: usize,
}

impl SyncState {
    fn new() -> Self {
        Self {
            root: None,
            devices: Vec::new(),
            selected_addr: String::new(),
            watch_entries: Vec::new(),
            status: crate::i18n::strings().status_ready.to_string(),
            last_error: None,
            syncing: false,
            auto_sync: false,
            exporting: false,
            current_seq: None,
            current_bytes_done: 0,
            current_bytes_total: 0,
            list_session: None,
            active_transfer: None,
            active_transfer_id: 0,
            active_request: 1,
            hello_probe: None,
            queue: Vec::new(),
            timer_gen: 0,
            timer_id: None,
            timer_mode: TimerMode::None,
            batch_synced: 0,
            batch_rounds: 0,
            seen_batches: HashSet::new(),
            total_synced_in_run: 0,
        }
    }

    fn reset_run_progress(&mut self) {
        self.current_seq = None;
        self.current_bytes_done = 0;
        self.current_bytes_total = 0;
        self.batch_synced = 0;
        self.batch_rounds = 0;
        self.seen_batches.clear();
        self.total_synced_in_run = 0;
    }

    fn abort_sync(
        &mut self,
        segments_dir: &Path,
        status: String,
        err: Option<String>,
        reset_session: bool,
    ) {
        if let Some(ls) = self.list_session.take() {
            if ls.transfer_id == self.active_transfer_id {
                self.active_request = self.active_request.max(ls.request);
            }
        }
        if let Some(mut at) = self.active_transfer.take() {
            if at.transfer.transfer_id() == self.active_transfer_id {
                self.active_request = self.active_request.max(at.transfer.next_request_id());
            }
            let _ = at.transfer.cancel();
            cleanup_staging_for_id(segments_dir, &at.entry.id);
        }
        if reset_session {
            self.active_transfer_id = 0;
            self.active_request = 1;
            self.hello_probe = None;
        }
        self.queue.clear();
        self.syncing = false;
        self.reset_run_progress();
        self.last_error = err;
        self.status = status;
    }

    fn next_list_params(&self) -> (u64, u32, bool) {
        // Watch Sender (`daily_record/src/sender.rs`) binds a single `transfer_id` per
        // export generation and silently drops frames with a different `transfer_id` or
        // stale requests. The first HELLO can bind even if every CAPS reply is lost.
        if self.active_transfer_id != 0 && self.active_request < u32::MAX - 10_000 {
            (self.active_transfer_id, self.active_request.max(1), true)
        } else {
            (rand_u64_ne(self.active_transfer_id), 1, false)
        }
    }

    fn start_list_pass(
        &mut self,
        addr: String,
        status: String,
    ) -> Result<Vec<u8>, &'static str> {
        let (transfer_id, req_id, reused_session) = self.next_list_params();
        let next_req = req_id.checked_add(1).ok_or("request exhausted")?;
        let frame = wire::Frame {
            opcode: 1,
            transfer: transfer_id,
            request: req_id,
            segment: 0,
            offset: 0,
            flags: 0,
            payload: control::hello(),
        };
        let bytes = wire::encode(&frame).map_err(|_| "encode HELLO failed")?;
        if !reused_session { self.hello_probe = None; }
        self.active_transfer_id = transfer_id;
        self.active_request = next_req;
        self.syncing = true;
        self.last_error = None;
        self.status = status;
        self.active_transfer = None;
        self.queue.clear();
        self.current_seq = None;
        self.current_bytes_done = 0;
        self.current_bytes_total = 0;
        self.timer_gen = self.timer_gen.wrapping_add(1);
        self.list_session = Some(ListSession {
            addr,
            transfer_id,
            request: next_req,
            cursor: 0,
            pending_request: req_id,
            pending_frame: bytes.clone(),
            retries: 0,
            reused_session,
            entries: Vec::new(),
            awaiting: ListAwait::Hello,
        });
        Ok(bytes)
    }

    fn handle_incoming_frame(
        &mut self,
        addr: &str,
        bytes: &[u8],
        store: &dyn PersistStore,
        segments_dir: &Path,
    ) -> NextAction {
        let Ok(frame) = wire::decode(bytes) else {
            return NextAction::None;
        };

        if let Some(ls) = &mut self.list_session {
            if ls.addr != addr
                || frame.transfer != ls.transfer_id
                || frame.request != ls.pending_request
            {
                return NextAction::None;
            }
            if frame.opcode == 255 {
                let (msg, reset_session) = match control::error(&frame.payload) {
                    Ok((_, 2)) => ("Watch export disabled or unverified".to_string(), true),
                    Ok((op, 9)) => (format!("Watch session closed (op={op})"), true),
                    Ok((op, code)) => (format!("Watch error op={op} code={code}"), false),
                    Err(_) => ("Watch protocol error".to_string(), true),
                };
                self.abort_sync(segments_dir, msg.clone(), Some(msg), reset_session);
                return NextAction::SyncFinished;
            }
            match ls.awaiting {
                ListAwait::Hello if frame.opcode == 129 => {
                    match control::caps(&frame.payload) {
                        Ok(true) => {
                            let Some(next_req) = ls.request.checked_add(1) else {
                                self.abort_sync(
                                    segments_dir,
                                    "Protocol error".to_string(),
                                    Some("Request ID exhausted".to_string()),
                                    true,
                                );
                                return NextAction::SyncFinished;
                            };
                            let req = ls.request;
                            ls.request = next_req;
                            ls.pending_request = req;
                            ls.awaiting = ListAwait::Page;
                            self.hello_probe = None;
                            self.active_transfer_id = ls.transfer_id;
                            self.active_request = ls.request;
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
                                self.status = crate::i18n::strings().status_listing.to_string();
                                return NextAction::Send(addr.to_string(), encoded);
                            }
                            self.abort_sync(
                                segments_dir,
                                "Protocol error".to_string(),
                                Some("Encode LIST failed".to_string()),
                                false,
                            );
                            return NextAction::SyncFinished;
                        }
                        Ok(false) => {
                            self.abort_sync(
                                segments_dir,
                                "Enable export on watch first".to_string(),
                                Some("Watch export disabled".to_string()),
                                true,
                            );
                            return NextAction::SyncFinished;
                        }
                        Err(_) => {
                            self.abort_sync(
                                segments_dir,
                                "Protocol error".to_string(),
                                Some("Invalid CAPS from watch".to_string()),
                                true,
                            );
                            return NextAction::SyncFinished;
                        }
                    }
                }
                ListAwait::Page if frame.opcode == 130 => {
                    let Ok((next_cursor, entries)) = control::page(&frame.payload) else {
                        self.abort_sync(
                            segments_dir,
                            "Protocol error".to_string(),
                            Some("Invalid PAGE from watch".to_string()),
                            true,
                        );
                        return NextAction::SyncFinished;
                    };
                    if (next_cursor != 0) != (frame.flags == 1)
                        || (next_cursor != 0 && next_cursor <= ls.cursor)
                        || ls.entries.len().saturating_add(entries.len()) > 1024
                    {
                        self.abort_sync(
                            segments_dir,
                            "Protocol error".to_string(),
                            Some("Invalid PAGE cursor or flags from watch".to_string()),
                            true,
                        );
                        return NextAction::SyncFinished;
                    }
                    ls.entries.extend(entries);
                    if next_cursor != 0 {
                        let Some(next_req) = ls.request.checked_add(1) else {
                            self.abort_sync(
                                segments_dir,
                                "Protocol error".to_string(),
                                Some("Request ID exhausted".to_string()),
                                true,
                            );
                            return NextAction::SyncFinished;
                        };
                        ls.cursor = next_cursor;
                        let req = ls.request;
                        ls.request = next_req;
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
                        self.abort_sync(
                            segments_dir,
                            "Protocol error".to_string(),
                            Some("Encode LIST page failed".to_string()),
                            false,
                        );
                        return NextAction::SyncFinished;
                    } else {
                        // LIST is already oldest-first. Wall clocks can roll back.
                        let listed = std::mem::take(&mut ls.entries);
                        self.active_transfer_id = ls.transfer_id;
                        self.active_request = ls.request;
                        self.list_session = None;
                        // A retained snapshot advances only after every object is
                        // committed, including local copies. Detect cycles by the
                        // set of IDs, without retaining audio or a history of lists.
                        let mut ids: Vec<_> = listed.iter().map(|entry| entry.id).collect();
                        ids.sort_unstable();
                        if ids.windows(2).any(|pair| pair[0] == pair[1]) {
                            self.abort_sync(segments_dir, "Protocol error".into(),
                                Some("Duplicate recording ID in watch list".into()), false);
                            return NextAction::SyncFinished;
                        }
                        self.watch_entries = listed.clone();
                        if self.seen_batches.insert(crate::storage::sha256(ids.as_flattened())) {
                            self.queue = listed;
                        }
                        if self.queue.is_empty() {
                            let had_synced = self.total_synced_in_run > 0;
                            self.syncing = false;
                            self.reset_run_progress();
                            let saved = store.count();
                            if had_synced {
                                self.status = crate::i18n::fmt_synced(saved);
                            } else if self.watch_entries.is_empty() && saved > 0 {
                                self.status = crate::i18n::fmt_up_to_date(saved);
                            } else {
                                self.status =
                                    crate::i18n::fmt_up_to_date_segments(self.watch_entries.len());
                            }
                            return NextAction::SyncFinished;
                        }
                        return NextAction::StartNextTransfer;
                    }
                }
                _ => return NextAction::None,
            }
        }

        if let Some(at) = &mut self.active_transfer {
            if at.addr != addr || frame.transfer != at.transfer.transfer_id() {
                return NextAction::None;
            }
            let selecting = at.transfer.selected_manifest().is_none();
            match at.transfer.receive(bytes) {
                Ok(()) => {
                    if selecting {
                        if let Err(e) = at.validate_selected(store) {
                            self.abort_sync(segments_dir, "Persist failed (watch kept file)".into(), Some(e), false);
                            return NextAction::SyncFinished;
                        }
                    }
                    let (done, total) = at.transfer.bytes_progress();
                    self.current_bytes_done = done;
                    self.current_bytes_total = total;

                    if at.transfer.is_done() {
                        // RECEIPT received: segment was already durably persisted before COMMIT.
                        let id_hex = hex_id(&at.entry.id);
                        let wav_path = segments_dir.join(format!("{id_hex}-1.wav"));
                        let _ = std::fs::remove_file(&wav_path);
                        self.batch_synced = self.batch_synced.saturating_add(1);
                        self.total_synced_in_run = self.total_synced_in_run.saturating_add(1);
                        self.active_request = at.transfer.next_request_id();
                        self.active_transfer = None;
                        return NextAction::StartNextTransfer;
                    }

                    // Two-phase Persist-Before-Commit gate:
                    // NEVER emit COMMIT (opcode 5) until the WAV is validated and durably persisted.
                    if at.transfer.is_ready_to_commit() && !at.persisted {
                        match at.persist_staged(store, segments_dir) {
                            Ok(()) => {
                                at.persisted = true;
                                at.transfer.confirm_durable_persist();
                            }
                            Err(e) => {
                                self.abort_sync(
                                    segments_dir,
                                    "Persist failed (watch kept file)".to_string(),
                                    Some(e),
                                    false,
                                );
                                return NextAction::SyncFinished;
                            }
                        }
                    }

                    match at.transfer.next() {
                        Ok(next_bytes) => {
                            at.timer_gen = at.timer_gen.wrapping_add(1);
                            return NextAction::Send(addr.to_string(), next_bytes);
                        }
                        Err(e) => {
                            self.abort_sync(
                                segments_dir,
                                "Transfer failed".to_string(),
                                Some(format!("Transfer next failed: {e}")),
                                false,
                            );
                            return NextAction::SyncFinished;
                        }
                    }
                }
                Err(ReceiveError::Watch { code: 7, .. }) => {
                    // Backpressure/busy: wait for timer tick to retry.
                    self.status = crate::i18n::fmt_watch_busy(at.entry.seq);
                }
                Err(ReceiveError::Stale) => {}
                Err(ReceiveError::Watch { opcode, code }) => {
                    // Expiry invalidates the grant, not the transport binding. Drop
                    // the selection and request a fresh grant after HELLO and LIST.
                    let reset_session = !matches!(code, 4 | 5 | 8);
                    let msg = format!("Watch error op={opcode} code={code}");
                    self.abort_sync(segments_dir, msg.clone(), Some(msg), reset_session);
                    return NextAction::SyncFinished;
                }
                Err(ReceiveError::Local(e)) => {
                    let msg = format!("Transfer error: {e}");
                    self.abort_sync(segments_dir, msg.clone(), Some(msg), false);
                    return NextAction::SyncFinished;
                }
            }
        }
        NextAction::None
    }

    fn begin_next_transfer(
        &mut self,
        store: &dyn PersistStore,
        segments_dir: &Path,
    ) -> NextAction {
        if self.queue.is_empty() {
            self.current_seq = None;
            self.current_bytes_done = 0;
            self.current_bytes_total = 0;

            // Multi-batch sync: if at least one receipt arrived in this batch
            // and we haven't hit the safety cap, start a fresh LIST pass (reusing the
            // active watch session's transfer_id + monotonic request counter) to pull
            // the next batch of up to 32 segments from the watch.
            if self.batch_synced > 0
                && self.last_error.is_none()
                && !self.selected_addr.is_empty()
                && self.batch_rounds < MAX_BATCH_ROUNDS
            {
                self.batch_synced = 0;
                self.batch_rounds = self.batch_rounds.saturating_add(1);
                let addr = self.selected_addr.clone();
                let status = crate::i18n::fmt_checking_next_batch(self.total_synced_in_run);
                if let Ok(bytes) = self.start_list_pass(addr.clone(), status) {
                    return NextAction::Send(addr, bytes);
                }
            }

            let hit_cap = self.batch_synced > 0 && self.batch_rounds >= MAX_BATCH_ROUNDS;
            self.syncing = false;
            self.reset_run_progress();
            if self.last_error.is_none() {
                let total = store.count();
                if hit_cap {
                    self.status = crate::i18n::fmt_synced_limit(total);
                } else {
                    self.status = crate::i18n::fmt_synced(total);
                }
            }
            return NextAction::SyncFinished;
        }

        let entry = self.queue.remove(0);
        let _ = std::fs::create_dir_all(segments_dir);
        cleanup_staging_for_id(segments_dir, &entry.id);
        let xfer_id = if self.active_transfer_id != 0 {
            self.active_transfer_id
        } else {
            rand_u64()
        };
        let req_id = if self.active_request != 0 {
            self.active_request
        } else {
            1
        };
        let mut transfer = match Transfer::new_listed(
            segments_dir.to_path_buf(),
            entry.id,
            xfer_id,
            req_id,
            entry.session,
            entry.seq,
        ) {
            Ok(t) => t,
            Err(e) => {
                self.abort_sync(
                    segments_dir,
                    "Transfer init failed".to_string(),
                    Some(format!("Transfer init failed: {e}")),
                    false,
                );
                return NextAction::SyncFinished;
            }
        };
        let first_bytes = match transfer.next() {
            Ok(b) => b,
            Err(e) => {
                self.abort_sync(
                    segments_dir,
                    "Transfer start failed".to_string(),
                    Some(format!("Transfer start failed: {e}")),
                    false,
                );
                return NextAction::SyncFinished;
            }
        };
        let addr = self.selected_addr.clone();
        self.current_seq = Some(entry.seq);
        self.current_bytes_done = 0;
        self.current_bytes_total = u32::try_from(entry.bytes).unwrap_or(0);
        self.status = crate::i18n::fmt_downloading(entry.seq);
        self.timer_gen = self.timer_gen.wrapping_add(1);
        let tgen = self.timer_gen;
        self.active_transfer = Some(ActiveTransfer {
            addr: addr.clone(),
            entry,
            transfer,
            timer_gen: tgen,
            persisted: false,
        });
        NextAction::Send(addr, first_bytes)
    }

    fn handle_timer_event(&mut self, event: &str, segments_dir: &Path) -> TimerTickAction {
        // AstroBox v4 wraps the payload. A cancelled timeout may already be queued.
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct TimerEvent<'a> {
            timer_id: u64,
            kind: &'a str,
            payload: &'a str,
        }
        let Ok(timer) = serde_json::from_str::<TimerEvent>(event) else {
            return TimerTickAction::None;
        };
        if timer.kind != "timeout"
            || timer.payload != SYNC_TIMER_PAYLOAD
            || self.timer_id != Some(timer.timer_id)
        {
            return TimerTickAction::None;
        }
        self.handle_timer_tick(segments_dir)
    }

    fn handle_timer_tick(&mut self, segments_dir: &Path) -> TimerTickAction {
        self.timer_id = None;
        self.timer_mode = TimerMode::None;

        if let Some(ls) = &mut self.list_session {
            if ls.retries >= 3 {
                self.abort_sync(
                    segments_dir,
                    crate::i18n::strings().status_watch_timed_out.to_string(),
                    Some(crate::i18n::strings().err_watch_list_timed_out.to_string()),
                    false,
                );
                return TimerTickAction::RetryExhausted;
            }
            ls.retries += 1;
            // A restarted export rejects its retired ID. Probe a second ID without
            // forgetting either possible binding until a correlated CAPS confirms it.
            if ls.awaiting == ListAwait::Hello && ls.reused_session && ls.retries == 2 {
                let (probe, request) = self.hello_probe.filter(|&(_, r)| r < u32::MAX - 10_000)
                    .unwrap_or_else(|| (rand_u64_ne(ls.transfer_id), 1));
                let frame = wire::Frame {
                    opcode: 1,
                    transfer: probe,
                    request,
                    segment: 0,
                    offset: 0,
                    flags: 0,
                    payload: control::hello(),
                };
                if let Ok(encoded) = wire::encode(&frame) {
                    ls.transfer_id = probe;
                    ls.pending_request = request;
                    ls.request = request + 1;
                    ls.reused_session = false;
                    ls.pending_frame = encoded.clone();
                    self.hello_probe = Some((probe, ls.request));
                    return TimerTickAction::SendRetry(ls.addr.clone(), encoded);
                }
            }
            return TimerTickAction::SendRetry(ls.addr.clone(), ls.pending_frame.clone());
        }
        if let Some(at) = &mut self.active_transfer {
            match at.transfer.retry() {
                Ok(bytes) => return TimerTickAction::SendRetry(at.addr.clone(), bytes),
                Err(_) => {
                    self.abort_sync(
                        segments_dir,
                        crate::i18n::strings().status_transfer_timed_out.to_string(),
                        Some(crate::i18n::strings().status_transfer_timed_out.to_string()),
                        false,
                    );
                    return TimerTickAction::RetryExhausted;
                }
            }
        }
        if !self.syncing && self.auto_sync && !self.selected_addr.is_empty() {
            if self.exporting {
                return TimerTickAction::RescheduleAutoSync;
            }
            return TimerTickAction::TriggerAutoSync;
        }
        TimerTickAction::None
    }
}

pub fn with_state<R>(f: impl FnOnce(&mut SyncState) -> R) -> R {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let state = guard.get_or_insert_with(SyncState::new);
    f(state)
}

pub fn downloaded_segments() -> Vec<persist::SegmentSummary> {
    PERSIST.summaries()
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

fn rand_u64_ne(avoid: u64) -> u64 {
    for _ in 0..8 {
        let v = rand_u64();
        if v != avoid {
            return v;
        }
    }
    let fallback = avoid.wrapping_add(1);
    if fallback == 0 { 1 } else { fallback }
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
            let status = if s.selected_addr.is_empty() {
                crate::i18n::strings().status_no_device.to_string()
            } else {
                crate::i18n::strings().status_ready.to_string()
            };
            s.abort_sync(Path::new(SEGMENTS_DIR), status, None, true);
        }
    });
    if let Ok(mut guard) = LISTENING.lock() {
        if let Some(set) = guard.as_mut() {
            set.retain(|addr| known.contains(addr));
        }
    }
    sync_auto_timer_if_idle();
}

pub fn select_device(addr: String) {
    let changed = with_state(|s| {
        if s.selected_addr == addr {
            return false;
        }
        s.selected_addr = addr;
        s.watch_entries.clear();
        s.abort_sync(
            Path::new(SEGMENTS_DIR),
            crate::i18n::strings().status_ready.to_string(),
            None,
            true,
        );
        true
    });
    if changed {
        clear_timer();
    }
    sync_auto_timer_if_idle();
}

pub fn toggle_auto_sync() {
    with_state(|s| {
        s.auto_sync = !s.auto_sync;
        if !s.syncing {
            if s.auto_sync {
                s.status = if s.selected_addr.is_empty() {
                    crate::i18n::strings().status_auto_sync_waiting.to_string()
                } else {
                    crate::i18n::strings().status_auto_sync_10s.to_string()
                };
            } else {
                s.status = crate::i18n::strings().status_auto_sync_off.to_string();
            }
        }
    });
    sync_auto_timer_if_idle();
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

fn clear_timer() {
    let old = with_state(|s| {
        s.timer_mode = TimerMode::None;
        s.timer_id.take()
    });
    if let Some(id) = old {
        timer::clear_timer(id);
    }
}

fn schedule_retry_timer() {
    let old = with_state(|s| s.timer_id.take());
    if let Some(id) = old {
        timer::clear_timer(id);
    }
    let new_id = timer::set_timeout(RETRY_TIMEOUT_MS, SYNC_TIMER_PAYLOAD);
    with_state(|s| {
        s.timer_id = Some(new_id);
        s.timer_mode = TimerMode::Retry;
    });
}

fn sync_auto_timer_if_idle() {
    let (old, should_arm) = with_state(|s| {
        let arm = s.auto_sync && !s.syncing && !s.selected_addr.is_empty();
        let should_clear = arm || s.timer_mode == TimerMode::AutoSync || !s.syncing;
        let old = if should_clear { s.timer_id.take() } else { None };
        if should_clear && !arm {
            s.timer_mode = TimerMode::None;
        }
        (old, arm)
    });
    if let Some(id) = old {
        timer::clear_timer(id);
    }
    if should_arm {
        let new_id = timer::set_timeout(AUTO_SYNC_INTERVAL_MS, SYNC_TIMER_PAYLOAD);
        with_state(|s| {
            if s.auto_sync && !s.syncing && !s.selected_addr.is_empty() {
                s.timer_id = Some(new_id);
                s.timer_mode = TimerMode::AutoSync;
            }
        });
    }
}

fn finish_sync_timers() {
    clear_timer();
    sync_auto_timer_if_idle();
}

pub async fn start_sync() {
    let addr = with_state(|s| {
        if s.syncing {
            return Err(true);
        }
        if s.selected_addr.is_empty() {
            s.last_error = Some(crate::i18n::strings().err_no_device_selected.to_string());
            s.status = crate::i18n::strings().status_no_device.to_string();
            return Err(false);
        }
        s.syncing = true;
        s.last_error = None;
        s.status = crate::i18n::strings().status_connecting.to_string();
        s.reset_run_progress();
        Ok(s.selected_addr.clone())
    });
    let addr = match addr {
        Ok(a) => a,
        Err(true) => return,
        Err(false) => {
            finish_sync_timers();
            return;
        }
    };
    clear_timer();

    if let Err(e) = ensure_listening(&addr).await {
        with_state(|s| {
            s.abort_sync(
                Path::new(SEGMENTS_DIR),
                "Connect listen failed".to_string(),
                Some(format!("listen failed: {e}")),
                false,
            );
        });
        finish_sync_timers();
        return;
    }

    let encoded = with_state(|s| {
        if s.selected_addr != addr {
            return Err("device changed during connect");
        }
        s.start_list_pass(addr.clone(), "Connecting to watch...".to_string())
    });
    let Ok(bytes) = encoded else {
        with_state(|s| {
            if s.syncing && s.list_session.is_none() && s.active_transfer.is_none() {
                s.syncing = false;
                s.reset_run_progress();
            }
        });
        finish_sync_timers();
        return;
    };

    if let Err(e) = send_frame(&addr, bytes).await {
        with_state(|s| {
            s.abort_sync(
                Path::new(SEGMENTS_DIR),
                "Send failed".to_string(),
                Some(format!("send HELLO failed: {e}")),
                false,
            );
        });
        finish_sync_timers();
        return;
    }
    schedule_retry_timer();
}

pub async fn on_message(addr: &str, module: &str, payload: Payload) {
    if module != MODULE_ID {
        return;
    }
    let Payload::Binary(bytes) = payload else {
        return;
    };

    let action = with_state(|s| {
        s.handle_incoming_frame(addr, &bytes, &*PERSIST, Path::new(SEGMENTS_DIR))
    });

    execute_next_action(action).await;
}

async fn execute_next_action(action: NextAction) {
    match action {
        NextAction::None => {}
        NextAction::Send(target_addr, out) => {
            if let Err(e) = send_frame(&target_addr, out).await {
                with_state(|s| {
                    s.abort_sync(
                        Path::new(SEGMENTS_DIR),
                        "Send failed".to_string(),
                        Some(format!("send failed: {e}")),
                        false,
                    );
                });
                finish_sync_timers();
            } else {
                schedule_retry_timer();
            }
        }
        NextAction::StartNextTransfer => {
            let next_action =
                with_state(|s| s.begin_next_transfer(&*PERSIST, Path::new(SEGMENTS_DIR)));
            match next_action {
                NextAction::Send(target_addr, out) => {
                    if let Err(e) = send_frame(&target_addr, out).await {
                        with_state(|s| {
                            s.abort_sync(
                                Path::new(SEGMENTS_DIR),
                                "Send failed".to_string(),
                                Some(format!("send failed: {e}")),
                                false,
                            );
                        });
                        finish_sync_timers();
                    } else {
                        schedule_retry_timer();
                    }
                }
                NextAction::SyncFinished => {
                    finish_sync_timers();
                }
                NextAction::None | NextAction::StartNextTransfer => {}
            }
        }
        NextAction::SyncFinished => {
            finish_sync_timers();
        }
    }
}

pub async fn on_timer_event(event: &str) -> bool {
    let action = with_state(|s| s.handle_timer_event(event, Path::new(SEGMENTS_DIR)));
    match action {
        TimerTickAction::None => return false,
        TimerTickAction::SendRetry(addr, bytes) => {
            if let Err(e) = send_frame(&addr, bytes).await {
                with_state(|s| {
                    s.abort_sync(
                        Path::new(SEGMENTS_DIR),
                        "Retry send failed".to_string(),
                        Some(format!("retry send failed: {e}")),
                        false,
                    );
                });
                finish_sync_timers();
            } else {
                schedule_retry_timer();
            }
        }
        TimerTickAction::RetryExhausted | TimerTickAction::RescheduleAutoSync => {
            finish_sync_timers();
        }
        TimerTickAction::TriggerAutoSync => {
            start_sync().await;
        }
    }
    true
}

pub fn single_export_filename(seg: &StoredSegment) -> String {
    let ts = persist::format_epoch_ms_filename(seg.start_ms);
    format!("daily-record_{ts}_seg{}.wav", seg.seq)
}

pub fn stitched_export_filename(segs: &[StoredSegment]) -> String {
    stitched_name(segs.first().map_or(0, |s| s.start_ms), segs.len())
}

fn stitched_name(start_ms: u64, count: usize) -> String {
    let first_ts = persist::format_epoch_ms_filename(start_ms);
    format!("daily-record_{first_ts}_stitched_{count}segs.wav")
}

fn stitched_parts(store: &FsPersistStore, rows: Vec<persist::SegmentSummary>)
    -> Result<impl Iterator<Item = Result<Vec<u8>, String>> + '_, String>
{
    let pcm = rows.iter().try_fold(0u32, |sum, row| {
        sum.checked_add((row.wav_len - 44) as u32).ok_or("stitched WAV exceeds 4 GiB")
    })?;
    let riff = pcm.checked_add(36).ok_or("stitched WAV exceeds 4 GiB")?;
    Ok(rows.into_iter().enumerate().map(move |(index, row)| {
        let mut bytes = store.export_wav(&row)?;
        if index == 0 {
            bytes[4..8].copy_from_slice(&riff.to_le_bytes());
            bytes[40..44].copy_from_slice(&pcm.to_le_bytes());
        } else {
            bytes.drain(..44);
        }
        Ok(bytes)
    }))
}

pub async fn export_stitched_wav() {
    let plan = PERSIST.export_rows().and_then(|rows| {
        let first = rows.first().ok_or("No downloaded segments to export")?;
        let filename = stitched_name(first.start_ms, rows.len());
        Ok((filename, stitched_parts(&PERSIST, rows)?))
    });
    match plan {
        Ok((filename, parts)) => export_wav_bytes(&filename, parts).await,
        Err(e) => {
            with_state(|s| {
                s.last_error = Some(e.clone());
                s.status = crate::i18n::fmt_stitch_failed(&e);
            });
        }
    }
}

pub async fn export_single_wav(id: [u8; 16]) {
    let Some(seg) = PERSIST.get_segment(&id) else {
        with_state(|s| {
            s.last_error = Some(crate::i18n::strings().err_seg_not_downloaded.to_string());
            s.status = crate::i18n::strings().status_seg_not_downloaded.to_string();
        });
        return;
    };
    let filename = single_export_filename(&seg);
    export_wav_bytes(
        &filename,
        std::iter::once(crate::adpcm2::decode_if_adpcm2(&seg.wav_bytes).map(|c| c.into_owned())),
    )
    .await;
}

async fn export_wav_bytes(default_name: &str, parts: impl Iterator<Item = Result<Vec<u8>, String>>) {
    if !with_state(|s| {
        if s.exporting { return false; }
        s.exporting = true;
        s.last_error = None;
        s.status = crate::i18n::fmt_saving(&default_name);
        true
    }) { return; }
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
                s.status = crate::i18n::strings().status_export_cancelled.to_string();
            });
            return;
        }
    };

    let mut written = 0u64;
    for part in parts {
        let result: Result<(), String> = async {
            let bytes = part?;
            for chunk in bytes.chunks(65_536) {
                dialog::save_file_write_chunk(session.session_id, chunk.to_vec()).await?;
                written += chunk.len() as u64;
            }
            Ok(())
        }.await;
        if let Err(e) = result {
            dialog::save_file_abort(session.session_id).await;
            with_state(|s| {
                s.exporting = false;
                s.last_error = Some(format!("Write chunk failed: {e}"));
                s.status = crate::i18n::strings().status_export_write_failed.to_string();
            });
            return;
        }
    }

    match dialog::save_file_finish(session.session_id).await {
        Ok(()) => {
            with_state(|s| {
                s.exporting = false;
                s.status = crate::i18n::fmt_exported(&session.name, written);
            });
        }
        Err(e) => {
            dialog::save_file_abort(session.session_id).await;
            with_state(|s| {
                s.exporting = false;
                s.last_error = Some(format!("Save finish failed: {e}"));
                s.status = crate::i18n::strings().status_export_finish_failed.to_string();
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
    use std::path::PathBuf;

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

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let mut r = [0u8; 4];
            let _ = getrandom::fill(&mut r);
            let path = std::env::temp_dir().join(format!(
                "daily-record-sync-{name}-{}-{:08x}",
                std::process::id(),
                u32::from_le_bytes(r)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn make_wav(samples: usize, seed: u16) -> Vec<u8> {
        let pcm_bytes = samples * 2;
        let total = 44 + pcm_bytes;
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((total - 8) as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&16_000u32.to_le_bytes());
        out.extend_from_slice(&32_000u32.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(pcm_bytes as u32).to_le_bytes());
        for i in 0..samples {
            out.extend_from_slice(&(seed.wrapping_add(i as u16)).to_le_bytes());
        }
        out
    }

    struct WatchSeg {
        entry: control::Entry,
        manifest_bytes: Vec<u8>,
        manifest_hash: [u8; 32],
        wav: Vec<u8>,
    }

    /// Simulated watch enforcing the real `daily_record/src/sender.rs` session rules:
    /// - serves up to 32 segments per LIST snapshot,
    /// - optionally deletes each segment immediately on COMMIT (`auto_free = true`),
    /// - binds a single `transfer_id` until `simulate_export_restart()` retires it,
    /// - silently drops frames with mismatched `transfer_id`, retired `transfer_id`,
    ///   or `request < last_request`.
    struct MiniWatch {
        segments: Vec<WatchSeg>,
        snapshot: Vec<[u8; 16]>,
        auto_free: bool,
        advance_retained: bool,
        committed: HashSet<[u8; 16]>,
        list_calls: usize,
        commits_received: usize,
        active_token: Option<([u8; 16], [u8; 16], [u8; 32])>,
        bound_transfer: u64,
        retired_transfer: u64,
        last_request: u32,
        fail_once: Option<(u8, u8)>,
        next_seq: u64,
    }

    impl MiniWatch {
        fn make_seg(seq: u64) -> WatchSeg {
            let session = [0x42; 16];
            let mut id = [0u8; 16];
            id[0..8].copy_from_slice(&session[0..8]);
            id[8..16].copy_from_slice(&seq.to_be_bytes());
            let wav = make_wav(64, seq as u16); // 172 B (single READ chunk)
            let start_ms = persist::EPOCH_2020_MS + seq * 10_000;
            let manifest = crate::manifest::Manifest {
                id,
                session,
                seq,
                start_ms,
                reason: 0,
                frames: 64,
                gaps: vec![],
                segments: vec![crate::manifest::SegmentInfo {
                    number: 1,
                    first: (seq - 1) * 64,
                    frames: 64,
                    rate: 16_000,
                    channels: 1,
                    bytes: wav.len() as u32,
                    hash: crate::storage::sha256(&wav),
                }],
            };
            let manifest_bytes = crate::manifest::encode(&manifest);
            let manifest_hash = crate::storage::sha256(&manifest_bytes);
            let entry = control::Entry {
                id,
                session,
                seq,
                start_ms,
                duration_ms: 4,
                bytes: wav.len() as u64,
                interrupted: false,
            };
            WatchSeg {
                entry,
                manifest_bytes,
                manifest_hash,
                wav,
            }
        }

        fn new(count: usize, auto_free: bool) -> Self {
            let mut segments = Vec::with_capacity(count);
            for i in 1..=count {
                segments.push(Self::make_seg(i as u64));
            }
            Self {
                segments,
                snapshot: Vec::new(),
                auto_free,
                advance_retained: false,
                committed: HashSet::new(),
                list_calls: 0,
                commits_received: 0,
                active_token: None,
                bound_transfer: 0,
                retired_transfer: 0,
                last_request: 0,
                fail_once: None,
                next_seq: (count as u64) + 1,
            }
        }

        fn seal_more(&mut self, count: usize) {
            for _ in 0..count {
                let seq = self.next_seq;
                self.next_seq += 1;
                self.segments.push(Self::make_seg(seq));
            }
        }

        /// Mirrors `Sender::revoke` when the watch user toggles Export OFF -> ON (`EXPORT_GEN` bump).
        fn simulate_export_restart(&mut self) {
            if self.bound_transfer != 0 {
                self.retired_transfer = self.bound_transfer;
            }
            self.bound_transfer = 0;
            self.last_request = 0;
            self.active_token = None;
            self.snapshot.clear();
            self.committed.clear();
        }

        fn handle(&mut self, req_bytes: &[u8]) -> Option<Vec<u8>> {
            let req = wire::decode(req_bytes).unwrap();
            // Enforce exact `daily_record/src/sender.rs:512-526` transfer binding & monotonicity.
            if req.opcode == 1 && self.bound_transfer == 0 {
                if req.transfer == self.retired_transfer {
                    return None;
                }
                self.bound_transfer = req.transfer;
            }
            if self.bound_transfer == 0 || req.transfer != self.bound_transfer {
                return None;
            }
            if req.request < self.last_request {
                return None;
            }
            self.last_request = req.request;
            // Sender consumes the request even when the backend returns an error.
            if let Some((op, code)) = self.fail_once.filter(|(op, _)| *op == req.opcode) {
                self.fail_once = None;
                return Some(wire::encode(&wire::Frame {
                    opcode: 255,
                    payload: vec![0x82, op, code],
                    ..req
                }).unwrap());
            }

            let resp = match req.opcode {
                1 => wire::encode(&wire::Frame {
                    opcode: 129,
                    flags: 0,
                    payload: vec![0x84, 1, 0x19, 1, 0xc0, 1, 0xf5],
                    ..req
                })
                .unwrap(),
                2 => {
                    let mut r = control::Reader::new(&req.payload);
                    r.array(1).unwrap();
                    let cursor = r.uint().unwrap() as usize;
                    r.finish().unwrap();
                    if cursor == 0 {
                        self.list_calls += 1;
                        let start = if self.advance_retained && !self.auto_free
                            && self.snapshot.iter().all(|id| self.committed.contains(id))
                        {
                            self.snapshot.last().and_then(|last| {
                                self.segments.iter().position(|seg| seg.entry.id == *last)
                            }).map_or(0, |index| index + 1)
                        } else { 0 };
                        self.committed.clear();
                        self.snapshot = self
                            .segments
                            .iter()
                            .skip(start)
                            .take(32)
                            .map(|s| s.entry.id)
                            .collect();
                    }
                    let end = (cursor + 4).min(self.snapshot.len());
                    let next = if end < self.snapshot.len() {
                        end as u32
                    } else {
                        0
                    };
                    let entries: Vec<control::Entry> = self.snapshot[cursor..end]
                        .iter()
                        .filter_map(|id| self.segments.iter().find(|s| &s.entry.id == id))
                        .map(|s| s.entry.clone())
                        .collect();
                    wire::encode(&wire::Frame {
                        opcode: 130,
                        flags: u16::from(next != 0),
                        payload: control::encode_page(next, &entries),
                        ..req
                    })
                    .unwrap()
                }
                3 => {
                    let mut r = control::Reader::new(&req.payload);
                    r.array(2).unwrap();
                    let id: [u8; 16] = r.bytes().unwrap().try_into().unwrap();
                    let _ = r.optional_bytes().unwrap();
                    r.finish().unwrap();
                    let seg = self.segments.iter().find(|s| s.entry.id == id).unwrap();
                    let token = [0x77; 16];
                    self.active_token = Some((token, id, seg.manifest_hash));
                    let mut payload = vec![0x84];
                    control::encode_bytes(&mut payload, &token);
                    control::encode_bytes(&mut payload, &seg.manifest_hash);
                    control::encode_uint(&mut payload, seg.manifest_bytes.len() as u64);
                    control::encode_bytes(&mut payload, &seg.manifest_bytes);
                    wire::encode(&wire::Frame {
                        opcode: 131,
                        flags: 0,
                        payload,
                        ..req
                    })
                    .unwrap()
                }
                4 => {
                    let (_, id, _) = self.active_token.unwrap();
                    let seg = self.segments.iter().find(|s| s.entry.id == id).unwrap();
                    let off = req.offset as usize;
                    let mut r = control::Reader::new(&req.payload);
                    r.array(3).unwrap();
                    let _ = r.bytes().unwrap();
                    let _ = r.bytes().unwrap();
                    let n = r.uint().unwrap() as usize;
                    r.finish().unwrap();
                    wire::encode(&wire::Frame {
                        opcode: 132,
                        flags: 0,
                        payload: seg.wav[off..off + n].to_vec(),
                        ..req
                    })
                    .unwrap()
                }
                5 => {
                    let mut r = control::Reader::new(&req.payload);
                    r.array(3).unwrap();
                    let _tok = r.bytes().unwrap();
                    let id: [u8; 16] = r.bytes().unwrap().try_into().unwrap();
                    let hash: [u8; 32] = r.bytes().unwrap().try_into().unwrap();
                    r.finish().unwrap();
                    self.commits_received += 1;
                    self.committed.insert(id);
                    if self.auto_free {
                        self.segments.retain(|s| s.entry.id != id);
                    }
                    let mut payload = vec![0x82];
                    control::encode_bytes(&mut payload, &id);
                    control::encode_bytes(&mut payload, &hash);
                    wire::encode(&wire::Frame {
                        opcode: 133,
                        flags: 0,
                        payload,
                        ..req
                    })
                    .unwrap()
                }
                other => panic!("unexpected opcode {other}"),
            };
            Some(resp)
        }
    }

    struct FailingPersistStore;
    impl PersistStore for FailingPersistStore {
        fn put_segment(&self, _seg: StoredSegment) -> Result<(), String> {
            Err("simulated disk full".to_string())
        }
        fn get_segment(&self, _id: &[u8; 16]) -> Option<StoredSegment> {
            None
        }
        fn list_segments(&self) -> Vec<StoredSegment> {
            Vec::new()
        }
        fn has_segment(&self, _id: &[u8; 16]) -> bool {
            false
        }
        fn clear(&self) {}
    }

    /// Simulates a broken store where put_segment returns Ok(()) yet has_segment reports false.
    struct PhantomPersistStore;
    impl PersistStore for PhantomPersistStore {
        fn put_segment(&self, _seg: StoredSegment) -> Result<(), String> {
            Ok(())
        }
        fn get_segment(&self, _id: &[u8; 16]) -> Option<StoredSegment> {
            None
        }
        fn list_segments(&self) -> Vec<StoredSegment> {
            Vec::new()
        }
        fn has_segment(&self, _id: &[u8; 16]) -> bool {
            false
        }
        fn clear(&self) {}
    }

    fn drive_sync_to_completion(
        state: &mut SyncState,
        watch: &mut MiniWatch,
        store: &dyn PersistStore,
        segments_dir: &Path,
        addr: &str,
        mut on_outbound: impl FnMut(u8, &dyn PersistStore),
    ) {
        let mut outbound = state
            .start_list_pass(addr.to_string(), "Connecting...".to_string())
            .unwrap();
        for _ in 0..2_000 {
            let op = wire::decode(&outbound).unwrap().opcode;
            on_outbound(op, store);
            let Some(resp) = watch.handle(&outbound) else {
                // Watch silently dropped the frame: simulate retry timer tick.
                match state.handle_timer_tick(segments_dir) {
                    TimerTickAction::SendRetry(_, retry_bytes) => {
                        outbound = retry_bytes;
                        continue;
                    }
                    TimerTickAction::RetryExhausted | TimerTickAction::None => return,
                    other => panic!("unexpected timer action during sync: {other:?}"),
                }
            };
            let mut action = state.handle_incoming_frame(addr, &resp, store, segments_dir);
            loop {
                match action {
                    NextAction::Send(_, next_bytes) => {
                        outbound = next_bytes;
                        break;
                    }
                    NextAction::StartNextTransfer => {
                        action = state.begin_next_transfer(store, segments_dir);
                    }
                    NextAction::SyncFinished | NextAction::None => return,
                }
            }
        }
        panic!("sync loop exceeded safety step bound");
    }

    #[test]
    fn retained_batches_recommit_verified_copies_after_restart_and_fetch_only_new_audio() {
        let stage = TempDir::new("retained-stage");
        let dir = TempDir::new("retained-disk");
        let mut watch = MiniWatch::new(35, false);
        watch.advance_retained = true;
        let mut state = SyncState::new();
        state.selected_addr = "watch".into();
        let store = FsPersistStore::new(&dir.0);
        drive_sync_to_completion(&mut state, &mut watch, &store, &stage.0, "watch", |_, _| {});
        assert_eq!((watch.list_calls, watch.commits_received, store.count()), (3, 35, 35));

        watch.simulate_export_restart();
        watch.seal_more(1);
        let mut fresh = SyncState::new();
        fresh.selected_addr = "watch".into();
        let reloaded = FsPersistStore::new(&dir.0);
        let mut reads = 0;
        drive_sync_to_completion(&mut fresh, &mut watch, &reloaded, &stage.0, "watch", |op, _| {
            if op == 4 { reads += 1; }
        });
        assert_eq!(fresh.last_error, None);
        assert_eq!((watch.list_calls, watch.commits_received, reads), (6, 71, 1));
        assert_eq!(reloaded.count(), 36);
        assert_eq!(reloaded.get_segment(&watch.segments[35].entry.id).unwrap().wav_bytes, watch.segments[35].wav);

        drive_sync_to_completion(&mut fresh, &mut watch, &reloaded, &stage.0, "watch", |op, _| {
            assert_ne!(op, 4, "a retained segment was downloaded twice");
        });
        assert_eq!((watch.list_calls, watch.commits_received), (9, 107));
        assert!(!fresh.syncing);
    }

    #[test]
    fn static_retained_snapshot_stops_after_one_commit_per_object_even_after_restart() {
        let stage = TempDir::new("static-stage");
        let dir = TempDir::new("static-disk");
        let mut watch = MiniWatch::new(32, false);
        for round in 1..=2 {
            watch.simulate_export_restart();
            let mut state = SyncState::new();
            state.selected_addr = "watch".into();
            let store = FsPersistStore::new(&dir.0);
            let mut reads = 0;
            drive_sync_to_completion(&mut state, &mut watch, &store, &stage.0, "watch", |op, _| {
                if op == 4 { reads += 1; }
            });
            assert_eq!(reads, if round == 1 { 32 } else { 0 });
            assert_eq!((watch.list_calls, watch.commits_received), (2 * round, 32 * round));
            assert!(!state.syncing);
        }
    }

    #[test]
    fn review_retries_unsent_commit_after_reload_without_downloading_again() {
        let stage = TempDir::new("commit-stage");
        let dir = TempDir::new("commit-store");
        let store = FsPersistStore::new(&dir.0);
        let mut watch = MiniWatch::new(1, true);
        let mut state = SyncState::new();
        state.selected_addr = "watch".into();
        let mut req = state.start_list_pass("watch".into(), String::new()).unwrap();
        while wire::decode(&req).unwrap().opcode != 5 {
            let resp = watch.handle(&req).unwrap();
            let mut action = state.handle_incoming_frame("watch", &resp, &store, &stage.0);
            if action == NextAction::StartNextTransfer {
                action = state.begin_next_transfer(&store, &stage.0);
            }
            let NextAction::Send(_, bytes) = action else { panic!("unexpected {action:?}") };
            req = bytes;
        }
        watch.simulate_export_restart();
        let mut fresh = SyncState::new();
        fresh.selected_addr = "watch".into();
        let reloaded = FsPersistStore::new(&dir.0);
        drive_sync_to_completion(&mut fresh, &mut watch, &reloaded, &stage.0, "watch", |op, _| {
            assert_ne!(op, 4);
        });
        assert!(fresh.last_error.is_none());
        assert!(watch.segments.is_empty());
        assert_eq!(reloaded.list_segments().len(), 1);
    }

    #[test]
    fn review_rejects_inconsistent_list_before_commit() {
        let stage = TempDir::new("list-stage");
        let dir = TempDir::new("list-store");
        let store = FsPersistStore::new(&dir.0);
        let mut watch = MiniWatch::new(1, true);
        watch.segments[0].entry.bytes += 2;
        let mut state = SyncState::new();
        state.selected_addr = "watch".into();
        drive_sync_to_completion(&mut state, &mut watch, &store, &stage.0, "watch", |op, _| {
            assert_ne!(op, 5);
        });
        assert!(state.last_error.is_some());
        assert!(store.list_segments().is_empty());
    }

    #[test]
    fn review_corrupt_pcm_is_not_returned_from_cache_or_after_reload() {
        let dir = TempDir::new("corrupt-pcm");
        let store = FsPersistStore::new(&dir.0);
        let id = [1; 16];
        let mut seg = StoredSegment {
            id, session: [2; 16], seq: 1, start_ms: 0, duration_ms: 4,
            wav_bytes: make_wav(64, 1),
        };
        store.put_segment(seg.clone()).unwrap();
        seg.wav_bytes[44] ^= 1;
        assert!(store.put_segment(seg.clone()).is_err());
        std::fs::write(dir.0.join(format!("{}.wav", hex_id(&id))), &seg.wav_bytes).unwrap();
        assert!(store.get_segment(&id).is_none());
        assert!(FsPersistStore::new(&dir.0).get_segment(&id).is_none());
    }

    #[test]
    fn review_export_order_keeps_sessions_contiguous_across_clock_rollback() {
        let dir = TempDir::new("order");
        let store = FsPersistStore::new(&dir.0);
        for (id, session, seq, start_ms) in [(1, 1, 1, 100), (2, 1, 2, 0), (3, 2, 1, 110), (4, 2, 2, 50)] {
            store.put_segment(StoredSegment {
                id: [id; 16], session: [session; 16], seq, start_ms, duration_ms: 4,
                wav_bytes: make_wav(64, id.into()),
            }).unwrap();
        }
        let rows = FsPersistStore::new(&dir.0).list_segments();
        assert_eq!(rows.iter().map(|row| row.id[0]).collect::<Vec<_>>(), [1, 2, 3, 4]);
    }

    #[test]
    fn review_sync_preserves_watch_order_across_sessions_and_clock_rollback() {
        let dir = TempDir::new("sessions");
        let stage = TempDir::new("sessions-stage");
        let store = FsPersistStore::new(&dir.0);
        let mut watch = MiniWatch::new(4, true);
        for (idx, seg) in watch.segments.iter_mut().enumerate() {
            let mut manifest = crate::manifest::parse(&seg.manifest_bytes, &seg.entry.id).unwrap();
            manifest.start_ms = [100, 0, 50, 0][idx];
            manifest.session = [if idx < 2 { 9 } else { 1 }; 16];
            manifest.seq = (idx % 2 + 1) as u64;
            manifest.segments[0].first = (manifest.seq - 1) * 64;
            seg.entry.start_ms = manifest.start_ms;
            seg.entry.session = manifest.session;
            seg.entry.seq = manifest.seq;
            seg.manifest_bytes = crate::manifest::encode(&manifest);
            seg.manifest_hash = crate::storage::sha256(&seg.manifest_bytes);
        }
        let ids: Vec<_> = watch.segments.iter().map(|seg| seg.entry.id).collect();
        let mut state = SyncState::new();
        state.selected_addr = "watch".into();
        drive_sync_to_completion(&mut state, &mut watch, &store, &stage.0, "watch", |_, _| {});
        assert!(state.last_error.is_none());
        assert!(watch.segments.is_empty());
        let rows = FsPersistStore::new(&dir.0).export_rows().unwrap();
        assert_eq!(rows.iter().map(|row| row.id).collect::<Vec<_>>(), ids);
    }

    #[test]
    fn review_multi_wav_manifest_never_authorizes_partial_commit() {
        let dir = TempDir::new("multi");
        let stage = TempDir::new("multi-stage");
        let store = FsPersistStore::new(&dir.0);
        let mut watch = MiniWatch::new(1, true);
        let seg = &mut watch.segments[0];
        let mut manifest = crate::manifest::parse(&seg.manifest_bytes, &seg.entry.id).unwrap();
        let mut second = manifest.segments[0].clone();
        second.number = 2;
        second.first = manifest.frames;
        manifest.frames += second.frames;
        manifest.segments.push(second);
        seg.manifest_bytes = crate::manifest::encode(&manifest);
        seg.manifest_hash = crate::storage::sha256(&seg.manifest_bytes);
        let mut state = SyncState::new();
        state.selected_addr = "watch".into();
        drive_sync_to_completion(&mut state, &mut watch, &store, &stage.0, "watch", |op, _| {
            assert!(!matches!(op, 4 | 5));
        });
        assert!(state.last_error.is_some());
        assert!(store.summaries().is_empty());
        assert_eq!(watch.segments.len(), 1);
    }

    #[test]
    fn review_export_streams_whole_segments_and_fails_if_a_later_file_changes() {
        let dir = TempDir::new("stream");
        let store = FsPersistStore::new(&dir.0);
        for seq in 1..=3 {
            store.put_segment(StoredSegment {
                id: [seq; 16], session: [8; 16], seq: seq.into(), start_ms: 0, duration_ms: 4,
                wav_bytes: make_wav(64, seq.into()),
            }).unwrap();
        }
        let parts: Vec<_> = stitched_parts(&store, store.export_rows().unwrap()).unwrap()
            .collect::<Result<_, _>>().unwrap();
        let mut expected = make_wav(192, 0);
        for (i, samples) in expected[44..].chunks_mut(128).enumerate() {
            samples.copy_from_slice(&make_wav(64, i as u16 + 1)[44..]);
        }
        assert_eq!(parts.concat(), expected);
        let mut stream = stitched_parts(&store, store.export_rows().unwrap()).unwrap();
        assert_eq!(stream.next().unwrap().unwrap().len(), 172);
        std::fs::remove_file(dir.0.join(format!("{}.wav", hex_id(&[2; 16])))).unwrap();
        assert!(stream.next().unwrap().is_err());
        assert!(FsPersistStore::new(&dir.0).export_rows().is_err());
    }

    #[test]
    fn review_wav_header_and_hex_reject_malformed_input() {
        assert!(persist::decode_hex_16(&format!("aé{}", "0".repeat(29))).is_none());
        let mut wav = make_wav(64, 1);
        wav[40] ^= 2;
        assert!(!persist::is_valid_wav(&wav));
        assert!(persist::stitch_wav_segments(&[&wav]).is_err());
    }

    #[test]
    fn persist_before_commit_never_emits_commit_when_persist_fails() {
        let stage = TempDir::new("pbc-fail");
        let mut watch = MiniWatch::new(1, true);
        let mut state = SyncState::new();
        state.selected_addr = "AA:BB:CC:DD:EE:01".to_string();
        let store = FailingPersistStore;
        let mut saw_commit = false;

        drive_sync_to_completion(
            &mut state,
            &mut watch,
            &store,
            &stage.0,
            "AA:BB:CC:DD:EE:01",
            |op, _| {
                if op == 5 {
                    saw_commit = true;
                }
            },
        );

        assert!(!saw_commit, "COMMIT must NEVER be emitted when persist fails");
        assert_eq!(watch.commits_received, 0);
        assert_eq!(watch.segments.len(), 1, "watch must retain unpersisted file");
        assert!(!state.syncing);
        assert_eq!(state.status, "Persist failed (watch kept file)");
        assert!(state.last_error.as_deref().unwrap().contains("simulated disk full"));
    }

    #[test]
    fn persist_before_commit_never_emits_commit_when_verification_fails() {
        let stage = TempDir::new("pbc-phantom");
        let mut watch = MiniWatch::new(1, true);
        let mut state = SyncState::new();
        state.selected_addr = "AA:BB:CC:DD:EE:01".to_string();
        let store = PhantomPersistStore;
        let mut saw_commit = false;

        drive_sync_to_completion(
            &mut state,
            &mut watch,
            &store,
            &stage.0,
            "AA:BB:CC:DD:EE:01",
            |op, _| {
                if op == 5 {
                    saw_commit = true;
                }
            },
        );

        assert!(!saw_commit, "COMMIT must NEVER be emitted if has_segment verification fails");
        assert_eq!(watch.commits_received, 0);
        assert_eq!(watch.segments.len(), 1);
        assert!(!state.syncing);
        assert_eq!(state.status, "Persist failed (watch kept file)");
    }

    #[test]
    fn persist_before_commit_persists_before_sending_commit_and_cleans_staging_on_receipt() {
        let stage = TempDir::new("pbc-ok-stage");
        let persist_dir = TempDir::new("pbc-ok-persist");
        let store = FsPersistStore::new(&persist_dir.0);
        let mut watch = MiniWatch::new(1, true);
        let seg_id = watch.segments[0].entry.id;
        let seg_wav_path = stage.0.join(format!("{}-1.wav", hex_id(&seg_id)));
        let mut state = SyncState::new();
        state.selected_addr = "AA:BB:CC:DD:EE:02".to_string();

        let mut persisted_before_commit = false;
        drive_sync_to_completion(
            &mut state,
            &mut watch,
            &store,
            &stage.0,
            "AA:BB:CC:DD:EE:02",
            |op, st| {
                if op == 5 {
                    // At the exact moment COMMIT is emitted, segment MUST already be in durable store.
                    persisted_before_commit = st.has_segment(&seg_id);
                }
            },
        );

        assert!(persisted_before_commit, "segment must be durably persisted BEFORE COMMIT");
        assert_eq!(watch.commits_received, 1);
        assert!(watch.segments.is_empty(), "watch freed segment after COMMIT");
        assert!(store.has_segment(&seg_id));
        assert!(!seg_wav_path.exists(), "temporary staging wav must be removed on RECEIPT");
        assert!(!state.syncing);
        assert!(state.last_error.is_none());
    }

    #[test]
    fn duplicate_id_across_list_pages_never_commits_or_reports_success() {
        let stage = TempDir::new("duplicate-list-stage");
        let dir = TempDir::new("duplicate-list-persist");
        let store = FsPersistStore::new(&dir.0);
        let mut watch = MiniWatch::new(5, false);
        watch.segments[4].entry.id = watch.segments[0].entry.id;
        let mut state = SyncState::new();
        let addr = "test-watch";
        state.selected_addr = addr.into();
        drive_sync_to_completion(&mut state, &mut watch, &store, &stage.0, addr, |_, _| {});
        assert_eq!(watch.commits_received, 0);
        assert!(state.last_error.is_some() && !state.syncing);
        assert_eq!(store.count(), 0);
        watch.segments.pop();
        drive_sync_to_completion(&mut state, &mut watch, &store, &stage.0, addr, |_, _| {});
        assert_eq!(watch.commits_received, 4);
        assert_eq!(store.count(), 4);
        assert!(state.last_error.is_none());
    }

    #[test]
    fn multi_batch_sync_drains_more_than_32_segments_and_stops_when_empty() {
        let stage = TempDir::new("batch-35-stage");
        let persist_dir = TempDir::new("batch-35-persist");
        let store = FsPersistStore::new(&persist_dir.0);
        let mut watch = MiniWatch::new(35, true);
        let mut state = SyncState::new();
        state.selected_addr = "AA:BB:CC:DD:EE:03".to_string();

        drive_sync_to_completion(
            &mut state,
            &mut watch,
            &store,
            &stage.0,
            "AA:BB:CC:DD:EE:03",
            |_, _| {},
        );

        // Batch 1 (32) + Batch 2 (3) + Batch 3 (0 -> stops) = 3 LIST passes.
        assert_eq!(watch.list_calls, 3);
        assert_eq!(watch.commits_received, 35);
        assert!(watch.segments.is_empty());
        assert_eq!(store.list_segments().len(), 35);
        assert!(!state.syncing);
        assert!(state.last_error.is_none());
        assert_eq!(state.status, "Synced 35 segments");
    }

    #[test]
    fn multi_batch_sync_terminates_without_looping_when_watch_autofree_is_off() {
        let stage = TempDir::new("batch-nofree-stage");
        let persist_dir = TempDir::new("batch-nofree-persist");
        let store = FsPersistStore::new(&persist_dir.0);
        // auto_free = false: watch keeps segments after COMMIT.
        let mut watch = MiniWatch::new(3, false);
        let mut state = SyncState::new();
        state.selected_addr = "AA:BB:CC:DD:EE:04".to_string();

        drive_sync_to_completion(
            &mut state,
            &mut watch,
            &store,
            &stage.0,
            "AA:BB:CC:DD:EE:04",
            |_, _| {},
        );

        // Batch 1 syncs 3 -> triggers Batch 2 LIST -> all 3 already in PERSIST -> stops immediately!
        assert_eq!(watch.list_calls, 2);
        assert_eq!(watch.commits_received, 3);
        assert_eq!(watch.segments.len(), 3);
        assert_eq!(store.list_segments().len(), 3);
        assert!(!state.syncing);
        assert!(state.last_error.is_none());
        assert_eq!(state.status, "Synced 3 segments");
    }

    #[test]
    fn auto_sync_timer_decision_respects_toggle_idle_and_exporting() {
        let stage = TempDir::new("autosync-timer");
        let mut state = SyncState::new();
        state.selected_addr = "AA:BB:CC:DD:EE:05".to_string();

        // Auto-sync OFF -> timer tick does nothing.
        assert_eq!(state.handle_timer_tick(&stage.0), TimerTickAction::None);

        // Auto-sync ON + idle + device selected -> triggers sync.
        state.auto_sync = true;
        assert_eq!(state.handle_timer_tick(&stage.0), TimerTickAction::TriggerAutoSync);

        // Auto-sync ON + exporting -> defers sync and reschedules timer.
        state.exporting = true;
        assert_eq!(state.handle_timer_tick(&stage.0), TimerTickAction::RescheduleAutoSync);

        // Auto-sync ON + no device selected -> does nothing.
        state.exporting = false;
        state.selected_addr.clear();
        assert_eq!(state.handle_timer_tick(&stage.0), TimerTickAction::None);
    }

    #[test]
    fn export_filenames_use_utc_and_relative_timestamps() {
        let dec_2026 = (20_803u64 * 86_400 + 20 * 3_600 + 15 * 60 + 30) * 1_000;
        let seg_utc = StoredSegment {
            id: [1; 16],
            session: [2; 16],
            seq: 7,
            start_ms: dec_2026,
            duration_ms: 8_190,
            wav_bytes: make_wav(4, 0),
        };
        assert_eq!(
            single_export_filename(&seg_utc),
            "daily-record_20261216_201530_seg7.wav"
        );
        assert_eq!(
            stitched_export_filename(&[seg_utc.clone(), seg_utc]),
            "daily-record_20261216_201530_stitched_2segs.wav"
        );

        let seg_rel = StoredSegment {
            id: [3; 16],
            session: [4; 16],
            seq: 1,
            start_ms: 8_190,
            duration_ms: 8_190,
            wav_bytes: make_wav(4, 0),
        };
        assert_eq!(
            single_export_filename(&seg_rel),
            "daily-record_t8190ms_seg1.wav"
        );
        assert_eq!(
            stitched_export_filename(&[seg_rel]),
            "daily-record_t8190ms_stitched_1segs.wav"
        );
    }

    #[test]
    fn persist_before_commit_rejects_non_wav_payload_without_commit() {
        let stage = TempDir::new("pbc-nonwav-stage");
        let persist_dir = TempDir::new("pbc-nonwav-persist");
        let store = FsPersistStore::new(&persist_dir.0);
        let mut watch = MiniWatch::new(1, true);
        // Replace watch segment payload with non-WAV bytes (still valid manifest hash).
        let bad_audio = b"NOT_A_RIFF_WAV_HEADER_012345678901234567890123456789".to_vec();
        let seg = &mut watch.segments[0];
        let bad_manifest = crate::manifest::Manifest {
            id: seg.entry.id,
            session: seg.entry.session,
            seq: seg.entry.seq,
            start_ms: seg.entry.start_ms,
            reason: 0,
            frames: 4,
            gaps: vec![],
            segments: vec![crate::manifest::SegmentInfo {
                number: 1,
                first: 0,
                frames: 4,
                rate: 16_000,
                channels: 1,
                bytes: bad_audio.len() as u32,
                hash: crate::storage::sha256(&bad_audio),
            }],
        };
        seg.wav = bad_audio;
        seg.entry.bytes = seg.wav.len() as u64;
        seg.manifest_bytes = crate::manifest::encode(&bad_manifest);
        seg.manifest_hash = crate::storage::sha256(&seg.manifest_bytes);

        let mut state = SyncState::new();
        state.selected_addr = "AA:BB:CC:DD:EE:06".to_string();
        let mut saw_commit = false;

        drive_sync_to_completion(
            &mut state,
            &mut watch,
            &store,
            &stage.0,
            "AA:BB:CC:DD:EE:06",
            |op, _| {
                if op == 5 {
                    saw_commit = true;
                }
            },
        );

        assert!(!saw_commit, "COMMIT must NEVER be emitted for invalid WAV");
        assert_eq!(watch.commits_received, 0);
        assert_eq!(watch.segments.len(), 1);
        assert!(store.list_segments().is_empty());
        assert_eq!(state.status, "Persist failed (watch kept file)");
    }

    #[test]
    fn multi_batch_sync_respects_max_batch_rounds_safety_cap() {
        let stage = TempDir::new("batch-cap-stage");
        let persist_dir = TempDir::new("batch-cap-persist");
        let store = FsPersistStore::new(&persist_dir.0);
        let mut state = SyncState::new();
        state.selected_addr = "AA:BB:CC:DD:EE:07".to_string();
        state.syncing = true;
        state.batch_synced = 32;
        state.batch_rounds = MAX_BATCH_ROUNDS;

        let action = state.begin_next_transfer(&store, &stage.0);
        assert_eq!(action, NextAction::SyncFinished);
        assert!(!state.syncing);
        assert!(state.list_session.is_none());
        assert!(state.status.contains("batch limit reached"));
    }

    #[test]
    fn consecutive_auto_sync_polls_reuse_watch_session_and_recover_after_export_restart() {
        let stage = TempDir::new("autosync-session-stage");
        let persist_dir = TempDir::new("autosync-session-persist");
        let store = FsPersistStore::new(&persist_dir.0);
        let mut watch = MiniWatch::new(2, true);
        let mut state = SyncState::new();
        state.selected_addr = "AA:BB:CC:DD:EE:08".to_string();

        // Poll 1: drains initial 2 segments.
        drive_sync_to_completion(&mut state, &mut watch, &store, &stage.0, "AA:BB:CC:DD:EE:08", |_, _| {});
        assert_eq!(store.list_segments().len(), 2);
        assert!(state.last_error.is_none());
        let first_tid = watch.bound_transfer;
        assert_ne!(first_tid, 0);

        // Watch seals 2 new segments while export remains ON -> Poll 2 MUST reuse bound_transfer!
        watch.seal_more(2);
        drive_sync_to_completion(&mut state, &mut watch, &store, &stage.0, "AA:BB:CC:DD:EE:08", |_, _| {});
        assert_eq!(store.list_segments().len(), 4);
        assert!(state.last_error.is_none());
        assert_eq!(watch.bound_transfer, first_tid, "must reuse active transfer_id on same export session");

        // Poll 3 with 0 pending watch segments -> shows saved count cleanly.
        drive_sync_to_completion(&mut state, &mut watch, &store, &stage.0, "AA:BB:CC:DD:EE:08", |_, _| {});
        assert!(state.last_error.is_none());
        assert_eq!(state.status, "Up to date (4 saved)");

        // Watch toggles Export OFF -> ON (retiring first_tid) and seals 1 more segment.
        watch.simulate_export_restart();
        watch.seal_more(1);
        drive_sync_to_completion(&mut state, &mut watch, &store, &stage.0, "AA:BB:CC:DD:EE:08", |_, _| {});
        assert_eq!(store.list_segments().len(), 5);
        assert!(state.last_error.is_none());
        assert_ne!(watch.bound_transfer, 0);
        assert_ne!(watch.bound_transfer, first_tid, "must switch to fresh transfer_id after watch restart");
    }

    #[test]
    fn v4_timeout_retries_only_the_current_hello_once() {
        let stage = TempDir::new("v4-timer");
        let mut state = SyncState::new();
        let hello = state.start_list_pass("watch".into(), String::new()).unwrap();
        state.timer_id = Some(42);
        state.timer_mode = TimerMode::Retry;
        for other in [
            r#"{"timerId":41,"kind":"timeout","payload":"daily_record_sync_tick"}"#,
            r#"{"timerId":42,"kind":"interval","payload":"daily_record_sync_tick"}"#,
            r#"{"timerId":42,"kind":"timeout","payload":"other"}"#,
            SYNC_TIMER_PAYLOAD,
            "{",
            "{}",
        ] {
            assert_eq!(state.handle_timer_event(other, &stage.0), TimerTickAction::None);
        }
        assert_eq!(state.timer_id, Some(42));
        let event = r#"{"kind":"timeout","payload":"daily_record_sync_tick","timerId":42}"#;
        assert_eq!(state.handle_timer_event(event, &stage.0), TimerTickAction::SendRetry("watch".into(), hello));
        assert_eq!(state.handle_timer_event(event, &stage.0), TimerTickAction::None);
        assert_eq!(state.list_session.unwrap().retries, 1);
    }

    #[test]
    fn v4_timeout_starts_auto_sync_only_when_armed() {
        let stage = TempDir::new("v4-auto");
        let mut state = SyncState::new();
        state.selected_addr = "watch".into();
        state.auto_sync = true;
        state.timer_id = Some(7);
        state.timer_mode = TimerMode::AutoSync;
        let event = r#"{"timerId":7,"kind":"timeout","payload":"daily_record_sync_tick"}"#;
        assert_eq!(state.handle_timer_event(event, &stage.0), TimerTickAction::TriggerAutoSync);
        assert_eq!(state.handle_timer_event(event, &stage.0), TimerTickAction::None);
    }

    #[test]
    fn lost_caps_do_not_strand_a_bound_or_restarted_export() {
        for (established, restart) in [(false, false), (true, false), (true, true)] {
            let stage = TempDir::new("caps-stage");
            let dir = TempDir::new("caps-store");
            let store = FsPersistStore::new(&dir.0);
            let mut watch = MiniWatch::new(0, true);
            let mut state = SyncState::new();
            state.selected_addr = "watch".into();
            if established {
                drive_sync_to_completion(&mut state, &mut watch, &store, &stage.0, "watch", |_, _| {});
            }
            if restart { watch.simulate_export_restart(); }
            watch.seal_more(1);
            let mut delayed = Vec::<Vec<u8>>::new();
            for _ in 0..2 {
                let mut hello = state.start_list_pass("watch".into(), String::new()).unwrap();
                let mut lost = Vec::new();
                loop {
                    for reply in &delayed {
                        assert_eq!(state.handle_incoming_frame("watch", reply, &store, &stage.0), NextAction::None);
                    }
                    assert_eq!(wire::decode(&hello).unwrap().opcode, 1);
                    if let Some(caps) = watch.handle(&hello) { lost.push(caps); }
                    match state.handle_timer_tick(&stage.0) {
                        TimerTickAction::SendRetry(_, retry) => hello = retry,
                        TimerTickAction::RetryExhausted => break,
                        other => panic!("unexpected timer {other:?}"),
                    }
                }
                delayed.extend(lost);
                assert!(!state.syncing && state.last_error.is_some());
                assert_eq!(store.count(), 0);
            }
            let bound = watch.bound_transfer;
            let last = watch.last_request;
            drive_sync_to_completion(&mut state, &mut watch, &store, &stage.0, "watch", |_, _| {});
            assert_eq!(state.last_error, None, "established={established}, restart={restart}");
            assert_eq!(store.count(), 1);
            assert_eq!(watch.commits_received, 1);
            assert_eq!(watch.bound_transfer, bound);
            assert!(watch.last_request > last);
        }
    }

    #[test]
    fn watch_errors_relist_on_next_sync_with_bound_session_and_new_requests() {
        for (op, code) in [(4, 4), (5, 4), (3, 5), (4, 5), (4, 8), (5, 8)] {
            let stage = TempDir::new("watch-error-stage");
            let dir = TempDir::new("watch-error-store");
            let store = FsPersistStore::new(&dir.0);
            let mut watch = MiniWatch::new(1, true);
            watch.fail_once = Some((op, code));
            let mut state = SyncState::new();
            state.selected_addr = "watch".into();
            drive_sync_to_completion(&mut state, &mut watch, &store, &stage.0, "watch", |_, _| {});

            assert!(!state.syncing);
            assert!(state.last_error.as_deref().unwrap().contains(&format!("op={op} code={code}")));
            assert_eq!((watch.list_calls, watch.commits_received), (1, 0));
            assert_eq!(store.count(), usize::from(op == 5));
            assert_eq!(state.handle_timer_tick(&stage.0), TimerTickAction::None);

            // A changed snapshot must replace the stale selection. A failed COMMIT
            // must reuse the verified local WAV after a fresh LIST and SELECT.
            if code == 5 {
                watch.segments.clear();
                watch.seal_more(1);
            }
            let expected_id = watch.segments[0].entry.id;
            let bound = watch.bound_transfer;
            let mut outbound = state.start_list_pass("watch".into(), String::new()).unwrap();
            let mut ops = Vec::new();
            for _ in 0..7 {
                let req = wire::decode(&outbound).unwrap();
                assert_eq!(req.transfer, bound);
                assert!(req.request > watch.last_request);
                ops.push(req.opcode);
                let resp = watch.handle(&outbound).unwrap();
                let mut action = state.handle_incoming_frame("watch", &resp, &store, &stage.0);
                if action == NextAction::StartNextTransfer {
                    action = state.begin_next_transfer(&store, &stage.0);
                }
                match action {
                    NextAction::Send(_, bytes) => outbound = bytes,
                    NextAction::SyncFinished => break,
                    other => panic!("unexpected recovery action {other:?}"),
                }
            }
            let expected = if op == 5 { vec![1, 2, 3, 5, 1, 2] } else { vec![1, 2, 3, 4, 5, 1, 2] };
            assert_eq!(ops, expected);
            assert!(!state.syncing);
            assert_eq!(state.last_error, None);
            assert_eq!((watch.list_calls, watch.commits_received), (3, 1));
            assert!(store.has_segment(&expected_id));
        }
    }

    #[test]
    fn lost_receipt_timeout_cleans_staging_and_advances_request_id_for_recovery() {
        let stage = TempDir::new("lost-receipt-stage");
        let persist_dir = TempDir::new("lost-receipt-persist");
        let store = FsPersistStore::new(&persist_dir.0);
        let mut watch = MiniWatch::new(2, true);
        let seg1_id = watch.segments[0].entry.id;
        let seg1_stage_wav = stage.0.join(format!("{}-1.wav", hex_id(&seg1_id)));
        let addr = "AA:BB:CC:DD:EE:09";
        let mut state = SyncState::new();
        state.selected_addr = addr.to_string();

        // Drive until COMMIT is emitted for seg 1, then DROP the watch's RECEIPT!
        let mut outbound = state.start_list_pass(addr.to_string(), "Connecting...".to_string()).unwrap();
        loop {
            let op = wire::decode(&outbound).unwrap().opcode;
            let resp = watch.handle(&outbound).unwrap();
            if op == 5 {
                // Watch processed COMMIT & deleted seg 1, but BLE dropped RECEIPT!
                assert!(store.has_segment(&seg1_id), "seg 1 already durably persisted");
                break;
            }
            let mut action = state.handle_incoming_frame(addr, &resp, &store, &stage.0);
            loop {
                match action {
                    NextAction::Send(_, next_bytes) => {
                        outbound = next_bytes;
                        break;
                    }
                    NextAction::StartNextTransfer => {
                        action = state.begin_next_transfer(&store, &stage.0);
                    }
                    other => panic!("unexpected action before COMMIT: {other:?}"),
                }
            }
        }

        // Exhaust all 3 COMMIT retries without receiving RECEIPT.
        for _ in 0..3 {
            assert!(matches!(state.handle_timer_tick(&stage.0), TimerTickAction::SendRetry(_, _)));
        }
        assert_eq!(state.handle_timer_tick(&stage.0), TimerTickAction::RetryExhausted);
        assert!(!state.syncing);
        assert!(store.has_segment(&seg1_id), "durable persist copy remains intact");
        assert!(!seg1_stage_wav.exists(), "staging wav must be cleaned up on timeout");

        // Subsequent Auto-Sync poll must succeed cleanly and pull seg 2 with monotonic request IDs!
        drive_sync_to_completion(&mut state, &mut watch, &store, &stage.0, addr, |_, _| {});
        assert!(state.last_error.is_none());
        assert_eq!(store.list_segments().len(), 2);
        assert!(watch.segments.is_empty());
    }

    #[test]
    fn page_rejects_non_monotonic_cursor_and_bad_flags() {
        let stage = TempDir::new("bad-page-stage");
        let persist_dir = TempDir::new("bad-page-persist");
        let store = FsPersistStore::new(&persist_dir.0);
        let addr = "AA:BB:CC:DD:EE:10";
        let sample_entry = MiniWatch::make_seg(1).entry;

        // Case 1: Non-zero next_cursor with flags == 0 MUST be rejected!
        let mut state = SyncState::new();
        state.selected_addr = addr.to_string();
        let hello = state.start_list_pass(addr.to_string(), "Connecting...".to_string()).unwrap();
        let hf = wire::decode(&hello).unwrap();
        let caps = wire::encode(&wire::Frame {
            opcode: 129,
            flags: 0,
            payload: vec![0x84, 1, 0x19, 1, 0xc0, 1, 0xf5],
            ..hf
        })
        .unwrap();
        let NextAction::Send(_, list_req) = state.handle_incoming_frame(addr, &caps, &store, &stage.0) else {
            panic!("expected LIST request");
        };
        let lf = wire::decode(&list_req).unwrap();
        let bad_flags_page = wire::encode(&wire::Frame {
            opcode: 130,
            flags: 0,
            payload: control::encode_page(4, &[sample_entry.clone()]),
            ..lf
        })
        .unwrap();
        let action = state.handle_incoming_frame(addr, &bad_flags_page, &store, &stage.0);
        assert_eq!(action, NextAction::SyncFinished);
        assert!(!state.syncing);
        assert!(state.last_error.as_deref().unwrap().contains("Invalid PAGE cursor"));

        // Case 2: Valid page 1 (cursor -> 4, flags == 1), then page 2 repeats cursor == 4 (non-monotonic)!
        let mut state2 = SyncState::new();
        state2.selected_addr = addr.to_string();
        let hello2 = state2.start_list_pass(addr.to_string(), "Connecting...".to_string()).unwrap();
        let hf2 = wire::decode(&hello2).unwrap();
        let caps2 = wire::encode(&wire::Frame {
            opcode: 129,
            flags: 0,
            payload: vec![0x84, 1, 0x19, 1, 0xc0, 1, 0xf5],
            ..hf2
        })
        .unwrap();
        let NextAction::Send(_, list_req1) = state2.handle_incoming_frame(addr, &caps2, &store, &stage.0) else {
            panic!("expected LIST(0)");
        };
        let lf1 = wire::decode(&list_req1).unwrap();
        let page1 = wire::encode(&wire::Frame {
            opcode: 130,
            flags: 1,
            payload: control::encode_page(4, &[sample_entry.clone()]),
            ..lf1
        })
        .unwrap();
        let NextAction::Send(_, list_req2) = state2.handle_incoming_frame(addr, &page1, &store, &stage.0) else {
            panic!("expected LIST(4)");
        };
        let lf2 = wire::decode(&list_req2).unwrap();
        let non_monotonic_page2 = wire::encode(&wire::Frame {
            opcode: 130,
            flags: 1,
            payload: control::encode_page(4, &[sample_entry]),
            ..lf2
        })
        .unwrap();
        let action2 = state2.handle_incoming_frame(addr, &non_monotonic_page2, &store, &stage.0);
        assert_eq!(action2, NextAction::SyncFinished);
        assert!(!state2.syncing);
        assert!(state2.last_error.as_deref().unwrap().contains("Invalid PAGE cursor"));
    }

    #[test]
    fn sync_8khz_segment_end_to_end_persists_and_stitches() {
        let stage = TempDir::new("sync-8k-stage");
        let persist_dir = TempDir::new("sync-8k-persist");
        let store = FsPersistStore::new(&persist_dir.0);

        let mut wav = make_wav(64, 1);
        wav[24..28].copy_from_slice(&8_000u32.to_le_bytes());
        wav[28..32].copy_from_slice(&16_000u32.to_le_bytes());
        let session = [0x55; 16];
        let mut id = [0u8; 16];
        id[0..8].copy_from_slice(&session[0..8]);
        id[8..16].copy_from_slice(&1u64.to_be_bytes());
        let start_ms = persist::EPOCH_2020_MS + 10_000;
        let manifest = crate::manifest::Manifest {
            id,
            session,
            seq: 1,
            start_ms,
            reason: 0,
            frames: 64,
            gaps: vec![],
            segments: vec![crate::manifest::SegmentInfo {
                number: 1,
                first: 0,
                frames: 64,
                rate: 8_000,
                channels: 1,
                bytes: wav.len() as u32,
                hash: crate::storage::sha256(&wav),
            }],
        };
        let manifest_bytes = crate::manifest::encode(&manifest);
        let manifest_hash = crate::storage::sha256(&manifest_bytes);
        let seg = WatchSeg {
            entry: control::Entry {
                id,
                session,
                seq: 1,
                start_ms,
                duration_ms: 8,
                bytes: wav.len() as u64,
                interrupted: false,
            },
            manifest_bytes,
            manifest_hash,
            wav,
        };
        let mut watch = MiniWatch::new(0, false);
        watch.segments = vec![seg];
        watch.next_seq = 2;
        let mut state = SyncState::new();
        state.selected_addr = "AA:BB:CC:DD:EE:88".to_string();

        drive_sync_to_completion(&mut state, &mut watch, &store, &stage.0, "AA:BB:CC:DD:EE:88", |_, _| {});

        assert_eq!(state.last_error, None);
        assert_eq!(state.status, "Synced 1 segments");
        let saved = store.list_segments();
        assert_eq!(saved.len(), 1);
        let stitched = persist::stitch_wav_segments(&[&saved[0].wav_bytes]).unwrap();
        assert_eq!(&stitched[24..28], &8_000u32.to_le_bytes());
    }

    #[test]
    fn sync_adpcm2_segment_end_to_end_decodes_and_stitches() {
        let stage = TempDir::new("sync-adpcm2-stage");
        let persist_dir = TempDir::new("sync-adpcm2-persist");
        let store = FsPersistStore::new(&persist_dir.0);

        let blocks = 2u32;
        let data_bytes = blocks * crate::adpcm2::BLOCK_BYTES as u32;
        let frames = u64::from(blocks) * crate::adpcm2::BLOCK_SAMPLES as u64;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&crate::adpcm2::WAV_FORMAT_ADPCM2.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&crate::adpcm2::ADPCM2_RATE_HZ.to_le_bytes());
        wav.extend_from_slice(&crate::adpcm2::ADPCM2_BYTES_PER_SEC.to_le_bytes());
        wav.extend_from_slice(&(crate::adpcm2::BLOCK_BYTES as u16).to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        wav.resize(44 + data_bytes as usize, 0);

        let session = [0x66; 16];
        let mut id = [0u8; 16];
        id[0..8].copy_from_slice(&session[0..8]);
        id[8..16].copy_from_slice(&1u64.to_be_bytes());
        let start_ms = persist::EPOCH_2020_MS + 20_000;
        let manifest = crate::manifest::Manifest {
            id,
            session,
            seq: 1,
            start_ms,
            reason: 0,
            frames,
            gaps: vec![],
            segments: vec![crate::manifest::SegmentInfo {
                number: 1,
                first: 0,
                frames,
                rate: crate::adpcm2::ADPCM2_RATE_HZ,
                channels: 1,
                bytes: wav.len() as u32,
                hash: crate::storage::sha256(&wav),
            }],
        };
        let manifest_bytes = crate::manifest::encode(&manifest);
        let manifest_hash = crate::storage::sha256(&manifest_bytes);
        let seg = WatchSeg {
            entry: control::Entry {
                id,
                session,
                seq: 1,
                start_ms,
                duration_ms: frames * 1000 / u64::from(crate::adpcm2::ADPCM2_RATE_HZ),
                bytes: wav.len() as u64,
                interrupted: false,
            },
            manifest_bytes,
            manifest_hash,
            wav,
        };
        let mut watch = MiniWatch::new(0, false);
        watch.segments = vec![seg];
        watch.next_seq = 2;
        let mut state = SyncState::new();
        state.selected_addr = "AA:BB:CC:DD:EE:99".to_string();

        drive_sync_to_completion(&mut state, &mut watch, &store, &stage.0, "AA:BB:CC:DD:EE:99", |_, _| {});

        assert_eq!(state.last_error, None);
        assert_eq!(state.status, "Synced 1 segments");
        let saved = store.list_segments();
        assert_eq!(saved.len(), 1);
        let stitched = persist::stitch_wav_segments(&[&saved[0].wav_bytes]).unwrap();
        assert_eq!(u16::from_le_bytes([stitched[20], stitched[21]]), 1);
        assert_eq!(&stitched[24..28], &8_000u32.to_le_bytes());
        assert_eq!(stitched.len(), 44 + (frames as usize) * 2);
    }
}
