#[cfg(test)]
mod tests {
    use super::*;

    fn raw_frame(magic: [u8; 2], version: u8, opcode: u8, flags: u16, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0; 32];
        out[0..2].copy_from_slice(&magic);
        out[2] = version;
        out[3] = opcode;
        out[4..12].copy_from_slice(&1u64.to_le_bytes());
        out[12..16].copy_from_slice(&1u32.to_le_bytes());
        out[24..26].copy_from_slice(&(payload.len() as u16).to_le_bytes());
        out[26..28].copy_from_slice(&flags.to_le_bytes());
        let crc = checksum(&out[..28], payload);
        out[28..32].copy_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn documented_hello_vector() {
        let frame = Frame { opcode: 1, transfer: 1, request: 1, segment: 0, offset: 0, flags: 0, payload: vec![0x83, 1, 0x19, 1, 0xc0, 1] };
        let expected = [0x44,0x52,1,1,1,0,0,0,0,0,0,0,1,0,0,0,0,0,0,0,0,0,0,0,6,0,0,0,0xa8,0xae,0x41,0xcc,0x83,1,0x19,1,0xc0,1];
        assert_eq!(encode(&frame).unwrap(), expected);
        assert_eq!(decode(&expected).unwrap(), frame);
    }

    #[test]
    fn remaining_documented_vectors_and_corruption() {
        let cases: &[(u8, u32, u32, &[u8], [u8; 4])] = &[
            (129, 1, 0, &[0x84,1,0x19,1,0xc0,1,0xf5], [0x6c,0x15,0xf6,0x29]),
            (255, 2, 0, &[0x82,2,2], [0x2f,0x89,0xfb,0xa8]),
            (132, 4, 1, b"abc", [0xbb,0xd7,0xde,0x37]),
            (6, 5, 0, &[0x80], [0x68,0xe5,0x6f,0x8f]),
            (134, 5, 0, &[0x80], [0x6f,0x2d,0xaa,0xdd]),
        ];
        for &(opcode, request, segment, payload, crc) in cases {
            let frame = Frame { opcode, transfer: 1, request, segment, offset: 0, flags: 0, payload: payload.to_vec() };
            let mut bytes = encode(&frame).unwrap();
            assert_eq!(&bytes[28..32], &crc);
            assert_eq!(decode(&bytes).unwrap(), frame);
            *bytes.last_mut().unwrap() ^= 1;
            assert_eq!(decode(&bytes), Err(WireError::Checksum));
        }
    }

    #[test]
    fn size_and_flags_are_bounded() {
        let mut frame = Frame { opcode: 132, transfer: 1, request: 1, segment: 1, offset: 0, flags: 0, payload: vec![0; 448] };
        assert_eq!(decode(&encode(&frame).unwrap()).unwrap(), frame);
        frame.payload.push(0);
        assert_eq!(encode(&frame), Err(WireError::Length));
        frame.payload.pop();
        frame.flags = 1;
        assert_eq!(encode(&frame), Err(WireError::Flags));
    }

    #[test]
    fn rejects_bad_magic_and_version() {
        assert_eq!(decode(&raw_frame(*b"XX", 1, 1, 0, &[0x80])), Err(WireError::Magic));
        assert_eq!(decode(&raw_frame(*b"DX", 1, 1, 0, &[0x80])), Err(WireError::Magic));
        assert_eq!(decode(&raw_frame(*b"DR", 0, 1, 0, &[0x80])), Err(WireError::Version));
        assert_eq!(decode(&raw_frame(*b"DR", 2, 1, 0, &[0x80])), Err(WireError::Version));
    }

    #[test]
    fn rejects_length_under_32_over_480_and_size_mismatch() {
        let empty = raw_frame(*b"DR", 1, 6, 0, &[]);
        assert_eq!(empty.len(), 32);
        assert!(decode(&empty).is_ok());

        assert_eq!(decode(&[]), Err(WireError::Length));
        assert_eq!(decode(&empty[..31]), Err(WireError::Length));

        let too_long = raw_frame(*b"DR", 1, 132, 0, &[0; 449]);
        assert_eq!(too_long.len(), 481);
        assert_eq!(decode(&too_long), Err(WireError::Length));

        // Declared payload size does not match actual trailing byte count.
        let mut short_declared = raw_frame(*b"DR", 1, 132, 0, b"abc");
        short_declared[24..26].copy_from_slice(&2u16.to_le_bytes());
        assert_eq!(decode(&short_declared), Err(WireError::Length));

        let mut long_declared = raw_frame(*b"DR", 1, 132, 0, b"abc");
        long_declared[24..26].copy_from_slice(&4u16.to_le_bytes());
        assert_eq!(decode(&long_declared), Err(WireError::Length));
    }

    #[test]
    fn flags_one_is_allowed_only_on_page_and_manifest() {
        for opcode in [130u8, 131u8] {
            let f0 = Frame { opcode, transfer: 1, request: 1, segment: 0, offset: 0, flags: 0, payload: vec![1] };
            let f1 = Frame { opcode, transfer: 1, request: 1, segment: 0, offset: 0, flags: 1, payload: vec![1] };
            let f2 = Frame { opcode, transfer: 1, request: 1, segment: 0, offset: 0, flags: 2, payload: vec![1] };
            assert_eq!(decode(&encode(&f0).unwrap()), Ok(f0));
            assert_eq!(decode(&encode(&f1).unwrap()), Ok(f1));
            assert_eq!(encode(&f2), Err(WireError::Flags));
            assert_eq!(decode(&raw_frame(*b"DR", 1, opcode, 2, &[1])), Err(WireError::Flags));
        }

        for opcode in [1u8, 2, 3, 4, 5, 6, 129, 132, 133, 134, 255] {
            let f = Frame { opcode, transfer: 1, request: 1, segment: 0, offset: 0, flags: 1, payload: vec![1] };
            assert_eq!(encode(&f), Err(WireError::Flags));
            assert_eq!(decode(&raw_frame(*b"DR", 1, opcode, 1, &[1])), Err(WireError::Flags));
        }
    }
}
#[derive(Debug, PartialEq, Eq)]
pub struct Frame {
    pub opcode: u8,
    pub transfer: u64,
    pub request: u32,
    pub segment: u32,
    pub offset: u32,
    pub flags: u16,
    pub payload: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum WireError { Length, Magic, Version, Flags, Checksum }

fn checksum(header: &[u8], payload: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in header.iter().chain(payload) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

fn valid_flags(opcode: u8, flags: u16) -> bool {
    flags == 0 || (flags == 1 && (opcode == 130 || opcode == 131))
}

pub fn encode(frame: &Frame) -> Result<Vec<u8>, WireError> {
    if frame.payload.len() > 448 { return Err(WireError::Length); }
    if !valid_flags(frame.opcode, frame.flags) { return Err(WireError::Flags); }
    let mut output = vec![0; 32];
    output[0..2].copy_from_slice(b"DR");
    output[2] = 1;
    output[3] = frame.opcode;
    output[4..12].copy_from_slice(&frame.transfer.to_le_bytes());
    output[12..16].copy_from_slice(&frame.request.to_le_bytes());
    output[16..20].copy_from_slice(&frame.segment.to_le_bytes());
    output[20..24].copy_from_slice(&frame.offset.to_le_bytes());
    output[24..26].copy_from_slice(&(frame.payload.len() as u16).to_le_bytes());
    output[26..28].copy_from_slice(&frame.flags.to_le_bytes());
    let crc = checksum(&output[..28], &frame.payload);
    output[28..32].copy_from_slice(&crc.to_le_bytes());
    output.extend_from_slice(&frame.payload);
    Ok(output)
}

pub fn decode(input: &[u8]) -> Result<Frame, WireError> {
    if input.len() < 32 || input.len() > 480 { return Err(WireError::Length); }
    let size = u16::from_le_bytes(input[24..26].try_into().unwrap()) as usize;
    if input.len() != 32 + size { return Err(WireError::Length); }
    if &input[..2] != b"DR" { return Err(WireError::Magic); }
    if input[2] != 1 { return Err(WireError::Version); }
    if checksum(&input[..28], &input[32..]) != u32::from_le_bytes(input[28..32].try_into().unwrap()) { return Err(WireError::Checksum); }
    let flags = u16::from_le_bytes(input[26..28].try_into().unwrap());
    if !valid_flags(input[3], flags) { return Err(WireError::Flags); }
    Ok(Frame {
        opcode: input[3], transfer: u64::from_le_bytes(input[4..12].try_into().unwrap()),
        request: u32::from_le_bytes(input[12..16].try_into().unwrap()),
        segment: u32::from_le_bytes(input[16..20].try_into().unwrap()),
        offset: u32::from_le_bytes(input[20..24].try_into().unwrap()), flags,
        payload: input[32..].to_vec(),
    })
}
