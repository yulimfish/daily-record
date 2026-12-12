//! Allocation-free public capability probe. No authenticated transport exists yet.

fn crc(bytes: &[u8]) -> u32 {
    let mut value = !0u32;
    for (i, byte) in bytes.iter().enumerate() {
        if (28..32).contains(&i) { continue; }
        value ^= u32::from(*byte);
        for _ in 0..8 { value = (value >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(value & 1)); }
    }
    !value
}

#[cfg(test)]
pub fn encode(op: u8, transfer: u64, request: u32, segment: u32, offset: u32, payload: &[u8], out: &mut [u8]) -> Option<usize> {
    encode_flags(op, transfer, request, segment, offset, 0, payload, out)
}

pub fn encode_flags(op: u8, transfer: u64, request: u32, segment: u32, offset: u32, flags: u16, payload: &[u8], out: &mut [u8]) -> Option<usize> {
    let len = 32usize.checked_add(payload.len())?;
    if payload.len() > 448 || out.len() < len || flags > 1 || (flags != 0 && op != 130 && op != 131) { return None; }
    out[..len].fill(0);
    out[..2].copy_from_slice(b"DR");
    out[2] = 1; out[3] = op;
    out[4..12].copy_from_slice(&transfer.to_le_bytes());
    out[12..16].copy_from_slice(&request.to_le_bytes());
    out[16..20].copy_from_slice(&segment.to_le_bytes());
    out[20..24].copy_from_slice(&offset.to_le_bytes());
    out[24..26].copy_from_slice(&(payload.len() as u16).to_le_bytes());
    out[26..28].copy_from_slice(&flags.to_le_bytes());
    out[32..len].copy_from_slice(payload);
    let checksum = crc(&out[..len]);
    out[28..32].copy_from_slice(&checksum.to_le_bytes());
    Some(len)
}

pub struct Request<'a> { pub op: u8, pub transfer: u64, pub request: u32, pub segment: u32, pub offset: u32, pub payload: &'a [u8] }
pub fn decode(input: &[u8]) -> Option<Request<'_>> {
    decode_frame(input, false)
}
pub fn decode_response(input: &[u8]) -> Option<Request<'_>> {
    decode_frame(input, true)
}
fn decode_frame(input: &[u8], response: bool) -> Option<Request<'_>> {
    if input.len() < 32 || input.len() > 480 || &input[..2] != b"DR" || input[2] != 1 { return None; }
    let len = u16::from_le_bytes(input[24..26].try_into().ok()?) as usize;
    let flags=u16::from_le_bytes(input[26..28].try_into().ok()?);
    if input.len() != 32 + len || (flags!=0 && !(response && flags==1 && matches!(input[3],130|131))) || crc(input) != u32::from_le_bytes(input[28..32].try_into().ok()?) { return None; }
    let transfer = u64::from_le_bytes(input[4..12].try_into().ok()?);
    let request = u32::from_le_bytes(input[12..16].try_into().ok()?);
    if transfer == 0 || request == 0 { return None; }
    Some(Request { op: input[3], transfer, request, segment: u32::from_le_bytes(input[16..20].try_into().ok()?), offset: u32::from_le_bytes(input[20..24].try_into().ok()?), payload: &input[32..] })
}

#[cfg(test)]
pub fn handle(input: &[u8], out: &mut [u8]) -> Option<usize> {
    if input.len() < 32 || input.len() > 480 || &input[..2] != b"DR" || input[2] != 1 { return None; }
    let len = u16::from_le_bytes(input[24..26].try_into().ok()?) as usize;
    if input.len() != 32 + len || input[26..28] != [0, 0] || crc(input) != u32::from_le_bytes(input[28..32].try_into().ok()?) { return None; }
    let transfer = u64::from_le_bytes(input[4..12].try_into().ok()?);
    let request = u32::from_le_bytes(input[12..16].try_into().ok()?);
    let segment = u32::from_le_bytes(input[16..20].try_into().ok()?);
    let offset = u32::from_le_bytes(input[20..24].try_into().ok()?);
    if transfer == 0 || request == 0 { return None; }
    let op = input[3];
    if op == 1 && segment == 0 && offset == 0 && input[32..] == [0x83, 1, 0x19, 1, 0xc0, 1] {
        encode(129, transfer, request, 0, 0, &[0x84, 1, 0x19, 1, 0xc0, 1, 0xf4], out)
    } else if (2..=6).contains(&op) {
        encode(255, transfer, request, segment, offset, &[0x82, op, 2], out)
    } else { None }
}
