//! Persistent storage abstraction for AstroBox plugin state and downloaded segments.
//!
//! Reserved for upstream AstroBox-NG persistent storage APIs; currently backed
//! by an in-memory / session-scoped store (`SessionPersistStore`).

use std::collections::BTreeMap;
use std::sync::Mutex;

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
        items.sort_by_key(|s| (s.session, s.seq));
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
}
