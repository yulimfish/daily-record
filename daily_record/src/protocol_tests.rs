use crate::protocol;
use std::vec::Vec;

#[test]
fn hello_returns_caps_and_sensitive_requests_are_denied() {
    let hello = [0x83, 1, 0x19, 1, 0xc0, 1];
    let mut request = [0; 480];
    let n = protocol::encode(1, 1, 1, 0, 0, &hello, &mut request).unwrap();
    let mut response = [0; 480];
    let n = protocol::handle(&request[..n], &mut response).unwrap();
    assert_eq!(response[3], 129);
    assert_eq!(&response[32..n], &[0x84, 1, 0x19, 1, 0xc0, 1, 0xf4]);
    let n = protocol::encode(2, 1, 2, 0, 0, &[0x81, 0], &mut request).unwrap();
    let n = protocol::handle(&request[..n], &mut response).unwrap();
    assert_eq!(response[3], 255);
    assert_eq!(&response[32..n], &[0x82, 2, 2]);
    request[n - 1] ^= 1;
    assert!(protocol::handle(&request[..n], &mut response).is_none());
}

#[test]
fn all_six_design_wire_vectors_and_crc_corruption_drop() {
    let vectors: &[(u8, u32, u32, &[u8], [u8; 4], bool)] = &[
        (1, 1, 0, &[0x83, 1, 0x19, 1, 0xc0, 1], [0xa8, 0xae, 0x41, 0xcc], false),
        (129, 1, 0, &[0x84, 1, 0x19, 1, 0xc0, 1, 0xf5], [0x6c, 0x15, 0xf6, 0x29], true),
        (255, 2, 0, &[0x82, 2, 2], [0x2f, 0x89, 0xfb, 0xa8], true),
        (132, 4, 1, b"abc", [0xbb, 0xd7, 0xde, 0x37], true),
        (6, 5, 0, &[0x80], [0x68, 0xe5, 0x6f, 0x8f], false),
        (134, 5, 0, &[0x80], [0x6f, 0x2d, 0xaa, 0xdd], true),
    ];
    for &(op, req, seg, payload, expected_crc, is_response) in vectors {
        let mut frame = [0u8; 480];
        let n = protocol::encode(op, 1, req, seg, 0, payload, &mut frame).unwrap();
        assert_eq!(&frame[..2], b"DR");
        assert_eq!(frame[2], 1);
        assert_eq!(frame[3], op);
        assert_eq!(&frame[4..12], &1u64.to_le_bytes());
        assert_eq!(&frame[12..16], &req.to_le_bytes());
        assert_eq!(&frame[16..20], &seg.to_le_bytes());
        assert_eq!(&frame[20..24], &0u32.to_le_bytes());
        assert_eq!(&frame[24..26], &(payload.len() as u16).to_le_bytes());
        assert_eq!(&frame[26..28], &0u16.to_le_bytes());
        assert_eq!(&frame[28..32], &expected_crc);
        assert_eq!(&frame[32..n], payload);

        let decoded = if is_response {
            protocol::decode_response(&frame[..n]).unwrap()
        } else {
            protocol::decode(&frame[..n]).unwrap()
        };
        assert_eq!(decoded.op, op);
        assert_eq!(decoded.transfer, 1);
        assert_eq!(decoded.request, req);
        assert_eq!(decoded.segment, seg);
        assert_eq!(decoded.offset, 0);
        assert_eq!(decoded.payload, payload);

        // Fault vector 1: flip last bit while retaining original CRC -> must drop.
        frame[n - 1] ^= 1;
        assert!(protocol::decode(&frame[..n]).is_none());
        assert!(protocol::decode_response(&frame[..n]).is_none());
    }
}

#[test]
fn payload_448_449_bound_and_flags_are_enforced() {
    let mut frame = [0u8; 480];
    // Fault vector 2: 448 bytes accepted, 449 bytes rejected.
    let n = protocol::encode(132, 1, 4, 1, 0, &[0xaa; 448], &mut frame).unwrap();
    assert_eq!(n, 480);
    assert_eq!(protocol::decode_response(&frame[..n]).unwrap().payload.len(), 448);
    assert!(protocol::encode(132, 1, 4, 1, 0, &[0xaa; 449], &mut frame).is_none());

    // Hand-craft a 481-byte frame with len=449 and valid CRC -> decoder must still reject.
    let mut oversized = [0u8; 481];
    oversized[..2].copy_from_slice(b"DR");
    oversized[2] = 1;
    oversized[3] = 132;
    oversized[4..12].copy_from_slice(&1u64.to_le_bytes());
    oversized[12..16].copy_from_slice(&4u32.to_le_bytes());
    oversized[16..20].copy_from_slice(&1u32.to_le_bytes());
    oversized[24..26].copy_from_slice(&449u16.to_le_bytes());
    let mut crc = !0u32;
    for (i, &b) in oversized.iter().enumerate() {
        if (28..32).contains(&i) {
            continue;
        }
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    oversized[28..32].copy_from_slice(&(!crc).to_le_bytes());
    assert!(protocol::decode(&oversized).is_none());
    assert!(protocol::decode_response(&oversized).is_none());

    // Continuation flag only allowed on responses 130 and 131.
    assert!(protocol::encode_flags(130, 1, 2, 0, 0, 1, &[0x82, 4, 0x80], &mut frame).is_some());
    assert!(protocol::encode_flags(131, 1, 3, 0, 0, 1, &[0x80], &mut frame).is_some());
    assert!(protocol::encode_flags(132, 1, 4, 1, 0, 1, b"abc", &mut frame).is_none());
    assert!(protocol::encode_flags(2, 1, 2, 0, 0, 1, &[0x81, 0], &mut frame).is_none());
}

#[test]
fn synthetic_data_can_be_framed_as_ordered_chunks() {
    let source: Vec<u8> = (0..1000).map(|n| (n % 251) as u8).collect();
    let mut result = Vec::new();
    for (index, chunk) in source.chunks(448).enumerate() {
        let mut frame = [0; 480];
        let offset = (index * 448) as u32;
        let n = protocol::encode(132, 1, index as u32 + 1, 1, offset, chunk, &mut frame).unwrap();
        assert_eq!(u32::from_le_bytes(frame[20..24].try_into().unwrap()), result.len() as u32);
        result.extend_from_slice(&frame[32..n]);
    }
    assert_eq!(result, source);
}
