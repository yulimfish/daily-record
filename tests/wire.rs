use daily_record_core::{decode, encode, Frame};

#[test]
fn design_wire_vectors() {
    let samples: &[(u8, u32, u32, &[u8], [u8; 4])] = &[
        (1, 1, 0, &[0x83, 1, 0x19, 1, 0xc0, 1], [0xa8, 0xae, 0x41, 0xcc]),
        (129, 1, 0, &[0x84, 1, 0x19, 1, 0xc0, 1, 0xf5], [0x6c, 0x15, 0xf6, 0x29]),
        (255, 2, 0, &[0x82, 2, 2], [0x2f, 0x89, 0xfb, 0xa8]),
        (132, 4, 1, b"abc", [0xbb, 0xd7, 0xde, 0x37]),
        (6, 5, 0, &[0x80], [0x68, 0xe5, 0x6f, 0x8f]),
        (134, 5, 0, &[0x80], [0x6f, 0x2d, 0xaa, 0xdd]),
    ];
    for &(opcode, request, segment, payload, crc) in samples {
        let frame = Frame { opcode, transfer: 1, request, segment, offset: 0, flags: 0, payload };
        let bytes = encode(&frame).unwrap();
        assert_eq!(&bytes[28..32], &crc);
        assert_eq!(decode(&bytes).unwrap(), frame);
    }
}

#[test]
fn rejects_corruption_and_oversized_payload() {
    let payload = vec![0; 448];
    let frame = Frame { opcode: 132, transfer: 1, request: 1, segment: 1, offset: 0, flags: 0, payload: &payload };
    let mut bytes = encode(&frame).unwrap();
    assert_eq!(bytes.len(), 480);
    bytes[479] ^= 1;
    assert!(decode(&bytes).is_err());
    let too_large = vec![0; 449];
    assert!(encode(&Frame { payload: &too_large, ..frame }).is_err());
}
