//! Persistent storage abstraction for AstroBox plugin state and downloaded segments.
//!
//! Backed by either an in-memory store (`SessionPersistStore`) or a filesystem
//! store (`FsPersistStore`) using the AstroBox v4 WASI persistent `/data`
//! directory (`"storage_dirs": true` -> `/data/persist`).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredSegment {
    pub id: [u8; 16],
    pub session: [u8; 16],
    pub seq: u64,
    pub start_ms: u64,
    pub duration_ms: u64,
    pub wav_bytes: Vec<u8>,
}

/// Abstraction over plugin persistence across reloads.
pub trait PersistStore: Send + Sync {
    fn put_segment(&self, seg: StoredSegment) -> Result<(), String>;
    fn put_verified(&self, seg: StoredSegment, _manifest: [u8; 32]) -> Result<(), String> {
        self.put_segment(seg)
    }
    fn verify_existing(&self, _id: &[u8; 16], _digest: &[u8; 32]) -> Result<(), String> {
        Err("durable recording verification unavailable".into())
    }
    fn count(&self) -> usize { self.list_segments().len() }
    fn get_segment(&self, id: &[u8; 16]) -> Option<StoredSegment>;
    fn list_segments(&self) -> Vec<StoredSegment>;
    fn has_segment(&self, id: &[u8; 16]) -> bool;
    fn clear(&self);
}

/// Session-scoped in-memory fallback until AstroBox-NG persistent storage lands.
pub struct SessionPersistStore {
    segments: Mutex<BTreeMap<[u8; 16], StoredSegment>>,
}

impl SessionPersistStore {
    pub const fn new() -> Self {
        Self {
            segments: Mutex::new(BTreeMap::new()),
        }
    }
}

impl PersistStore for SessionPersistStore {
    fn put_segment(&self, seg: StoredSegment) -> Result<(), String> {
        let mut guard = self
            .segments
            .lock()
            .map_err(|_| "persist lock poisoned".to_string())?;
        guard.insert(seg.id, seg);
        Ok(())
    }

    fn get_segment(&self, id: &[u8; 16]) -> Option<StoredSegment> {
        self.segments.lock().ok()?.get(id).cloned()
    }

    fn list_segments(&self) -> Vec<StoredSegment> {
        let Ok(guard) = self.segments.lock() else {
            return Vec::new();
        };
        let mut items: Vec<StoredSegment> = guard.values().cloned().collect();
        items.sort_by_key(|s| (s.start_ms, s.session, s.seq));
        items
    }

    fn has_segment(&self, id: &[u8; 16]) -> bool {
        self.segments
            .lock()
            .ok()
            .is_some_and(|guard| guard.contains_key(id))
    }

    fn clear(&self) {
        if let Ok(mut guard) = self.segments.lock() {
            guard.clear();
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct SegmentMeta {
    id_hex: String,
    session_hex: String,
    seq: u64,
    start_ms: u64,
    duration_ms: u64,
    wav_len: usize,
    #[serde(default)]
    sha256: Option<[u8; 32]>,
    #[serde(default, alias = "pending_manifest")]
    manifest_digest: Option<[u8; 32]>,
    #[serde(default)]
    order: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentSummary {
    pub id: [u8; 16],
    pub session: [u8; 16],
    pub seq: u64,
    pub start_ms: u64,
    pub duration_ms: u64,
    pub wav_len: usize,
    order: Option<u64>,
    sha256: Option<[u8; 32]>,
    manifest_digest: Option<[u8; 32]>,
}

type Index = BTreeMap<[u8; 16], SegmentSummary>;

fn ordered_rows(index: &Index) -> Vec<SegmentSummary> {
    // The watch enumerates sessions in seal order. Legacy metadata lacks that
    // ordinal, so use the first available sequence's timestamp for each session.
    let mut rows: Vec<_> = index.values().cloned().collect();
    let mut sessions = BTreeMap::new();
    for row in &rows {
        let key = (row.seq, row.order, row.start_ms);
        let first = sessions.entry(row.session).or_insert(key);
        *first = (*first).min(key);
    }
    rows.sort_by_key(|row| {
        let (_, order, start) = sessions[&row.session];
        (order, start, row.session, row.seq)
    });
    rows
}

fn encode_hex_16(bytes: &[u8; 16]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn decode_hex_16(hex: &str) -> Option<[u8; 16]> {
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

pub(crate) const MAX_SEGMENT_BYTES: usize = 256 * 1024;

pub fn is_valid_wav(wav: &[u8]) -> bool {
    if !(46..=MAX_SEGMENT_BYTES).contains(&wav.len()) || wav.len() % 2 != 0 {
        return false;
    }
    let fmt_tag = u16::from_le_bytes([wav[20], wav[21]]);
    let channels = u16::from_le_bytes([wav[22], wav[23]]);
    let sample_rate = u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]);
    let byte_rate = u32::from_le_bytes([wav[28], wav[29], wav[30], wav[31]]);
    let block_align = u16::from_le_bytes([wav[32], wav[33]]);
    let bits_per_sample = u16::from_le_bytes([wav[34], wav[35]]);
    let common = &wav[..4] == b"RIFF"
        && &wav[4..8] == &((wav.len() - 8) as u32).to_le_bytes()
        && &wav[8..16] == b"WAVEfmt "
        && wav[16..20] == 16u32.to_le_bytes()
        && channels == 1
        && &wav[36..40] == b"data"
        && &wav[40..44] == &((wav.len() - 44) as u32).to_le_bytes();
    if !common {
        return false;
    }
    if fmt_tag == crate::adpcm2::WAV_FORMAT_ADPCM2 {
        matches!(sample_rate, 8_000 | 16_000)
            && byte_rate == crate::adpcm2::adpcm2_bytes_per_sec(sample_rate)
            && block_align == crate::adpcm2::BLOCK_BYTES as u16
            && bits_per_sample == 2
            && (wav.len() - 44) >= crate::adpcm2::BLOCK_BYTES
            && (wav.len() - 44) % crate::adpcm2::BLOCK_BYTES == 0
    } else {
        fmt_tag == 1
            && matches!(sample_rate, 8_000 | 16_000)
            && byte_rate == sample_rate * 2
            && block_align == 2
            && bits_per_sample == 16
    }
}

/// 2020-01-01T00:00:00Z in Unix epoch milliseconds.
/// Timestamps at or above this threshold are treated as real UTC wall-clock times;
/// smaller values are treated as relative recording offsets.
pub const EPOCH_2020_MS: u64 = 1_577_836_800_000;

/// Howard Hinnant's civil-from-days algorithm (proleptic Gregorian calendar, UTC).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if month <= 2 { 1 } else { 0 };
    (year, month as u32, day as u32)
}

fn epoch_ms_to_utc_parts(ms: u64) -> (i64, u32, u32, u32, u32, u32) {
    let total_secs = ms / 1_000;
    let days = (total_secs / 86_400) as i64;
    let secs_of_day = (total_secs % 86_400) as u32;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    (year, month, day, hour, minute, second)
}

/// Format a segment start timestamp for UI display.
/// - `ms >= 2020-01-01 UTC` -> `YYYY-MM-DD HH:MM:SS` (UTC)
/// - otherwise (relative synthetic timestamp) -> `+MM:SS`
pub fn format_epoch_ms(ms: u64) -> String {
    if ms >= EPOCH_2020_MS {
        let (year, month, day, hour, minute, second) = epoch_ms_to_utc_parts(ms);
        format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
    } else {
        let total_secs = ms / 1_000;
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        format!("+{mins:02}:{secs:02}")
    }
}

/// Format a segment start timestamp for export filenames.
/// - `ms >= 2020-01-01 UTC` -> `YYYYMMDD_HHMMSS` (UTC)
/// - otherwise (relative synthetic timestamp) -> `t{ms}ms`
pub fn format_epoch_ms_filename(ms: u64) -> String {
    if ms >= EPOCH_2020_MS {
        let (year, month, day, hour, minute, second) = epoch_ms_to_utc_parts(ms);
        format!("{year:04}{month:02}{day:02}_{hour:02}{minute:02}{second:02}")
    } else {
        format!("t{ms}ms")
    }
}

fn atomic_write_file(target: &Path, tmp: &Path, data: &[u8]) -> Result<(), String> {
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(tmp)
            .map_err(|e| format!("open {} failed: {e}", tmp.display()))?;
        file.write_all(data)
            .map_err(|e| format!("write {} failed: {e}", tmp.display()))?;
        file.sync_all()
            .map_err(|e| format!("sync {} failed: {e}", tmp.display()))?;
    }
    fs::rename(tmp, target).map_err(|e| {
        let _ = fs::remove_file(tmp);
        format!("rename {} -> {} failed: {e}", tmp.display(), target.display())
    })
}

/// Default persistent segment storage directory inside the plugin's `/data` mount.
pub const DEFAULT_PERSIST_ROOT: &str = "/data/persist";

/// Filesystem-backed persistent store rooted at a directory inside the plugin's
/// WASI persistent `/data` directory (or a temporary directory in unit tests).
pub struct FsPersistStore {
    root: PathBuf,
    cache: Mutex<Option<Index>>,
    #[cfg(test)]
    fail_next_sync: std::sync::atomic::AtomicBool,
}

impl FsPersistStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            cache: Mutex::new(None),
            #[cfg(test)]
            fail_next_sync: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn read_meta(&self, id: &[u8; 16]) -> Result<SegmentMeta, String> {
        let hex = encode_hex_16(id);
        let path = self.root.join(format!("{hex}.meta.json"));
        let file = fs::File::open(path).map_err(|e| e.to_string())?;
        let mut bytes = Vec::new();
        file.take(4097).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        if bytes.len() > 4096 {
            return Err("oversized metadata".into());
        }
        let meta: SegmentMeta = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        if meta.id_hex != hex || meta.seq == 0 || meta.wav_len > MAX_SEGMENT_BYTES {
            return Err(format!("invalid metadata for {hex}"));
        }
        Ok(meta)
    }

    fn read_segment(&self, id: &[u8; 16]) -> Result<(SegmentSummary, Vec<u8>), String> {
        let meta = self.read_meta(id)?;
        let session = decode_hex_16(&meta.session_hex).ok_or("invalid session")?;
        let file = fs::File::open(self.root.join(format!("{}.wav", meta.id_hex))).map_err(|e| e.to_string())?;
        let mut wav = Vec::with_capacity(meta.wav_len);
        file.take(meta.wav_len as u64 + 1).read_to_end(&mut wav).map_err(|e| e.to_string())?;
        if wav.len() != meta.wav_len || !is_valid_wav(&wav)
            || meta.sha256.is_some_and(|hash| hash != crate::storage::sha256(&wav)) {
            return Err(format!("corrupt WAV {}", meta.id_hex));
        }
        Ok((SegmentSummary {
            id: *id, session, seq: meta.seq, start_ms: meta.start_ms, duration_ms: meta.duration_ms,
            wav_len: meta.wav_len, order: meta.order, sha256: meta.sha256, manifest_digest: meta.manifest_digest,
        }, wav))
    }

    fn load_from_disk(&self, strict: bool) -> Result<Index, String> {
        let mut map = Index::new();
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(map),
            Err(e) => return Err(e.to_string()),
        };
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(hex) = name.strip_suffix(".meta.json").or_else(|| name.strip_suffix(".wav")) else { continue };
            let Some(id) = decode_hex_16(hex) else { continue };
            if !map.contains_key(&id) {
                match self.read_segment(&id) {
                    Ok((row, _)) => { map.insert(id, row); }
                    Err(e) if strict => return Err(format!("cannot export {hex}: {e}")),
                    Err(_) => continue,
                }
            }
        }
        Ok(map)
    }

    pub fn summaries(&self) -> Vec<SegmentSummary> {
        self.with_cache(|map| ordered_rows(map)).unwrap_or_default()
    }

    pub(crate) fn export_rows(&self) -> Result<Vec<SegmentSummary>, String> {
        let index = self.load_from_disk(true)?;
        if !self.with_cache(|map| *map == index)? {
            return Err("recording inventory changed; reload before exporting".into());
        }
        Ok(ordered_rows(&index))
    }

    pub(crate) fn export_wav(&self, expected: &SegmentSummary) -> Result<Vec<u8>, String> {
        let (row, wav) = self.read_segment(&expected.id)?;
        if row != *expected { return Err("recording changed during export".into()); }
        Ok(wav)
    }

    fn with_cache<R>(&self, f: impl FnOnce(&mut Index) -> R) -> Result<R, String> {
        let mut guard = self
            .cache
            .lock()
            .map_err(|_| "persist lock poisoned".to_string())?;
        if guard.is_none() {
            *guard = Some(self.load_from_disk(false)?);
        }
        Ok(f(guard.as_mut().expect("cache initialized")))
    }

    fn write_meta(&self, meta: &SegmentMeta) -> Result<(), String> {
        let path = self.root.join(format!("{}.meta.json", meta.id_hex));
        let tmp = self.root.join(format!("{}.meta.json.tmp", meta.id_hex));
        let bytes = serde_json::to_vec(meta).map_err(|e| e.to_string())?;
        atomic_write_file(&path, &tmp, &bytes)?;
        self.sync_directory()
    }

    fn sync_directory(&self) -> Result<(), String> {
        #[cfg(test)]
        if self.fail_next_sync.swap(false, std::sync::atomic::Ordering::Relaxed) {
            return Err("injected directory sync failure".into());
        }
        fs::File::open(&self.root).and_then(|dir| dir.sync_all())
            .map_err(|e| format!("sync persist dir: {e}"))
    }

    fn save(&self, seg: StoredSegment, manifest_digest: Option<[u8; 32]>) -> Result<(), String> {
        if seg.seq == 0 || !is_valid_wav(&seg.wav_bytes) {
            return Err("invalid WAV segment".to_string());
        }
        fs::create_dir_all(&self.root)
            .map_err(|e| format!("create persist dir {} failed: {e}", self.root.display()))?;

        let id_hex = encode_hex_16(&seg.id);
        let wav_path = self.root.join(format!("{id_hex}.wav"));
        let meta_path = self.root.join(format!("{id_hex}.meta.json"));
        let order = self.with_cache(|map| {
            if let Some(old) = map.get(&seg.id) { return old.order; }
            manifest_digest.map(|_| map.values().filter_map(|s| s.order).max().unwrap_or(0).saturating_add(1))
        })?;
        let meta = SegmentMeta {
            id_hex: id_hex.clone(),
            session_hex: encode_hex_16(&seg.session),
            seq: seg.seq,
            start_ms: seg.start_ms,
            duration_ms: seg.duration_ms,
            wav_len: seg.wav_bytes.len(),
            sha256: Some(crate::storage::sha256(&seg.wav_bytes)),
            manifest_digest,
            order,
        };
        if meta_path.try_exists().map_err(|e| e.to_string())? && self.read_meta(&seg.id)? != meta {
            return Err(format!("conflicting metadata for {id_hex}"));
        }
        if wav_path.try_exists().map_err(|e| e.to_string())? {
            let file = fs::File::open(&wav_path).map_err(|e| e.to_string())?;
            let mut existing = Vec::new();
            file.take(meta.wav_len as u64 + 1).read_to_end(&mut existing).map_err(|e| e.to_string())?;
            if existing != seg.wav_bytes { return Err(format!("conflicting WAV for {id_hex}")); }
        } else {
            atomic_write_file(&wav_path, &self.root.join(format!("{id_hex}.wav.tmp")), &seg.wav_bytes)?;
        }
        self.write_meta(&meta)?;
        let (row, wav) = self.read_segment(&seg.id)?;
        if self.read_meta(&seg.id)? != meta || wav != seg.wav_bytes {
            return Err(format!("verify persisted segment {id_hex} failed"));
        }

        self.with_cache(|map| {
            map.insert(seg.id, row);
        })
    }
}

impl PersistStore for FsPersistStore {
    fn put_segment(&self, seg: StoredSegment) -> Result<(), String> { self.save(seg, None) }

    fn put_verified(&self, seg: StoredSegment, manifest: [u8; 32]) -> Result<(), String> {
        self.save(seg, Some(manifest))
    }

    fn verify_existing(&self, id: &[u8; 16], digest: &[u8; 32]) -> Result<(), String> {
        // A crash can leave the renamed files visible before the directory sync.
        // Legacy copies predate manifest digests. The caller still compares the
        // full WAV and recording metadata against the freshly selected manifest.
        if self.read_meta(id)?.manifest_digest.is_some_and(|saved| saved != *digest) {
            return Err("saved manifest changed".into());
        }
        self.sync_directory()?;
        // A failed directory sync leaves both files visible but absent from the
        // in-memory inventory. Publish the recovered row only after retry succeeds.
        if !self.has_segment(id) {
            let (row, _) = self.read_segment(id)?;
            self.with_cache(|map| { map.insert(*id, row); })?;
        }
        Ok(())
    }

    fn count(&self) -> usize { self.with_cache(|map| map.len()).unwrap_or_default() }

    fn get_segment(&self, id: &[u8; 16]) -> Option<StoredSegment> {
        let (row, wav_bytes) = self.read_segment(id).ok()?;
        Some(StoredSegment { id: *id, session: row.session, seq: row.seq, start_ms: row.start_ms,
            duration_ms: row.duration_ms, wav_bytes })
    }

    fn list_segments(&self) -> Vec<StoredSegment> {
        self.summaries().iter().filter_map(|row| self.get_segment(&row.id)).collect()
    }

    fn has_segment(&self, id: &[u8; 16]) -> bool {
        self.with_cache(|map| map.contains_key(id)).unwrap_or(false)
    }

    fn clear(&self) {
        if let Ok(mut guard) = self.cache.lock() {
            if let Some(map) = guard.as_mut() {
                map.clear();
            } else {
                *guard = Some(BTreeMap::new());
            }
            if let Ok(entries) = fs::read_dir(&self.root) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        if name.ends_with(".wav")
                            || name.ends_with(".meta.json")
                            || name.ends_with(".tmp")
                        {
                            let _ = fs::remove_file(path);
                        }
                    }
                }
            }
        }
    }
}

/// Stitch ordered mono PCM16 (or `0x5A32` ADPCM2, auto-decoded) WAV segments into one PCM16 WAV.
pub fn stitch_wav_segments(segments: &[&[u8]]) -> Result<Vec<u8>, String> {
    if segments.is_empty() {
        return Err("no segments to stitch".to_string());
    }
    let first_rate = segments[0][24..28].to_vec();
    let mut decoded_parts = Vec::with_capacity(segments.len());
    let mut total_pcm: u32 = 0;
    for (idx, wav) in segments.iter().enumerate() {
        if !is_valid_wav(wav) {
            return Err(format!("segment {} is not a valid WAV", idx + 1));
        }
        if wav[24..28] != first_rate[..] {
            return Err("cannot stitch segments with different sample rates".to_string());
        }
        let decoded = crate::adpcm2::decode_if_adpcm2(wav)?;
        let pcm_len = u32::try_from(decoded.len() - 44).map_err(|_| "segment too large".to_string())?;
        total_pcm = total_pcm
            .checked_add(pcm_len)
            .ok_or_else(|| "stitched WAV exceeds 4 GiB".to_string())?;
        decoded_parts.push(decoded);
    }

    let riff_size = 36u32
        .checked_add(total_pcm)
        .ok_or_else(|| "stitched WAV exceeds 4 GiB".to_string())?;
    let capacity = (total_pcm as usize).checked_add(44).ok_or("WAV too large")?;
    let mut out = Vec::new();
    out.try_reserve_exact(capacity).map_err(|_| "WAV too large")?;
    out.extend_from_slice(&decoded_parts[0][0..44]);
    out[4..8].copy_from_slice(&riff_size.to_le_bytes());
    out[40..44].copy_from_slice(&total_pcm.to_le_bytes());
    for wav in decoded_parts {
        out.extend_from_slice(&wav[44..]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_wav(pcm: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; 44 + pcm.len()];
        out[0..4].copy_from_slice(b"RIFF");
        out[4..8].copy_from_slice(&((36 + pcm.len()) as u32).to_le_bytes());
        out[8..12].copy_from_slice(b"WAVE");
        out[12..16].copy_from_slice(b"fmt ");
        out[16..20].copy_from_slice(&16u32.to_le_bytes());
        out[20..22].copy_from_slice(&1u16.to_le_bytes());
        out[22..24].copy_from_slice(&1u16.to_le_bytes());
        out[24..28].copy_from_slice(&16_000u32.to_le_bytes());
        out[28..32].copy_from_slice(&32_000u32.to_le_bytes());
        out[32..34].copy_from_slice(&2u16.to_le_bytes());
        out[34..36].copy_from_slice(&16u16.to_le_bytes());
        out[36..40].copy_from_slice(b"data");
        out[40..44].copy_from_slice(&(pcm.len() as u32).to_le_bytes());
        out[44..].copy_from_slice(pcm);
        out
    }

    #[test]
    fn session_store_roundtrips_and_orders_by_seq() {
        let store = SessionPersistStore::new();
        let s2 = StoredSegment {
            id: [2; 16],
            session: [9; 16],
            seq: 2,
            start_ms: 8190,
            duration_ms: 1000,
            wav_bytes: fake_wav(&[3, 4]),
        };
        let s1 = StoredSegment {
            id: [1; 16],
            session: [9; 16],
            seq: 1,
            start_ms: 0,
            duration_ms: 8190,
            wav_bytes: fake_wav(&[1, 2]),
        };
        store.put_segment(s2).unwrap();
        store.put_segment(s1).unwrap();
        assert!(store.has_segment(&[1; 16]));
        let listed = store.list_segments();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].seq, 1);
        assert_eq!(listed[1].seq, 2);

        let stitched = stitch_wav_segments(&[&listed[0].wav_bytes, &listed[1].wav_bytes]).unwrap();
        assert_eq!(&stitched[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(stitched[40..44].try_into().unwrap()), 4);
        assert_eq!(&stitched[44..], &[1, 2, 3, 4]);
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let mut r = [0u8; 4];
            let _ = getrandom::fill(&mut r);
            let path = std::env::temp_dir().join(format!(
                "daily-record-persist-{name}-{}-{:08x}",
                std::process::id(),
                u32::from_le_bytes(r)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn directory_sync_retry_restores_inventory_without_reload() {
        let dir = TempDir::new("sync-retry");
        let store = FsPersistStore::new(&dir.0);
        let seg = StoredSegment {
            id: [1; 16], session: [9; 16], seq: 1, start_ms: 0,
            duration_ms: 1, wav_bytes: fake_wav(&[1; 32]),
        };
        let digest = [7; 32];
        store.fail_next_sync.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(store.put_verified(seg.clone(), digest).is_err());
        assert_eq!(store.get_segment(&seg.id), Some(seg.clone()));
        assert!(store.verify_existing(&seg.id, &[8; 32]).is_err());
        store.fail_next_sync.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(store.verify_existing(&seg.id, &digest).is_err());
        assert_eq!(store.count(), 0);
        store.verify_existing(&seg.id, &digest).unwrap();
        assert_eq!(store.count(), 1);
        let rows = store.export_rows().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(store.export_wav(&rows[0]).unwrap(), seg.wav_bytes);
    }

    #[test]
    fn fs_store_persists_across_reloads_and_orders_by_seq() {
        let dir = TempDir::new("reload");
        let s2 = StoredSegment {
            id: [2; 16],
            session: [9; 16],
            seq: 2,
            start_ms: 8190,
            duration_ms: 1000,
            wav_bytes: fake_wav(&[3, 4]),
        };
        let s1 = StoredSegment {
            id: [1; 16],
            session: [9; 16],
            seq: 1,
            start_ms: 0,
            duration_ms: 8190,
            wav_bytes: fake_wav(&[1, 2]),
        };
        {
            let store = FsPersistStore::new(&dir.0);
            store.put_segment(s2.clone()).unwrap();
            store.put_segment(s1.clone()).unwrap();
        }

        // Simulate plugin reload / AstroBox restart with a fresh FsPersistStore.
        let reloaded = FsPersistStore::new(&dir.0);
        assert!(reloaded.has_segment(&[1; 16]));
        assert!(reloaded.has_segment(&[2; 16]));
        assert_eq!(reloaded.get_segment(&[1; 16]), Some(s1.clone()));
        let listed = reloaded.list_segments();
        assert_eq!(listed, vec![s1, s2]);

        reloaded.clear();
        assert!(reloaded.list_segments().is_empty());
        let after_clear = FsPersistStore::new(&dir.0);
        assert!(after_clear.list_segments().is_empty());
    }

    #[test]
    fn fs_store_rejects_invalid_wav_and_ignores_corrupt_or_tmp_files() {
        let dir = TempDir::new("corrupt");
        let store = FsPersistStore::new(&dir.0);

        let bad = StoredSegment {
            id: [3; 16],
            session: [1; 16],
            seq: 1,
            start_ms: 0,
            duration_ms: 100,
            wav_bytes: b"not-a-wav".to_vec(),
        };
        assert!(store.put_segment(bad).is_err());

        let good = StoredSegment {
            id: [4; 16],
            session: [1; 16],
            seq: 1,
            start_ms: 0,
            duration_ms: 500,
            wav_bytes: fake_wav(&[7, 8, 9, 10]),
        };
        store.put_segment(good.clone()).unwrap();

        // Inject corrupt metadata, truncated wav, and leftover .tmp files.
        fs::write(dir.0.join("05050505050505050505050505050505.meta.json"), b"{bad json").unwrap();
        fs::write(dir.0.join("06060606060606060606060606060606.meta.json.tmp"), b"{}").unwrap();
        fs::write(dir.0.join("unrelated.txt"), b"keep-me").unwrap();

        let reloaded = FsPersistStore::new(&dir.0);
        assert_eq!(reloaded.list_segments(), vec![good]);
        reloaded.clear();
        assert_eq!(fs::read(dir.0.join("unrelated.txt")).unwrap(), b"keep-me");
    }

    #[test]
    fn format_epoch_ms_handles_wall_clock_and_relative_timestamps() {
        // Exact 2020-01-01T00:00:00Z boundary.
        assert_eq!(format_epoch_ms(EPOCH_2020_MS), "2020-01-01 00:00:00");
        assert_eq!(format_epoch_ms_filename(EPOCH_2020_MS), "20200101_000000");

        // Just below 2020 threshold is treated as relative.
        assert_eq!(format_epoch_ms_filename(EPOCH_2020_MS - 1), "t1577836799999ms");
        assert!(format_epoch_ms(EPOCH_2020_MS - 1).starts_with('+'));

        // Leap day 2020-02-29 23:59:59 UTC (18321 days * 86400 + 86399).
        let leap_2020 = (18_321u64 * 86_400 + 86_399) * 1_000;
        assert_eq!(format_epoch_ms(leap_2020), "2020-02-29 23:59:59");
        assert_eq!(format_epoch_ms_filename(leap_2020), "20200229_235959");
        assert_eq!(format_epoch_ms(leap_2020 + 1_000), "2020-03-01 00:00:00");

        // 2024-02-29 12:34:56 UTC (2024 is leap year; days from 1970-01-01 = 19782).
        let leap_2024 = (19_782u64 * 86_400 + 12 * 3_600 + 34 * 60 + 56) * 1_000;
        assert_eq!(format_epoch_ms(leap_2024), "2024-02-29 12:34:56");
        assert_eq!(format_epoch_ms_filename(leap_2024), "20240229_123456");

        // 2026-12-16 20:15:30 UTC (days from 1970-01-01 = 20803).
        // Check: 1970..2026 = 56 yrs + 14 leap days (1972..2024) = 20454 days to 2026-01-01.
        // Jan(31)+Feb(28)+Mar(31)+Apr(30)+May(31)+Jun(30)+Jul(31)+Aug(31)+Sep(30)+Oct(31)+Nov(30)+15 = 349.
        // 20454 + 349 = 20803.
        let dec_2026 = (20_803u64 * 86_400 + 20 * 3_600 + 15 * 60 + 30) * 1_000 + 987;
        assert_eq!(format_epoch_ms(dec_2026), "2026-12-16 20:15:30");
        assert_eq!(format_epoch_ms_filename(dec_2026), "20261216_201530");

        // Century non-leap year 2100-02-28 -> 2100-03-01.
        // 1970..2100 = 130 yrs + 32 leap days (1972..2096) = 47482 days to 2100-01-01.
        // 2100-02-28 = 47482 + 31 + 27 = 47540.
        let non_leap_2100 = 47_540u64 * 86_400 * 1_000;
        assert_eq!(format_epoch_ms(non_leap_2100), "2100-02-28 00:00:00");
        assert_eq!(format_epoch_ms(non_leap_2100 + 86_400_000), "2100-03-01 00:00:00");

        // Relative synthetic timestamps.
        assert_eq!(format_epoch_ms(0), "+00:00");
        assert_eq!(format_epoch_ms_filename(0), "t0ms");
        assert_eq!(format_epoch_ms(8_190), "+00:08");
        assert_eq!(format_epoch_ms_filename(8_190), "t8190ms");
        assert_eq!(format_epoch_ms(65_000), "+01:05");
        assert_eq!(format_epoch_ms(3_661_000), "+61:01");

        // Extreme upper bound must not panic.
        assert!(!format_epoch_ms(u64::MAX).is_empty());
    }

    #[test]
    fn list_segments_sorts_chronologically_across_multiple_sessions() {
        let dir = TempDir::new("chrono-sort");
        let fs_store = FsPersistStore::new(&dir.0);
        let mem_store = SessionPersistStore::new();

        // Session B has a larger session ID than Session A, yet recorded EARLIER in wall-clock time.
        let sess_a = [0x11; 16];
        let sess_b = [0x99; 16];

        let b1 = StoredSegment {
            id: [0xb1; 16],
            session: sess_b,
            seq: 1,
            start_ms: EPOCH_2020_MS + 10_000,
            duration_ms: 8_190,
            wav_bytes: fake_wav(&[1, 2]),
        };
        let b2 = StoredSegment {
            id: [0xb2; 16],
            session: sess_b,
            seq: 2,
            start_ms: EPOCH_2020_MS + 18_190,
            duration_ms: 8_190,
            wav_bytes: fake_wav(&[3, 4]),
        };
        let a1 = StoredSegment {
            id: [0xa1; 16],
            session: sess_a,
            seq: 1,
            start_ms: EPOCH_2020_MS + 60_000,
            duration_ms: 8_190,
            wav_bytes: fake_wav(&[5, 6]),
        };
        // Tie-breaker test: same start_ms as a1, higher seq in sess_a.
        let a2 = StoredSegment {
            id: [0xa2; 16],
            session: sess_a,
            seq: 2,
            start_ms: EPOCH_2020_MS + 60_000,
            duration_ms: 8_190,
            wav_bytes: fake_wav(&[7, 8]),
        };

        for seg in [&a2, &a1, &b2, &b1] {
            fs_store.put_segment(seg.clone()).unwrap();
            mem_store.put_segment(seg.clone()).unwrap();
        }

        let expected = vec![b1.clone(), b2.clone(), a1.clone(), a2.clone()];
        assert_eq!(mem_store.list_segments(), expected);
        assert_eq!(fs_store.list_segments(), expected);

        let reloaded = FsPersistStore::new(&dir.0);
        assert_eq!(reloaded.list_segments(), expected);
    }

    #[test]
    fn valid_wav_supports_both_8khz_and_16khz_and_blocks_mixed_stitch() {
        let wav_16k = fake_wav(&[1, 2, 3, 4]);
        let mut wav_8k = wav_16k.clone();
        wav_8k[24..28].copy_from_slice(&8_000u32.to_le_bytes());
        wav_8k[28..32].copy_from_slice(&16_000u32.to_le_bytes());
        assert!(is_valid_wav(&wav_16k));
        assert!(is_valid_wav(&wav_8k));
        assert!(stitch_wav_segments(&[&wav_8k, &wav_8k]).is_ok());
        assert!(stitch_wav_segments(&[&wav_16k, &wav_8k]).is_err());

        let mut bad_rate = wav_8k.clone();
        bad_rate[28..32].copy_from_slice(&32_000u32.to_le_bytes());
        assert!(!is_valid_wav(&bad_rate));
    }
}
