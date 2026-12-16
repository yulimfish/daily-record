use daily_record_core::segment_index::{
    append_end, append_gap, append_segment, scan, GapRecord, IndexEntry, IndexError, IndexIo,
    SegmentRecord, REASON_CAPTURE_ERROR, REASON_INTERRUPTED, REASON_NORMAL, REASON_NO_SPACE,
    REASON_WRITE_ERROR,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Default)]
struct Index {
    records: BTreeMap<u64, Vec<u8>>,
    segments: BTreeMap<u64, (u64, [u8; 32])>,
    tear: bool,
}

impl IndexIo for Index {
    type Error = ();
    fn read(&mut self, sequence: u64) -> Result<Option<Vec<u8>>, ()> {
        Ok(self.records.get(&sequence).cloned())
    }
    fn has_after(&mut self, sequence: u64) -> Result<bool, ()> {
        Ok(self.records.keys().any(|&key| key > sequence))
    }
    fn publish_new(&mut self, sequence: u64, bytes: &[u8]) -> Result<(), ()> {
        if self.records.contains_key(&sequence) { return Err(()); }
        if self.tear { return Err(()); }
        self.records.insert(sequence, bytes.to_vec());
        Ok(())
    }
    fn segment(&mut self, sequence: u64) -> Result<Option<(u64, [u8; 32])>, ()> {
        Ok(self.segments.get(&sequence).copied())
    }
}

fn segment(first_frame: u64, tag: u64) -> SegmentRecord {
    SegmentRecord {
        first_frame,
        frames: 4,
        sample_rate: 16_000,
        channels: 1,
        bytes: 52,
        sha256: [(tag % 251) as u8; 32],
        reason: REASON_NORMAL,
    }
}

#[test]
fn invalid_pcm_byte_rate_is_rejected_before_index_publication() {
    let mut io = Index::default();
    let mut cursor = scan(&mut io, [1; 16], |_, _| {}).unwrap();
    let mut s = segment(0, 0);
    s.sample_rate = u32::MAX;
    io.segments.insert(1, (s.bytes, s.sha256));
    assert_eq!(append_segment(&mut io, &mut cursor, &s), Err(IndexError::Invalid));
    assert!(io.records.is_empty());
}

#[test]
fn thousands_of_segments_survive_restart_in_oldest_first_order() {
    let id = [4; 16];
    let mut io = Index::default();
    let mut cursor = scan(&mut io, id, |_, _| {}).unwrap();
    for i in 0..5000u64 {
        let s = segment(i * 4, i);
        io.segments.insert(i + 1, (s.bytes, s.sha256));
        append_segment(&mut io, &mut cursor, &s).unwrap();
    }
    let mut count = 0;
    let recovered = scan(&mut io, id, |seq, entry| {
        assert_eq!(seq, count + 1);
        match entry {
            IndexEntry::Segment(s) => assert_eq!(s.first_frame, count * 4),
            other => panic!("unexpected entry: {other:?}"),
        }
        count += 1;
    })
    .unwrap();
    assert_eq!(count, 5000);
    assert_eq!(recovered, cursor);
    assert_eq!(recovered.segment_count(), 5000);
    assert_eq!(recovered.audio_frames(), 20_000);
    assert_eq!(recovered.frame_position(), 20_000);
}

#[test]
fn failed_publish_or_corruption_never_hides_prior_records() {
    let id = [1; 16];
    let mut io = Index::default();
    let mut cursor = scan(&mut io, id, |_, _| {}).unwrap();
    let first = segment(0, 0);
    io.segments.insert(1, (first.bytes, first.sha256));
    append_segment(&mut io, &mut cursor, &first).unwrap();
    let saved = cursor.clone();
    let next = segment(4, 1);
    io.segments.insert(2, (next.bytes, next.sha256));
    io.tear = true;
    assert_eq!(append_segment(&mut io, &mut cursor, &next), Err(IndexError::Storage));
    assert_eq!(cursor, saved);
    assert_eq!(scan(&mut io, id, |_, _| {}).unwrap(), saved);
    io.tear = false;
    append_segment(&mut io, &mut cursor, &next).unwrap();
    io.records.get_mut(&2).unwrap()[20] ^= 1;
    let mut seen = 0;
    assert_eq!(scan(&mut io, id, |_, _| seen += 1), Err(IndexError::Corrupt));
    assert_eq!(seen, 1);
    assert!(io.records.contains_key(&1));
}

#[test]
fn missing_middle_record_is_not_mistaken_for_end_of_session() {
    let id = [2; 16];
    let mut io = Index::default();
    let mut cursor = scan(&mut io, id, |_, _| {}).unwrap();
    for i in 0..3 {
        let s = segment(i * 4, i);
        io.segments.insert(i + 1, (s.bytes, s.sha256));
        append_segment(&mut io, &mut cursor, &s).unwrap();
    }
    io.records.remove(&2);
    assert_eq!(scan(&mut io, id, |_, _| {}), Err(IndexError::Corrupt));
}

#[test]
fn finite_gaps_advance_frame_position_and_survive_restart() {
    let id = [5; 16];
    let mut io = Index::default();
    let mut cursor = scan(&mut io, id, |_, _| {}).unwrap();

    // Contiguous finite gaps before and between segments.
    append_gap(&mut io, &mut cursor, &GapRecord { first_frame: 0, frames: Some(3) }).unwrap();
    assert_eq!(cursor.frame_position(), 3);
    assert_eq!(cursor.audio_frames(), 0);

    let s1 = segment(3, 1);
    io.segments.insert(1, (s1.bytes, s1.sha256));
    append_segment(&mut io, &mut cursor, &s1).unwrap();

    // Two contiguous known-length gaps between segment 1 and segment 2.
    append_gap(&mut io, &mut cursor, &GapRecord { first_frame: 7, frames: Some(5) }).unwrap();
    append_gap(&mut io, &mut cursor, &GapRecord { first_frame: 12, frames: Some(2) }).unwrap();

    // Non-contiguous gap or segment must be rejected.
    assert_eq!(
        append_gap(&mut io, &mut cursor, &GapRecord { first_frame: 13, frames: Some(1) }),
        Err(IndexError::Invalid)
    );
    assert_eq!(append_segment(&mut io, &mut cursor, &segment(13, 2)), Err(IndexError::Invalid));

    let s2 = segment(14, 2);
    io.segments.insert(2, (s2.bytes, s2.sha256));
    append_segment(&mut io, &mut cursor, &s2).unwrap();

    let mut visited = Vec::new();
    let recovered = scan(&mut io, id, |seq, entry| visited.push((seq, entry.clone()))).unwrap();
    assert_eq!(recovered, cursor);
    assert_eq!(recovered.segment_count(), 2);
    assert_eq!(recovered.audio_frames(), 8);
    assert_eq!(recovered.frame_position(), 18);
    assert!(!recovered.has_open_gap());
    assert_eq!(
        visited,
        vec![
            (1, IndexEntry::Gap(GapRecord { first_frame: 0, frames: Some(3) })),
            (2, IndexEntry::Segment(s1)),
            (3, IndexEntry::Gap(GapRecord { first_frame: 7, frames: Some(5) })),
            (4, IndexEntry::Gap(GapRecord { first_frame: 12, frames: Some(2) })),
            (5, IndexEntry::Segment(s2)),
        ]
    );
}

#[test]
fn invalid_zero_length_gap_and_trailing_open_gap_are_enforced() {
    let id = [6; 16];
    let mut io = Index::default();
    let mut cursor = scan(&mut io, id, |_, _| {}).unwrap();

    // Zero-length gap is invalid.
    assert_eq!(
        append_gap(&mut io, &mut cursor, &GapRecord { first_frame: 0, frames: Some(0) }),
        Err(IndexError::Invalid)
    );

    let s1 = segment(0, 1);
    io.segments.insert(1, (s1.bytes, s1.sha256));
    append_segment(&mut io, &mut cursor, &s1).unwrap();

    // Zero-length gap at non-zero offset is also invalid.
    assert_eq!(
        append_gap(&mut io, &mut cursor, &GapRecord { first_frame: 4, frames: Some(0) }),
        Err(IndexError::Invalid)
    );

    // Trailing open-ended (None) gap is valid once.
    append_gap(&mut io, &mut cursor, &GapRecord { first_frame: 4, frames: None }).unwrap();
    assert!(cursor.has_open_gap());

    // Subsequent segments or gaps after an open-ended gap must be rejected.
    let s2 = segment(4, 2);
    io.segments.insert(2, (s2.bytes, s2.sha256));
    assert_eq!(append_segment(&mut io, &mut cursor, &s2), Err(IndexError::Invalid));
    assert_eq!(
        append_gap(&mut io, &mut cursor, &GapRecord { first_frame: 4, frames: Some(1) }),
        Err(IndexError::Invalid)
    );
    assert_eq!(
        append_gap(&mut io, &mut cursor, &GapRecord { first_frame: 4, frames: None }),
        Err(IndexError::Invalid)
    );

    // End reason can still be appended after a trailing open-ended gap.
    append_end(&mut io, &mut cursor, REASON_WRITE_ERROR).unwrap();
    assert_eq!(append_end(&mut io, &mut cursor, REASON_NORMAL), Err(IndexError::Invalid));

    let recovered = scan(&mut io, id, |_, _| {}).unwrap();
    assert_eq!(recovered, cursor);
    assert!(recovered.has_open_gap());
    assert_eq!(recovered.end_reason(), Some(REASON_WRITE_ERROR));
}

#[test]
fn forged_segment_after_open_gap_or_zero_gap_fails_scan() {
    let id = [7; 16];
    let mut io = Index::default();
    let mut cursor = scan(&mut io, id, |_, _| {}).unwrap();
    let s1 = segment(0, 1);
    io.segments.insert(1, (s1.bytes, s1.sha256));
    append_segment(&mut io, &mut cursor, &s1).unwrap();
    append_gap(&mut io, &mut cursor, &GapRecord { first_frame: 4, frames: None }).unwrap();

    // Forge a hash-chained Segment record (seq=3) after the open gap directly in storage.
    let prior: [u8; 32] = io.records[&2][io.records[&2].len() - 32..].try_into().unwrap();
    let s2 = segment(4, 2);
    io.segments.insert(2, (s2.bytes, s2.sha256));
    let mut forged = Vec::with_capacity(156);
    forged.extend_from_slice(b"DRI2");
    forged.extend_from_slice(&id);
    forged.extend_from_slice(&3u64.to_le_bytes());
    forged.push(1);
    forged.extend_from_slice(&s2.first_frame.to_le_bytes());
    forged.extend_from_slice(&s2.frames.to_le_bytes());
    forged.extend_from_slice(&s2.sample_rate.to_le_bytes());
    forged.extend_from_slice(&s2.channels.to_le_bytes());
    forged.extend_from_slice(&s2.bytes.to_le_bytes());
    forged.extend_from_slice(&s2.sha256);
    forged.push(REASON_NORMAL);
    forged.extend_from_slice(&prior);
    let digest: [u8; 32] = Sha256::digest(&forged).into();
    forged.extend_from_slice(&digest);
    io.records.insert(3, forged);

    assert_eq!(scan(&mut io, id, |_, _| {}), Err(IndexError::Corrupt));
}

#[test]
fn seal_and_end_reasons_survive_restart_and_invalid_reasons_fail() {
    for reason in [
        REASON_NORMAL,
        REASON_INTERRUPTED,
        REASON_NO_SPACE,
        REASON_CAPTURE_ERROR,
        REASON_WRITE_ERROR,
    ] {
        let id = [10 + reason; 16];
        let mut io = Index::default();
        let mut cursor = scan(&mut io, id, |_, _| {}).unwrap();

        let mut s = segment(0, reason as u64);
        s.reason = reason;
        io.segments.insert(1, (s.bytes, s.sha256));
        append_segment(&mut io, &mut cursor, &s).unwrap();
        append_end(&mut io, &mut cursor, reason).unwrap();

        // Further records after End are rejected.
        assert_eq!(append_end(&mut io, &mut cursor, REASON_NORMAL), Err(IndexError::Invalid));
        assert_eq!(
            append_gap(&mut io, &mut cursor, &GapRecord { first_frame: 4, frames: Some(1) }),
            Err(IndexError::Invalid)
        );

        let mut entries = Vec::new();
        let recovered = scan(&mut io, id, |seq, entry| entries.push((seq, entry.clone()))).unwrap();
        assert_eq!(recovered, cursor);
        assert_eq!(recovered.end_reason(), Some(reason));
        assert_eq!(
            entries,
            vec![
                (1, IndexEntry::Segment(s)),
                (2, IndexEntry::End { reason }),
            ]
        );
    }

    // Invalid reason > 4 is rejected on both segment and end records.
    let id = [99; 16];
    let mut io = Index::default();
    let mut cursor = scan(&mut io, id, |_, _| {}).unwrap();
    let mut bad_seg = segment(0, 1);
    bad_seg.reason = 5;
    io.segments.insert(1, (bad_seg.bytes, bad_seg.sha256));
    assert_eq!(append_segment(&mut io, &mut cursor, &bad_seg), Err(IndexError::Invalid));
    assert_eq!(append_end(&mut io, &mut cursor, 5), Err(IndexError::Invalid));
}
