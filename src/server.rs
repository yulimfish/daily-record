//! Public probe and fail-closed response only; this is not an authenticated server.
use alloc::vec::Vec;
use crate::{decode, encode, Frame};

pub fn handle_unverified(input: &[u8]) -> Option<Vec<u8>> {
    let request = decode(input).ok()?;
    if request.transfer == 0 || request.request == 0 || request.flags != 0 { return None; }
    let hello = request.opcode == 1 && request.segment == 0 && request.offset == 0
        && request.payload == [0x83, 1, 0x19, 1, 0xc0, 1];
    let caps = [0x84, 1, 0x19, 1, 0xc0, 1, 0xf4];
    let error = [0x82, request.opcode, 2];
    // The opcode is encoded directly only for small v1 request codes.
    if !hello && !(2..=6).contains(&request.opcode) { return None; }
    let (opcode, payload): (u8, &[u8]) = if hello { (129, &caps) } else { (255, &error) };
    encode(&Frame { opcode, transfer: request.transfer, request: request.request,
        segment: request.segment, offset: request.offset, flags: 0, payload }).ok()
}
