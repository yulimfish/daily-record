//! Internal double-slot recovery journal. This is not the transfer CBOR manifest.
use alloc::vec::Vec;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment { pub number: u32, pub first: u64, pub frames: u64, pub sample_rate: u32, pub channels: u16, pub bytes: u64, pub sha256: [u8;32] }
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gap { pub first: u64, pub frames: Option<u64> }
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest { pub generation: u64, pub id: [u8;16], pub start_ms: u64, pub reason: u8, pub frames: u64, pub gaps: Vec<Gap>, pub segments: Vec<Segment> }
#[derive(Debug, PartialEq, Eq)]
pub enum JournalError { Storage, Corrupt, Invalid, Overflow }

/// All operations must be scoped to a single already-identified session.
pub trait JournalIo {
    type Error;
    fn read_slot(&mut self, slot: usize) -> Result<Option<Vec<u8>>, Self::Error>;
    /// Write and sync this slot without modifying the other slot. Success must
    /// include the backend's metadata/directory durability barrier.
    fn write_slot(&mut self, slot: usize, bytes: &[u8]) -> Result<(), Self::Error>;
    /// Verify actual sealed segment bytes and return their length and SHA-256.
    fn segment(&mut self, number: u32) -> Result<Option<(u64,[u8;32])>, Self::Error>;
}

fn valid(m: &Manifest) -> bool {
    if m.reason > 4 || m.segments.len() > 4096 || m.gaps.len() > 4096 { return false; }
    let mut pos = 0u64; let mut total = 0u64; let mut gap = 0usize;
    for (i, s) in m.segments.iter().enumerate() {
        while gap < m.gaps.len() && m.gaps[gap].first == pos {
            match m.gaps[gap].frames { Some(n) if n > 0 => match pos.checked_add(n) { Some(v) => pos = v, None => return false }, _ => return false }
            gap += 1;
        }
        if s.number as usize != i+1 || s.first != pos || crate::recovery::pcm16_header(s.sample_rate, s.channels, s.frames).is_err() { return false; }
        let Some(bytes) = s.frames.checked_mul(s.channels as u64).and_then(|v| v.checked_mul(2)).and_then(|v| v.checked_add(44)) else { return false; };
        if s.bytes != bytes || s.bytes > u32::MAX as u64 { return false; }
        let Some(next) = pos.checked_add(s.frames) else { return false; }; pos = next;
        let Some(next) = total.checked_add(s.frames) else { return false; }; total = next;
    }
    while gap < m.gaps.len() {
        let g = &m.gaps[gap];
        if g.first != pos { return false; }
        match g.frames { Some(n) if n > 0 => match pos.checked_add(n) { Some(v) => pos = v, None => return false }, None if gap + 1 == m.gaps.len() => {}, _ => return false }
        gap += 1;
    }
    total == m.frames
}

fn encode(m: &Manifest) -> Vec<u8> {
    let mut v = Vec::new(); v.extend_from_slice(b"DRJ1");
    v.extend_from_slice(&m.generation.to_le_bytes()); v.extend_from_slice(&m.id); v.extend_from_slice(&m.start_ms.to_le_bytes()); v.push(m.reason); v.extend_from_slice(&m.frames.to_le_bytes());
    v.extend_from_slice(&(m.gaps.len() as u32).to_le_bytes()); v.extend_from_slice(&(m.segments.len() as u32).to_le_bytes());
    for g in &m.gaps { v.extend_from_slice(&g.first.to_le_bytes()); match g.frames { Some(n) => { v.push(1); v.extend_from_slice(&n.to_le_bytes()); }, None => { v.push(0); v.extend_from_slice(&0u64.to_le_bytes()); } } }
    for s in &m.segments { v.extend_from_slice(&s.number.to_le_bytes()); v.extend_from_slice(&s.first.to_le_bytes()); v.extend_from_slice(&s.frames.to_le_bytes()); v.extend_from_slice(&s.sample_rate.to_le_bytes()); v.extend_from_slice(&s.channels.to_le_bytes()); v.extend_from_slice(&s.bytes.to_le_bytes()); v.extend_from_slice(&s.sha256); }
    let digest = Sha256::digest(&v); v.extend_from_slice(&digest); v
}

struct Reader<'a> { bytes: &'a [u8], offset: usize }
impl<'a> Reader<'a> {
    fn take<const N: usize>(&mut self) -> Option<[u8;N]> { let end = self.offset.checked_add(N)?; let data = self.bytes.get(self.offset..end)?.try_into().ok()?; self.offset = end; Some(data) }
    fn u8(&mut self) -> Option<u8> { Some(self.take::<1>()?[0]) }
    fn u16(&mut self) -> Option<u16> { Some(u16::from_le_bytes(self.take()?)) }
    fn u32(&mut self) -> Option<u32> { Some(u32::from_le_bytes(self.take()?)) }
    fn u64(&mut self) -> Option<u64> { Some(u64::from_le_bytes(self.take()?)) }
}
fn decode(bytes: &[u8]) -> Option<Manifest> {
    if bytes.len() < 85 || bytes.len() > 1_000_000 { return None; }
    let (body, digest) = bytes.split_at(bytes.len()-32);
    if Sha256::digest(body).as_slice() != digest { return None; }
    let mut r = Reader { bytes: body, offset: 0 };
    if &r.take::<4>()? != b"DRJ1" { return None; }
    let generation = r.u64()?; if generation == 0 { return None; }
    let id = r.take()?; let start_ms = r.u64()?; let reason = r.u8()?; let frames = r.u64()?;
    let ng = r.u32()? as usize; let ns = r.u32()? as usize;
    if ng > 4096 || ns > 4096 || body.len() != r.offset + ng * 17 + ns * 66 { return None; }
    let mut gaps = Vec::with_capacity(ng);
    for _ in 0..ng { let first = r.u64()?; let tag = r.u8()?; let n = r.u64()?; let frames = match tag { 0 if n == 0 => None, 1 => Some(n), _ => return None }; gaps.push(Gap { first, frames }); }
    let mut segments = Vec::with_capacity(ns);
    for _ in 0..ns { segments.push(Segment { number: r.u32()?, first: r.u64()?, frames: r.u64()?, sample_rate: r.u32()?, channels: r.u16()?, bytes: r.u64()?, sha256: r.take()? }); }
    let m = Manifest { generation, id, start_ms, reason, frames, gaps, segments };
    if r.offset != body.len() || !valid(&m) { return None; } Some(m)
}

fn verify<I: JournalIo>(io: &mut I, m: &Manifest) -> Result<bool, JournalError> {
    for s in &m.segments { if io.segment(s.number).map_err(|_| JournalError::Storage)? != Some((s.bytes, s.sha256)) { return Ok(false); } }
    Ok(true)
}

pub fn load_latest<I: JournalIo>(io: &mut I) -> Result<Option<Manifest>, JournalError> {
    let slots = [io.read_slot(0).map_err(|_| JournalError::Storage)?, io.read_slot(1).map_err(|_| JournalError::Storage)?];
    let any = slots.iter().any(Option::is_some);
    let mut best: Option<Manifest> = None;
    for bytes in slots.iter().flatten() {
        if let Some(m) = decode(bytes) {
            if verify(io, &m)? && best.as_ref().map_or(true, |old| m.generation > old.generation) { best = Some(m); }
        }
    }
    if any && best.is_none() { Err(JournalError::Corrupt) } else { Ok(best) }
}

pub fn commit<I: JournalIo>(io: &mut I, value: &Manifest) -> Result<Manifest, JournalError> {
    if !valid(value) { return Err(JournalError::Invalid); }
    let prior = load_latest(io)?;
    if let Some(old) = &prior {
        if old.id != value.id || old.start_ms != value.start_ms || !value.segments.starts_with(&old.segments) || !value.gaps.starts_with(&old.gaps) { return Err(JournalError::Invalid); }
    }
    if !verify(io, value)? { return Err(JournalError::Corrupt); }
    let mut next = value.clone();
    next.generation = prior.map_or(Some(1), |m| m.generation.checked_add(1)).ok_or(JournalError::Overflow)?;
    let slot = ((next.generation - 1) % 2) as usize;
    let bytes = encode(&next);
    io.write_slot(slot, &bytes).map_err(|_| JournalError::Storage)?;
    if io.read_slot(slot).map_err(|_| JournalError::Storage)?.as_deref() != Some(bytes.as_slice()) { return Err(JournalError::Storage); }
    Ok(next)
}

/// Reconcile an identified complete orphan. The caller must exclusively own the
/// session and validate the WAV header and frame origin before supplying it.
/// A matching previously adopted segment is a no-op; conflicting files fail.
pub fn adopt_orphan<I: JournalIo>(io: &mut I, orphan: &Segment) -> Result<Manifest, JournalError> {
    let mut manifest = load_latest(io)?.ok_or(JournalError::Corrupt)?;
    if let Some(existing) = manifest.segments.iter().find(|s| s.number == orphan.number) {
        return if existing == orphan { Ok(manifest) } else { Err(JournalError::Invalid) };
    }
    // commit() validates the orphan's origin against all known gaps and rejects an open gap.
    if orphan.number as usize != manifest.segments.len() + 1 { return Err(JournalError::Invalid); }
    manifest.frames = manifest.frames.checked_add(orphan.frames).ok_or(JournalError::Overflow)?;
    manifest.segments.push(orphan.clone());
    if manifest.reason == 0 { manifest.reason = 1; }
    commit(io, &manifest)
}
