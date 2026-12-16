//! Persistent storage abstraction for AstroBox plugin state and downloaded segments.
//!
//! Backed by either an in-memory store (`SessionPersistStore`) or a filesystem
//! store (`FsPersistStore`) using the AstroBox v4 WASI persistent `/data`
//! directory (`"storage_dirs": true` -> `/data/persist`).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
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

#[derive(Serialize, Deserialize)]
struct SegmentMeta {
    id_hex: String,
    session_hex: String,
    seq: u64,
    start_ms: u64,
    duration_ms: u64,
    wav_len: usize,
}

fn encode_hex_16(bytes: &[u8; 16]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn decode_hex_16(hex: &str) -> Option<[u8; 16]> {
    if hex.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for i in 0..16 {
        out[i] = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

pub fn is_valid_wav(wav: &[u8]) -> bool {
    wav.len() >= 44 && &wav[0..4] == b"RIFF" && &wav[8..12] == b"WAVE"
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
    cache: Mutex<Option<BTreeMap<[u8; 16], StoredSegment>>>,
}

impl FsPersistStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            cache: Mutex::new(None),
        }
    }

    fn load_from_disk(&self) -> BTreeMap<[u8; 16], StoredSegment> {
        let mut map = BTreeMap::new();
        let Ok(entries) = fs::read_dir(&self.root) else {
            return map;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.ends_with(".meta.json") {
                continue;
            }
            let Ok(meta_bytes) = fs::read(&path) else {
                continue;
            };
            let Ok(meta) = serde_json::from_slice::<SegmentMeta>(&meta_bytes) else {
                continue;
            };
            let Some(id) = decode_hex_16(&meta.id_hex) else {
                continue;
            };
            let Some(session) = decode_hex_16(&meta.session_hex) else {
                continue;
            };
            let wav_path = self.root.join(format!("{}.wav", meta.id_hex));
            let Ok(wav_bytes) = fs::read(&wav_path) else {
                continue;
            };
            if wav_bytes.len() != meta.wav_len || !is_valid_wav(&wav_bytes) {
                continue;
            }
            map.insert(
                id,
                StoredSegment {
                    id,
                    session,
                    seq: meta.seq,
                    start_ms: meta.start_ms,
                    duration_ms: meta.duration_ms,
                    wav_bytes,
                },
            );
        }
        map
    }

    fn with_cache<R>(&self, f: impl FnOnce(&mut BTreeMap<[u8; 16], StoredSegment>) -> R) -> Result<R, String> {
        let mut guard = self
            .cache
            .lock()
            .map_err(|_| "persist lock poisoned".to_string())?;
        if guard.is_none() {
            *guard = Some(self.load_from_disk());
        }
        Ok(f(guard.as_mut().expect("cache initialized")))
    }
}

impl PersistStore for FsPersistStore {
    fn put_segment(&self, seg: StoredSegment) -> Result<(), String> {
        if !is_valid_wav(&seg.wav_bytes) {
            return Err("invalid WAV segment".to_string());
        }
        fs::create_dir_all(&self.root)
            .map_err(|e| format!("create persist dir {} failed: {e}", self.root.display()))?;

        let id_hex = encode_hex_16(&seg.id);
        let meta = SegmentMeta {
            id_hex: id_hex.clone(),
            session_hex: encode_hex_16(&seg.session),
            seq: seg.seq,
            start_ms: seg.start_ms,
            duration_ms: seg.duration_ms,
            wav_len: seg.wav_bytes.len(),
        };
        let meta_bytes =
            serde_json::to_vec(&meta).map_err(|e| format!("serialize meta failed: {e}"))?;

        let wav_path = self.root.join(format!("{id_hex}.wav"));
        let wav_tmp = self.root.join(format!("{id_hex}.wav.tmp"));
        atomic_write_file(&wav_path, &wav_tmp, &seg.wav_bytes)?;

        let meta_path = self.root.join(format!("{id_hex}.meta.json"));
        let meta_tmp = self.root.join(format!("{id_hex}.meta.json.tmp"));
        atomic_write_file(&meta_path, &meta_tmp, &meta_bytes)?;

        // Verify both durable files are present with expected size before acknowledging persistence.
        let wav_disk_len = fs::metadata(&wav_path)
            .map_err(|e| format!("verify {} failed: {e}", wav_path.display()))?
            .len();
        if wav_disk_len != seg.wav_bytes.len() as u64 || !meta_path.is_file() {
            return Err(format!("verify persisted segment {id_hex} failed"));
        }

        self.with_cache(|map| {
            map.insert(seg.id, seg);
        })
    }

    fn get_segment(&self, id: &[u8; 16]) -> Option<StoredSegment> {
        self.with_cache(|map| map.get(id).cloned()).ok().flatten()
    }

    fn list_segments(&self) -> Vec<StoredSegment> {
        self.with_cache(|map| {
            let mut items: Vec<StoredSegment> = map.values().cloned().collect();
            items.sort_by_key(|s| (s.start_ms, s.session, s.seq));
            items
        })
        .unwrap_or_default()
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

/// Stitch ordered 16 kHz mono PCM16 WAV segments into a single valid WAV buffer.
pub fn stitch_wav_segments(segments: &[&[u8]]) -> Result<Vec<u8>, String> {
    if segments.is_empty() {
        return Err("no segments to stitch".to_string());
    }
    let mut total_pcm: u32 = 0;
    for (idx, wav) in segments.iter().enumerate() {
        if wav.len() < 44 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
            return Err(format!("segment {} is not a valid WAV", idx + 1));
        }
        let pcm_len = u32::try_from(wav.len() - 44).map_err(|_| "segment too large".to_string())?;
        total_pcm = total_pcm
            .checked_add(pcm_len)
            .ok_or_else(|| "stitched WAV exceeds 4 GiB".to_string())?;
    }

    let mut out = Vec::with_capacity(44 + total_pcm as usize);
    out.extend_from_slice(&segments[0][0..44]);
    let riff_size = 36u32
        .checked_add(total_pcm)
        .ok_or_else(|| "stitched WAV exceeds 4 GiB".to_string())?;
    out[4..8].copy_from_slice(&riff_size.to_le_bytes());
    out[40..44].copy_from_slice(&total_pcm.to_le_bytes());
    for wav in segments {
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
}
