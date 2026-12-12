use daily_record_core::{decode, encode, Frame, server::handle_unverified};

#[test]
fn unverified_list_gets_only_generic_error() {
    let request = encode(&Frame { opcode: 2, transfer: 7, request: 1, segment: 0, offset: 0, flags: 0, payload: &[0x81, 0] }).unwrap();
    let response = handle_unverified(&request).unwrap();
    let frame = decode(&response).unwrap();
    assert_eq!(frame.opcode, 255);
    assert_eq!(frame.payload, &[0x82, 2, 2]);
    assert_eq!((frame.transfer, frame.request, frame.segment, frame.offset), (7, 1, 0, 0));
}

#[test]
fn hello_returns_only_public_capabilities() {
    let request = encode(&Frame { opcode: 1, transfer: 7, request: 1, segment: 0, offset: 0, flags: 0, payload: &[0x83, 1, 0x19, 1, 0xc0, 1] }).unwrap();
    let response = handle_unverified(&request).unwrap();
    let frame = decode(&response).unwrap();
    assert_eq!(frame.opcode, 129);
    assert_eq!(frame.payload, &[0x84, 1, 0x19, 1, 0xc0, 1, 0xf4]);
}

#[test]
fn malformed_frame_is_silently_dropped() {
    let mut request = encode(&Frame { opcode: 2, transfer: 7, request: 1, segment: 0, offset: 0, flags: 0, payload: &[0x81, 0] }).unwrap();
    *request.last_mut().unwrap() ^= 1;
    assert!(handle_unverified(&request).is_none());
}
