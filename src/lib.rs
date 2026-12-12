#![no_std]
extern crate alloc;
use alloc::vec::Vec;

pub mod session;
pub mod server;
pub mod recording;
pub mod recovery;
pub mod journal;
pub mod segment_index;

#[derive(Debug, PartialEq, Eq)]
pub struct Frame<'a> {
    pub opcode: u8,
    pub transfer: u64,
    pub request: u32,
    pub segment: u32,
    pub offset: u32,
    pub flags: u16,
    pub payload: &'a [u8],
}

#[derive(Debug, PartialEq, Eq)]
pub enum WireError { Length, Magic, Version, Flags, Checksum }

fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = u32::MAX;
    for part in parts {
        for &byte in *part {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb88320 & (0u32.wrapping_sub(crc & 1)));
            }
        }
    }
    !crc
}

pub fn encode(frame: &Frame<'_>) -> Result<Vec<u8>, WireError> {
    if frame.payload.len() > 448 { return Err(WireError::Length); }
    if frame.flags & !1 != 0 || (frame.flags != 0 && frame.opcode != 130 && frame.opcode != 131) { return Err(WireError::Flags); }
    let mut bytes = alloc::vec![0; 32];
    bytes[0..2].copy_from_slice(b"DR");
    bytes[2] = 1;
    bytes[3] = frame.opcode;
    bytes[4..12].copy_from_slice(&frame.transfer.to_le_bytes());
    bytes[12..16].copy_from_slice(&frame.request.to_le_bytes());
    bytes[16..20].copy_from_slice(&frame.segment.to_le_bytes());
    bytes[20..24].copy_from_slice(&frame.offset.to_le_bytes());
    bytes[24..26].copy_from_slice(&(frame.payload.len() as u16).to_le_bytes());
    bytes[26..28].copy_from_slice(&frame.flags.to_le_bytes());
    let crc = crc32(&[&bytes[..28], frame.payload]);
    bytes[28..32].copy_from_slice(&crc.to_le_bytes());
    bytes.extend_from_slice(frame.payload);
    Ok(bytes)
}

pub fn decode(bytes: &[u8]) -> Result<Frame<'_>, WireError> {
    if bytes.len() < 32 || bytes.len() > 480 { return Err(WireError::Length); }
    let len = u16::from_le_bytes([bytes[24], bytes[25]]) as usize;
    if bytes.len() != 32 + len { return Err(WireError::Length); }
    if &bytes[..2] != b"DR" { return Err(WireError::Magic); }
    if bytes[2] != 1 { return Err(WireError::Version); }
    let crc = u32::from_le_bytes(bytes[28..32].try_into().unwrap());
    if crc != crc32(&[&bytes[..28], &bytes[32..]]) { return Err(WireError::Checksum); }
    let flags = u16::from_le_bytes(bytes[26..28].try_into().unwrap());
    if flags & !1 != 0 || (flags != 0 && bytes[3] != 130 && bytes[3] != 131) { return Err(WireError::Flags); }
    Ok(Frame { opcode: bytes[3], transfer: u64::from_le_bytes(bytes[4..12].try_into().unwrap()), request: u32::from_le_bytes(bytes[12..16].try_into().unwrap()), segment: u32::from_le_bytes(bytes[16..20].try_into().unwrap()), offset: u32::from_le_bytes(bytes[20..24].try_into().unwrap()), flags, payload: &bytes[32..] })
}
