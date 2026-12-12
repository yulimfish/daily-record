#[cfg(test)]
mod tests {
    use super::*;

    fn sample_manifest(seq: u64, first: u64) -> Manifest {
        Manifest {
            id: [1; 16],
            session: [10; 16],
            seq,
            start_ms: 1_700_000_000_000,
            reason: 0,
            frames: 2,
            gaps: vec![],
            segments: vec![SegmentInfo {
                number: 1,
                first,
                frames: 2,
                rate: 16_000,
                channels: 1,
                bytes: 4,
                hash: [2; 32],
            }],
        }
    }

    #[test]
    fn validates_nine_element_manifest_and_rejects_trailing_bytes() {
        let m1 = sample_manifest(1, 0);
        let mut bytes = encode(&m1);
        assert_eq!(parse(&bytes, &[1; 16]), Ok(m1.clone()));
        bytes.push(0);
        assert!(parse(&bytes, &[1; 16]).is_err());

        // Subsequent per-object manifest (seq > 1) starts at global frame > 0 with empty gaps.
        let m2 = sample_manifest(2, 131_050);
        assert_eq!(parse(&encode(&m2), &[1; 16]), Ok(m2));

        // Legacy 7-element manifest rejected.
        let mut legacy = vec![0x87, 1, 0x50];
        legacy.extend([1; 16]);
        legacy.extend([0, 0, 2, 0x80, 0x81, 0x88, 1, 0, 2, 1, 0x19, 0x3e, 0x80, 1, 4, 0x58, 32]);
        legacy.extend([2; 32]);
        assert!(parse(&legacy, &[1; 16]).is_err());
    }

    #[test]
    fn rejects_wrong_id_seq_reason_frame_sum_and_segment_fields() {
        let m = sample_manifest(1, 0);
        let bytes = encode(&m);
        assert!(parse(&bytes, &[2; 16]).is_err());

        let mut bad_seq = m.clone();
        bad_seq.seq = 0;
        assert!(parse(&encode(&bad_seq), &[1; 16]).is_err());

        for reason in 0..=4 {
            let mut ok_reason = m.clone();
            ok_reason.reason = reason;
            assert!(parse(&encode(&ok_reason), &[1; 16]).is_ok());
        }
        for bad_reason in [5, 255] {
            let mut bad = m.clone();
            bad.reason = bad_reason;
            assert!(parse(&encode(&bad), &[1; 16]).is_err());
        }

        let mut bad_sum = m.clone();
        bad_sum.frames = 3;
        assert!(parse(&encode(&bad_sum), &[1; 16]).is_err());

        let mut bad_num = m.clone();
        bad_num.segments[0].number = 2;
        assert!(parse(&encode(&bad_num), &[1; 16]).is_err());

        // Version != 1 rejected.
        let mut bad_ver = bytes.clone();
        bad_ver[1] = 2;
        assert!(parse(&bad_ver, &[1; 16]).is_err());

        // Zero frames, non-1 format, zero rate/channels/bytes rejected.
        let mut zero_frames = m.clone();
        zero_frames.frames = 0;
        zero_frames.segments[0].frames = 0;
        assert!(parse(&encode(&zero_frames), &[1; 16]).is_err());

        let mut zero_rate = m.clone();
        zero_rate.segments[0].rate = 0;
        assert!(parse(&encode(&zero_rate), &[1; 16]).is_err());

        let mut zero_ch = m.clone();
        zero_ch.segments[0].channels = 0;
        assert!(parse(&encode(&zero_ch), &[1; 16]).is_err());

        let mut zero_bytes = m;
        zero_bytes.segments[0].bytes = 0;
        assert!(parse(&encode(&zero_bytes), &[1; 16]).is_err());
    }

    #[test]
    fn validates_multi_segment_and_gaps_rules() {
        // Multi-segment manifest with gap between segments and trailing null gap.
        let multi = Manifest {
            id: [1; 16],
            session: [10; 16],
            seq: 1,
            start_ms: 0,
            reason: 1,
            frames: 9,
            gaps: vec![
                Gap { first: 2, frames: Some(3) },
                Gap { first: 9, frames: Some(1) },
                Gap { first: 13, frames: None },
            ],
            segments: vec![
                SegmentInfo { number: 1, first: 0, frames: 2, rate: 16_000, channels: 1, bytes: 48, hash: [2; 32] },
                SegmentInfo { number: 2, first: 5, frames: 4, rate: 16_000, channels: 1, bytes: 52, hash: [3; 32] },
                SegmentInfo { number: 3, first: 10, frames: 3, rate: 16_000, channels: 1, bytes: 50, hash: [4; 32] },
            ],
        };
        assert_eq!(parse(&encode(&multi), &[1; 16]), Ok(multi.clone()));

        // Multi-segment starting at seq > 1 with pre-segment gap and trailing finite gap.
        let multi_seq2 = Manifest {
            id: [1; 16],
            session: [10; 16],
            seq: 2,
            start_ms: 100,
            reason: 0,
            frames: 5,
            gaps: vec![
                Gap { first: 100, frames: Some(5) },
                Gap { first: 110, frames: Some(2) },
            ],
            segments: vec![
                SegmentInfo { number: 1, first: 105, frames: 2, rate: 16_000, channels: 1, bytes: 48, hash: [2; 32] },
                SegmentInfo { number: 2, first: 107, frames: 3, rate: 16_000, channels: 1, bytes: 50, hash: [3; 32] },
            ],
        };
        assert_eq!(parse(&encode(&multi_seq2), &[1; 16]), Ok(multi_seq2));

        // Non-trailing null gap rejected.
        let mut non_trailing_null = multi.clone();
        non_trailing_null.gaps = vec![
            Gap { first: 13, frames: None },
            Gap { first: 14, frames: Some(1) },
        ];
        assert!(parse(&encode(&non_trailing_null), &[1; 16]).is_err());

        // Null gap before a segment rejected.
        let mut null_before_seg = multi.clone();
        null_before_seg.gaps = vec![Gap { first: 2, frames: None }];
        assert!(parse(&encode(&null_before_seg), &[1; 16]).is_err());

        // Gap with len == 0 rejected.
        let mut zero_gap = sample_manifest(1, 0);
        zero_gap.gaps = vec![Gap { first: 2, frames: Some(0) }];
        assert!(parse(&encode(&zero_gap), &[1; 16]).is_err());

        // Overlapping / unbridged gap rejected, and seq == 1 starting > 0 without gap at 0 rejected.
        assert!(parse(&encode(&sample_manifest(1, 5)), &[1; 16]).is_err());
        let mut overlap_gap = multi;
        overlap_gap.gaps[0].frames = Some(4);
        assert!(parse(&encode(&overlap_gap), &[1; 16]).is_err());
    }

    #[test]
    fn rejects_noncanonical_cbor_indefinite_lengths_and_oversize() {
        let mut bytes = encode(&sample_manifest(1, 0));
        // Overlong integer for version=1: replace 0x01 at index 1 with [0x18, 0x01].
        assert_eq!(bytes[1], 1);
        bytes.splice(1..2, [0x18, 0x01]);
        assert!(parse(&bytes, &[1; 16]).is_err());

        // Indefinite outer array.
        let mut indef = encode(&sample_manifest(1, 0));
        indef[0] = 0x9f;
        indef.push(0xff);
        assert!(parse(&indef, &[1; 16]).is_err());

        // Over 1 MiB input rejected immediately.
        let oversized = vec![0x89; 1024 * 1024 + 1];
        assert!(parse(&oversized, &[1; 16]).is_err());
    }
}
use crate::control::{Error, Reader};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gap {
    pub first: u64,
    pub frames: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentInfo {
    pub number: u32,
    pub first: u64,
    pub frames: u64,
    pub rate: u32,
    pub channels: u32,
    pub bytes: u32,
    pub hash: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub id: [u8; 16],
    pub session: [u8; 16],
    pub seq: u64,
    pub start_ms: u64,
    pub reason: u8,
    pub frames: u64,
    pub gaps: Vec<Gap>,
    pub segments: Vec<SegmentInfo>,
}

#[cfg(test)]
pub(crate) fn encode(m: &Manifest) -> Vec<u8> {
    use crate::control::{encode_array_header, encode_bytes, encode_uint};
    let mut out = vec![0x89];
    encode_uint(&mut out, 1);
    encode_bytes(&mut out, &m.id);
    encode_bytes(&mut out, &m.session);
    encode_uint(&mut out, m.seq);
    encode_uint(&mut out, m.start_ms);
    encode_uint(&mut out, m.reason.into());
    encode_uint(&mut out, m.frames);
    encode_array_header(&mut out, m.gaps.len());
    for g in &m.gaps {
        out.push(0x82);
        encode_uint(&mut out, g.first);
        match g.frames {
            Some(n) => encode_uint(&mut out, n),
            None => out.push(0xf6),
        }
    }
    encode_array_header(&mut out, m.segments.len());
    for s in &m.segments {
        out.push(0x88);
        encode_uint(&mut out, s.number.into());
        encode_uint(&mut out, s.first);
        encode_uint(&mut out, s.frames);
        encode_uint(&mut out, 1);
        encode_uint(&mut out, s.rate.into());
        encode_uint(&mut out, s.channels.into());
        encode_uint(&mut out, s.bytes.into());
        encode_bytes(&mut out, &s.hash);
    }
    out
}

pub fn parse(input: &[u8], id: &[u8; 16]) -> Result<Manifest, Error> {
    if input.len() > 1024 * 1024 { return Err(Error::Invalid); }
    let mut r = Reader::new(input); r.array(9)?;
    if r.uint()? != 1 || r.bytes()? != id { return Err(Error::Invalid); }
    let session: [u8; 16] = r.bytes()?.try_into().map_err(|_| Error::Invalid)?;
    let seq = r.uint()?;
    if seq == 0 { return Err(Error::Invalid); }
    let start_ms = r.uint()?;
    let reason = u8::try_from(r.uint()?).map_err(|_| Error::Invalid)?;
    if reason > 4 { return Err(Error::Invalid); }
    let declared = r.uint()?;
    let count = r.array_len()?;
    if count > input.len() as u64 { return Err(Error::Invalid); }
    let mut gaps = Vec::new();
    for i in 0..count {
        r.array(2)?; let first = r.uint()?; let frames = r.optional_uint()?;
        if frames == Some(0) || (frames.is_none() && i + 1 != count) { return Err(Error::Invalid); }
        if let Some(prev) = gaps.last() {
            let prev: &Gap = prev;
            let size = prev.frames.ok_or(Error::Invalid)?;
            if first < u64::checked_add(prev.first, size).ok_or(Error::Invalid)? { return Err(Error::Invalid); }
        }
        gaps.push(Gap { first, frames });
    }
    let count = r.array_len()?;
    if count == 0 || count > input.len() as u64 { return Err(Error::Invalid); }
    let mut segments = Vec::new(); let mut sum = 0u64; let mut end = 0u64; let mut gap = 0usize;
    for i in 0..count {
        r.array(8)?;
        let number = u32::try_from(r.uint()?).map_err(|_| Error::Invalid)?;
        let first = r.uint()?; let frames = r.uint()?; let format = r.uint()?;
        let rate = u32::try_from(r.uint()?).map_err(|_| Error::Invalid)?;
        let channels = u32::try_from(r.uint()?).map_err(|_| Error::Invalid)?;
        let bytes = u32::try_from(r.uint()?).map_err(|_| Error::Invalid)?;
        let hash = r.bytes()?.try_into().map_err(|_| Error::Invalid)?;
        if u64::from(number) != i + 1 || frames == 0 || format != 1 || rate == 0 || channels == 0 || bytes == 0 { return Err(Error::Invalid); }
        if i == 0 && seq > 1 {
            end = match gaps.first() {
                Some(g) if g.first < first => g.first,
                _ => first,
            };
        }
        if first < end { return Err(Error::Invalid); }
        while end < first {
            let g = gaps.get(gap).ok_or(Error::Invalid)?;
            if g.first != end { return Err(Error::Invalid); }
            end = end.checked_add(g.frames.ok_or(Error::Invalid)?).ok_or(Error::Invalid)?;
            gap += 1;
        }
        if end != first { return Err(Error::Invalid); }
        end = first.checked_add(frames).ok_or(Error::Invalid)?;
        sum = sum.checked_add(frames).ok_or(Error::Invalid)?;
        segments.push(SegmentInfo { number, first, frames, rate, channels, bytes, hash });
    }
    for g in gaps.iter().skip(gap) {
        if g.first != end { return Err(Error::Invalid); }
        if let Some(len) = g.frames { end = end.checked_add(len).ok_or(Error::Invalid)?; }
    }
    if sum != declared { return Err(Error::Invalid); }
    r.finish()?;
    Ok(Manifest { id: *id, session, seq, start_ms, reason, frames: declared, gaps, segments })
}
