//! Bounded-memory, append-only index of sealed segments for long sessions.
//! Index records are internal metadata, not the transfer protocol manifest.
use alloc::vec::Vec;
use sha2::{Digest, Sha256};

pub const REASON_NORMAL: u8 = 0;
pub const REASON_INTERRUPTED: u8 = 1;
pub const REASON_NO_SPACE: u8 = 2;
pub const REASON_CAPTURE_ERROR: u8 = 3;
pub const REASON_WRITE_ERROR: u8 = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentRecord {
    pub first_frame: u64,
    pub frames: u64,
    pub sample_rate: u32,
    pub channels: u16,
    pub bytes: u64,
    pub sha256: [u8; 32],
    pub reason: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GapRecord {
    pub first_frame: u64,
    pub frames: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndexEntry {
    Segment(SegmentRecord),
    Gap(GapRecord),
    End { reason: u8 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    id: [u8; 16],
    next: u64,
    segments: u64,
    frame_pos: u64,
    audio_frames: u64,
    open_gap: bool,
    end_reason: Option<u8>,
    prior: [u8; 32],
}

impl Cursor {
    pub fn id(&self) -> [u8; 16] { self.id }
    pub fn next_sequence(&self) -> u64 { self.next }
    pub fn segment_count(&self) -> u64 { self.segments }
    pub fn frame_position(&self) -> u64 { self.frame_pos }
    pub fn audio_frames(&self) -> u64 { self.audio_frames }
    pub fn has_open_gap(&self) -> bool { self.open_gap }
    pub fn end_reason(&self) -> Option<u8> { self.end_reason }
}

#[derive(Debug, PartialEq, Eq)]
pub enum IndexError { Storage, Corrupt, Invalid, Overflow }

/// Backend is scoped to one session and an exclusive writer. Each immutable
/// record must be written to a unique temporary file, synced, then atomically
/// published without replacement; successful publication must be durable.
pub trait IndexIo {
    type Error;
    fn read(&mut self, sequence: u64) -> Result<Option<Vec<u8>>, Self::Error>;
    /// Exhaustively inspect index entries after this sequence to detect holes.
    fn has_after(&mut self, sequence: u64) -> Result<bool, Self::Error>;
    fn publish_new(&mut self, sequence: u64, bytes: &[u8]) -> Result<(), Self::Error>;
    /// Recompute length and SHA-256 of the full sealed WAV for the 1-based
    /// segment ordinal, not cached metadata.
    fn segment(&mut self, sequence: u64) -> Result<Option<(u64, [u8; 32])>, Self::Error>;
}

const MAGIC: &[u8; 4] = b"DRI2";
const KIND_SEGMENT: u8 = 1;
const KIND_GAP: u8 = 2;
const KIND_END: u8 = 3;
const SEGMENT_SIZE: usize = 156;
const GAP_SIZE: usize = 110;
const END_SIZE: usize = 94;

fn valid_segment(s: &SegmentRecord, cursor: &Cursor) -> bool {
    if cursor.open_gap || s.first_frame != cursor.frame_pos || s.reason > REASON_WRITE_ERROR
        || crate::recovery::pcm16_header(s.sample_rate, s.channels, s.frames).is_err() {
        return false;
    }
    let pcm16_bytes = s
        .frames
        .checked_mul(s.channels as u64)
        .and_then(|v| v.checked_mul(2))
        .and_then(|v| v.checked_add(44));
    // 2-bit block-adaptive ADPCM (`0x5A32`, 8 kHz or 16 kHz mono): 256 samples -> 68 bytes.
    let adpcm2_bytes = (matches!(s.sample_rate, 8_000 | 16_000) && s.channels == 1 && s.frames % 256 == 0)
        .then(|| {
            (s.frames / 256)
                .checked_mul(68)
                .and_then(|v| v.checked_add(44))
        })
        .flatten();
    (pcm16_bytes == Some(s.bytes) || adpcm2_bytes == Some(s.bytes)) && s.bytes <= u32::MAX as u64
}

fn valid_entry(entry: &IndexEntry, cursor: &Cursor) -> bool {
    if cursor.end_reason.is_some() {
        return false;
    }
    match entry {
        IndexEntry::Segment(s) => valid_segment(s, cursor),
        IndexEntry::Gap(g) => !cursor.open_gap && g.first_frame == cursor.frame_pos && g.frames != Some(0),
        IndexEntry::End { reason } => *reason <= REASON_WRITE_ERROR,
    }
}

fn encode(id: [u8; 16], sequence: u64, prior: [u8; 32], entry: &IndexEntry) -> Vec<u8> {
    let cap = match entry {
        IndexEntry::Segment(_) => SEGMENT_SIZE,
        IndexEntry::Gap(_) => GAP_SIZE,
        IndexEntry::End { .. } => END_SIZE,
    };
    let mut b = Vec::with_capacity(cap);
    b.extend_from_slice(MAGIC);
    b.extend_from_slice(&id);
    b.extend_from_slice(&sequence.to_le_bytes());
    match entry {
        IndexEntry::Segment(s) => {
            b.push(KIND_SEGMENT);
            b.extend_from_slice(&s.first_frame.to_le_bytes());
            b.extend_from_slice(&s.frames.to_le_bytes());
            b.extend_from_slice(&s.sample_rate.to_le_bytes());
            b.extend_from_slice(&s.channels.to_le_bytes());
            b.extend_from_slice(&s.bytes.to_le_bytes());
            b.extend_from_slice(&s.sha256);
            b.push(s.reason);
        }
        IndexEntry::Gap(g) => {
            b.push(KIND_GAP);
            b.extend_from_slice(&g.first_frame.to_le_bytes());
            match g.frames {
                Some(n) => {
                    b.push(1);
                    b.extend_from_slice(&n.to_le_bytes());
                }
                None => {
                    b.push(0);
                    b.extend_from_slice(&0u64.to_le_bytes());
                }
            }
        }
        IndexEntry::End { reason } => {
            b.push(KIND_END);
            b.push(*reason);
        }
    }
    b.extend_from_slice(&prior);
    let digest = Sha256::digest(&b);
    b.extend_from_slice(&digest);
    b
}

fn u16_le(bytes: &[u8]) -> u16 { u16::from_le_bytes(bytes.try_into().unwrap()) }
fn u32_le(bytes: &[u8]) -> u32 { u32::from_le_bytes(bytes.try_into().unwrap()) }
fn u64_le(bytes: &[u8]) -> u64 { u64::from_le_bytes(bytes.try_into().unwrap()) }

fn decode(bytes: &[u8], cursor: &Cursor) -> Result<(IndexEntry, [u8; 32]), IndexError> {
    if bytes.len() < END_SIZE || &bytes[..4] != MAGIC || bytes[4..20] != cursor.id || u64_le(&bytes[20..28]) != cursor.next {
        return Err(IndexError::Corrupt);
    }
    let expected_len = match bytes[28] {
        KIND_SEGMENT => SEGMENT_SIZE,
        KIND_GAP => GAP_SIZE,
        KIND_END => END_SIZE,
        _ => return Err(IndexError::Corrupt),
    };
    if bytes.len() != expected_len {
        return Err(IndexError::Corrupt);
    }
    let (body, digest_bytes) = bytes.split_at(expected_len - 32);
    if body[expected_len - 64..] != cursor.prior {
        return Err(IndexError::Corrupt);
    }
    let digest: [u8; 32] = Sha256::digest(body).into();
    if digest_bytes != digest {
        return Err(IndexError::Corrupt);
    }
    let entry = match bytes[28] {
        KIND_SEGMENT => IndexEntry::Segment(SegmentRecord {
            first_frame: u64_le(&bytes[29..37]),
            frames: u64_le(&bytes[37..45]),
            sample_rate: u32_le(&bytes[45..49]),
            channels: u16_le(&bytes[49..51]),
            bytes: u64_le(&bytes[51..59]),
            sha256: bytes[59..91].try_into().unwrap(),
            reason: bytes[91],
        }),
        KIND_GAP => {
            let first_frame = u64_le(&bytes[29..37]);
            let raw_frames = u64_le(&bytes[38..46]);
            let frames = match bytes[37] {
                0 if raw_frames == 0 => None,
                1 => Some(raw_frames),
                _ => return Err(IndexError::Corrupt),
            };
            IndexEntry::Gap(GapRecord { first_frame, frames })
        }
        KIND_END => IndexEntry::End { reason: bytes[29] },
        _ => return Err(IndexError::Corrupt),
    };
    if !valid_entry(&entry, cursor) {
        return Err(IndexError::Corrupt);
    }
    Ok((entry, digest))
}

struct NextCursor {
    next: u64,
    segments: u64,
    frame_pos: u64,
    audio_frames: u64,
    open_gap: bool,
    end_reason: Option<u8>,
}

fn compute_advance(cursor: &Cursor, entry: &IndexEntry) -> Result<NextCursor, IndexError> {
    let next = cursor.next.checked_add(1).ok_or(IndexError::Overflow)?;
    match entry {
        IndexEntry::Segment(s) => Ok(NextCursor {
            next,
            segments: cursor.segments.checked_add(1).ok_or(IndexError::Overflow)?,
            frame_pos: cursor.frame_pos.checked_add(s.frames).ok_or(IndexError::Overflow)?,
            audio_frames: cursor.audio_frames.checked_add(s.frames).ok_or(IndexError::Overflow)?,
            open_gap: cursor.open_gap,
            end_reason: cursor.end_reason,
        }),
        IndexEntry::Gap(g) => {
            let (frame_pos, open_gap) = match g.frames {
                Some(n) => (cursor.frame_pos.checked_add(n).ok_or(IndexError::Overflow)?, false),
                None => (cursor.frame_pos, true),
            };
            Ok(NextCursor {
                next,
                segments: cursor.segments,
                frame_pos,
                audio_frames: cursor.audio_frames,
                open_gap,
                end_reason: cursor.end_reason,
            })
        }
        IndexEntry::End { reason } => Ok(NextCursor {
            next,
            segments: cursor.segments,
            frame_pos: cursor.frame_pos,
            audio_frames: cursor.audio_frames,
            open_gap: cursor.open_gap,
            end_reason: Some(*reason),
        }),
    }
}

fn apply_advance(cursor: &mut Cursor, state: NextCursor, hash: [u8; 32]) {
    cursor.next = state.next;
    cursor.segments = state.segments;
    cursor.frame_pos = state.frame_pos;
    cursor.audio_frames = state.audio_frames;
    cursor.open_gap = state.open_gap;
    cursor.end_reason = state.end_reason;
    cursor.prior = hash;
}

/// Enumerate committed index records oldest first without accumulating metadata.
/// An invalid record is an error, not an end marker; visits are provisional
/// until the scan returns successfully and previously visited data is untouched.
pub fn scan<I: IndexIo, F: FnMut(u64, &IndexEntry)>(io: &mut I, id: [u8; 16], mut visit: F) -> Result<Cursor, IndexError> {
    let mut cursor = Cursor {
        id,
        next: 1,
        segments: 0,
        frame_pos: 0,
        audio_frames: 0,
        open_gap: false,
        end_reason: None,
        prior: [0; 32],
    };
    while let Some(bytes) = io.read(cursor.next).map_err(|_| IndexError::Storage)? {
        let (entry, hash) = decode(&bytes, &cursor)?;
        let next_state = compute_advance(&cursor, &entry)?;
        if let IndexEntry::Segment(ref record) = entry {
            if io.segment(next_state.segments).map_err(|_| IndexError::Storage)? != Some((record.bytes, record.sha256)) {
                return Err(IndexError::Corrupt);
            }
        }
        visit(cursor.next, &entry);
        apply_advance(&mut cursor, next_state, hash);
    }
    if io.has_after(cursor.next).map_err(|_| IndexError::Storage)? {
        return Err(IndexError::Corrupt);
    }
    Ok(cursor)
}

/// Call only while holding the session's single-writer lock. After any failure,
/// rescan before retrying: publication might have occurred despite an error.
pub fn append<I: IndexIo>(io: &mut I, cursor: &mut Cursor, entry: &IndexEntry) -> Result<(), IndexError> {
    if !valid_entry(entry, cursor) {
        return Err(IndexError::Invalid);
    }
    let next_state = compute_advance(cursor, entry)?;
    if let IndexEntry::Segment(ref record) = entry {
        if io.segment(next_state.segments).map_err(|_| IndexError::Storage)? != Some((record.bytes, record.sha256)) {
            return Err(IndexError::Corrupt);
        }
    }
    let bytes = encode(cursor.id, cursor.next, cursor.prior, entry);
    io.publish_new(cursor.next, &bytes).map_err(|_| IndexError::Storage)?;
    if io.read(cursor.next).map_err(|_| IndexError::Storage)?.as_deref() != Some(bytes.as_slice()) {
        return Err(IndexError::Storage);
    }
    let digest = bytes[bytes.len() - 32..].try_into().unwrap();
    apply_advance(cursor, next_state, digest);
    Ok(())
}

pub fn append_segment<I: IndexIo>(io: &mut I, cursor: &mut Cursor, record: &SegmentRecord) -> Result<(), IndexError> {
    append(io, cursor, &IndexEntry::Segment(record.clone()))
}

pub fn append_gap<I: IndexIo>(io: &mut I, cursor: &mut Cursor, gap: &GapRecord) -> Result<(), IndexError> {
    append(io, cursor, &IndexEntry::Gap(gap.clone()))
}

pub fn append_end<I: IndexIo>(io: &mut I, cursor: &mut Cursor, reason: u8) -> Result<(), IndexError> {
    append(io, cursor, &IndexEntry::End { reason })
}
