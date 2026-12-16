//! Rebuild a known PCM temporary file into a separate WAV. Call only after the
//! owner has established the source format and absence of an active writer.
use sha2::{Digest, Sha256};

pub trait RecoveryIo {
    type Error;
    /// Return only a verified, durably written prefix whose format is known.
    /// A physical file length alone is insufficient after a crash.
    fn source_len(&mut self) -> Result<u64, Self::Error>;
    fn read_source(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, Self::Error>;
    /// Read and hash the full published file, if one exists at the intended
    /// destination. The digest must not be taken from unverified metadata.
    fn published_digest(&mut self) -> Result<Option<(u64, [u8; 32])>, Self::Error>;
    /// Exclusive creation; must not truncate an existing scratch file.
    fn create_scratch(&mut self) -> Result<(), Self::Error>;
    fn write_scratch(&mut self, bytes: &[u8]) -> Result<usize, Self::Error>;
    fn sync_scratch(&mut self) -> Result<(), Self::Error>;
    /// Return zero at EOF so verification can rule out trailing bytes.
    fn read_scratch(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, Self::Error>;
    /// Publish without replacing an existing file and persist the directory
    /// entry as required by the backend. Do not remove the source.
    fn publish_scratch(&mut self) -> Result<(), Self::Error>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum RecoveryError { InvalidFormat, TooLarge, Storage, WriteZero, ReadZero, Verification }
#[derive(Debug, PartialEq, Eq)]
pub struct Recovered { pub frames: u64, pub discarded_tail_bytes: u64, pub sha256: [u8; 32] }

fn write_all<T: RecoveryIo>(io: &mut T, mut bytes: &[u8]) -> Result<(), RecoveryError> {
    while !bytes.is_empty() {
        let n = io.write_scratch(bytes).map_err(|_| RecoveryError::Storage)?;
        if n == 0 { return Err(RecoveryError::WriteZero); }
        if n > bytes.len() { return Err(RecoveryError::Storage); }
        bytes = &bytes[n..];
    }
    Ok(())
}

fn pcm16_format(rate: u32, channels: u16) -> Result<(u16, u32), RecoveryError> {
    if rate == 0 || channels == 0 { return Err(RecoveryError::InvalidFormat); }
    let block = channels.checked_mul(2).ok_or(RecoveryError::InvalidFormat)?;
    let byte_rate = rate.checked_mul(block as u32).ok_or(RecoveryError::InvalidFormat)?;
    Ok((block, byte_rate))
}

/// Canonical WAV header for a nonempty segment of interleaved PCM16 frames.
pub fn pcm16_header(rate: u32, channels: u16, frames: u64) -> Result<[u8; 44], RecoveryError> {
    let (block, byte_rate) = pcm16_format(rate, channels)?;
    if frames == 0 { return Err(RecoveryError::InvalidFormat); }
    let size = frames.checked_mul(u64::from(block)).ok_or(RecoveryError::TooLarge)?;
    if size > (u32::MAX - 44) as u64 { return Err(RecoveryError::TooLarge); }
    let size32 = size as u32;
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF"); h[4..8].copy_from_slice(&(size32 + 36).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt "); h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); h[22..24].copy_from_slice(&channels.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes()); h[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    h[32..34].copy_from_slice(&block.to_le_bytes()); h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data"); h[40..44].copy_from_slice(&size32.to_le_bytes());
    Ok(h)
}

/// Convert little-endian signed 16-bit PCM. The caller must confirm format and
/// acquire exclusive recovery ownership before invoking this function.
pub fn recover_pcm<T: RecoveryIo>(io: &mut T, rate: u32, channels: u16) -> Result<Recovered, RecoveryError> {
    let (block, _) = pcm16_format(rate, channels)?;
    let source = io.source_len().map_err(|_| RecoveryError::Storage)?;
    let size = source - source % u64::from(block);
    let h = pcm16_header(rate, channels, size / u64::from(block))?;
    let mut buffer = [0u8; 4096];
    let mut hash = Sha256::new(); hash.update(h);
    let mut offset = 0u64;
    while offset < size {
        let limit = (size - offset).min(buffer.len() as u64) as usize;
        let n = io.read_source(offset, &mut buffer[..limit]).map_err(|_| RecoveryError::Storage)?;
        if n == 0 { return Err(RecoveryError::ReadZero); }
        if n > limit { return Err(RecoveryError::Storage); }
        hash.update(&buffer[..n]); offset += n as u64;
    }
    let expected: [u8; 32] = hash.finalize().into();
    let result = Recovered { frames: size / u64::from(block), discarded_tail_bytes: source - size, sha256: expected };
    match io.published_digest().map_err(|_| RecoveryError::Storage)? {
        Some((len, digest)) if len == size + 44 && digest == expected => return Ok(result),
        Some(_) => return Err(RecoveryError::Verification),
        None => {}
    }
    io.create_scratch().map_err(|_| RecoveryError::Storage)?;
    write_all(io, &h)?;
    let mut offset = 0u64;
    while offset < size {
        let limit = (size - offset).min(buffer.len() as u64) as usize;
        let n = io.read_source(offset, &mut buffer[..limit]).map_err(|_| RecoveryError::Storage)?;
        if n == 0 { return Err(RecoveryError::ReadZero); }
        if n > limit { return Err(RecoveryError::Storage); }
        write_all(io, &buffer[..n])?; offset += n as u64;
    }
    io.sync_scratch().map_err(|_| RecoveryError::Storage)?;
    let mut verify = Sha256::new();
    let mut offset = 0u64;
    let total = size + 44;
    while offset < total {
        let limit = (total - offset).min(buffer.len() as u64) as usize;
        let n = io.read_scratch(offset, &mut buffer[..limit]).map_err(|_| RecoveryError::Storage)?;
        if n == 0 { return Err(RecoveryError::ReadZero); }
        if n > limit { return Err(RecoveryError::Storage); }
        verify.update(&buffer[..n]); offset += n as u64;
    }
    if <[u8; 32]>::from(verify.finalize()) != expected
        || io.read_scratch(total, &mut buffer[..1]).map_err(|_| RecoveryError::Storage)? != 0
    { return Err(RecoveryError::Verification); }
    io.publish_scratch().map_err(|_| RecoveryError::Storage)?;
    Ok(result)
}
