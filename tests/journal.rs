use daily_record_core::journal::{adopt_orphan, commit, load_latest, Gap, JournalError, JournalIo, Manifest, Segment};

#[derive(Default)]
struct Store { slots: [Option<Vec<u8>>; 2], segments: Vec<(u64,[u8;32])>, tear: bool, lie: bool }
impl JournalIo for Store {
    type Error = ();
    fn read_slot(&mut self, slot: usize) -> Result<Option<Vec<u8>>, ()> { Ok(self.slots[slot].clone()) }
    fn write_slot(&mut self, slot: usize, bytes: &[u8]) -> Result<(), ()> {
        if self.tear { self.slots[slot] = Some(bytes[..bytes.len()/2].to_vec()); return Err(()); }
        if self.lie { self.slots[slot] = Some(bytes[..bytes.len()/2].to_vec()); return Ok(()); }
        self.slots[slot] = Some(bytes.to_vec()); Ok(())
    }
    fn segment(&mut self, number: u32) -> Result<Option<(u64,[u8;32])>, ()> { Ok(self.segments.get(number as usize - 1).copied()) }
}

#[test]
fn detects_corrupted_slot_even_when_backend_claims_success() {
    let mut store = Store { segments: vec![(52, [8;32])], ..Default::default() };
    let first = commit(&mut store, &manifest()).unwrap();
    store.lie = true;
    assert_eq!(commit(&mut store, &manifest()), Err(JournalError::Storage));
    assert_eq!(load_latest(&mut store).unwrap(), Some(first));
}

#[test]
fn empty_session_journal_round_trips() {
    let mut store = Store::default();
    let mut empty = manifest(); empty.frames = 0; empty.segments.clear(); empty.gaps.clear();
    let saved = commit(&mut store, &empty).unwrap();
    assert_eq!(load_latest(&mut store).unwrap(), Some(saved));
}
fn manifest() -> Manifest {
    Manifest { generation: 0, id: [7;16], start_ms: 1, reason: 1, frames: 4,
        gaps: vec![Gap { first: 4, frames: None }],
        segments: vec![Segment { number: 1, first: 0, frames: 4, sample_rate: 16000, channels: 1, bytes: 52, sha256: [8;32] }] }
}
#[test]
fn torn_new_generation_preserves_prior_manifest_and_data() {
    let mut store = Store { segments: vec![(52, [8;32])], ..Default::default() };
    let first = commit(&mut store, &manifest()).unwrap();
    assert_eq!(first.generation, 1);
    store.tear = true;
    assert_eq!(commit(&mut store, &manifest()), Err(JournalError::Storage));
    assert_eq!(load_latest(&mut store).unwrap(), Some(first));
    assert_eq!(store.segments, [(52, [8;32])]);
}
#[test]
fn corrupt_segment_or_invalid_frame_ranges_are_rejected() {
    let mut store = Store { segments: vec![(52, [8;32])], ..Default::default() };
    commit(&mut store, &manifest()).unwrap();
    store.segments[0].1[0] ^= 1;
    assert_eq!(load_latest(&mut store), Err(JournalError::Corrupt));
    let mut bad = manifest(); bad.segments[0].first = 1;
    assert_eq!(commit(&mut Store::default(), &bad), Err(JournalError::Invalid));
}

#[test]
fn orphan_segment_is_adopted_once_after_manifest_commit_interruption() {
    let mut store = Store { segments: vec![(52, [8;32]), (48, [9;32])], ..Default::default() };
    let mut first = manifest(); first.gaps.clear();
    commit(&mut store, &first).unwrap();
    let orphan = Segment { number: 2, first: 4, frames: 2, sample_rate: 16000, channels: 1, bytes: 48, sha256: [9;32] };
    let adopted = adopt_orphan(&mut store, &orphan).unwrap();
    assert_eq!(adopted.frames, 6);
    assert_eq!(adopted.segments.len(), 2);
    assert_eq!(adopt_orphan(&mut store, &orphan).unwrap(), adopted);
}

#[test]
fn known_gap_allows_only_frame_aligned_orphan_adoption() {
    let mut store = Store { segments: vec![(52, [8;32]), (48, [9;32])], ..Default::default() };
    let mut first = manifest();
    first.gaps[0].frames = Some(3);
    commit(&mut store, &first).unwrap();
    let mut orphan = Segment { number: 2, first: 4, frames: 2, sample_rate: 16000, channels: 1, bytes: 48, sha256: [9;32] };
    assert_eq!(adopt_orphan(&mut store, &orphan), Err(JournalError::Invalid));
    orphan.first = 7;
    let adopted = adopt_orphan(&mut store, &orphan).unwrap();
    assert_eq!(adopted.frames, 6);
    assert_eq!(adopted.gaps, first.gaps);
}

#[test]
fn committed_gap_cannot_be_silently_removed() {
    let mut store = Store { segments: vec![(52, [8;32])], ..Default::default() };
    let prior = commit(&mut store, &manifest()).unwrap();
    let mut changed = manifest(); changed.gaps.clear();
    assert_eq!(commit(&mut store, &changed), Err(JournalError::Invalid));
    assert_eq!(load_latest(&mut store).unwrap(), Some(prior));
}
