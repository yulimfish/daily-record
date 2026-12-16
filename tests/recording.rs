use daily_record_core::recording::{BufferedRecorder, Recorder, Error, Sink, DEFAULT_SEGMENT_BUDGET_BYTES};

#[derive(Default)]
struct MemorySink { available: u64, overhead: u64, writes: Vec<Vec<u8>>, max_write: usize, sealed: Vec<Vec<u8>>, zero_write: bool, fail_at: Option<usize>, calls: usize, unknown_capacity: bool }
impl Sink for MemorySink {
    type Error = ();
    fn available(&mut self) -> Result<Option<u64>, ()> { Ok(if self.unknown_capacity { None } else { Some(self.available) }) }
    fn begin(&mut self, _: u32, _: u64) -> Result<(), ()> { self.available -= self.overhead; self.writes.push(Vec::new()); Ok(()) }
    fn append(&mut self, bytes: &[u8]) -> Result<usize, ()> {
        if self.zero_write { return Ok(0); }
        if self.fail_at == Some(self.calls) { return Err(()); }
        self.calls += 1;
        let n = bytes.len().min(self.max_write);
        self.writes.last_mut().unwrap().extend_from_slice(&bytes[..n]);
        self.available -= n as u64;
        Ok(n)
    }
    fn seal(&mut self, _: u32, _: u64, _: u64) -> Result<(), ()> {
        self.sealed.push(self.writes.last().unwrap().clone()); Ok(())
    }
}

#[test]
fn failed_partial_write_keeps_previously_sealed_segment() {
    let sink = MemorySink { available: 100, max_write: 3, fail_at: Some(4), ..Default::default() };
    let mut r = Recorder::new(sink, 4, 2, 8, 2).unwrap();
    assert_eq!(r.accept(0, &[0,1,2,3,4,5,6,7,8,9,10,11,12,13]), Err(Error::Storage));
    assert_eq!(r.persisted_frames(), 4);
    assert_eq!(r.written_frames(), 5);
    let sink = r.into_inner();
    assert_eq!(sink.sealed, vec![vec![0,1,2,3,4,5,6,7]]);
    assert_eq!(sink.writes[1], [8,9,10]);
}

#[test]
fn samples_cross_segments_without_loss_and_stop_drains() {
    let sink = MemorySink { available: 10000, max_write: 3, ..Default::default() };
    let mut recorder = Recorder::new(sink, 4, 2, 16, 2).unwrap();
    let pcm: Vec<u8> = (0..42).collect();
    recorder.accept(0, &pcm).unwrap();
    recorder.stop().unwrap();
    assert_eq!(recorder.persisted_frames(), 21);
    let sink = recorder.into_inner();
    assert_eq!(sink.sealed.iter().map(|v| v.len()).collect::<Vec<_>>(), vec![8,8,8,8,8,2]);
    assert_eq!(sink.sealed.concat(), pcm);
}

#[test]
fn refuses_unknown_or_insufficient_capacity_and_stops_on_zero_write() {
    let sink = MemorySink { available: 100, max_write: 4, unknown_capacity: true, ..Default::default() };
    assert!(matches!(Recorder::new(sink, 4, 2, 16, 2), Err(Error::CapacityUnknown)));
    let sink = MemorySink { available: 17, max_write: 4, ..Default::default() };
    assert!(matches!(Recorder::new(sink, 4, 2, 16, 2), Err(Error::NoSpace)));
    let sink = MemorySink { available: 100, max_write: 4, zero_write: true, ..Default::default() };
    let mut r = Recorder::new(sink, 4, 2, 16, 2).unwrap();
    assert_eq!(r.accept(0, &[1, 2]), Err(Error::WriteZero));
    assert_eq!(r.persisted_frames(), 0);
    assert!(r.accept(0, &[1, 2]).is_err());
}

#[test]
fn capacity_loss_at_boundary_retains_sealed_segment() {
    let sink = MemorySink { available: 18, max_write: 8, ..Default::default() };
    let mut r = Recorder::new(sink, 4, 2, 16, 2).unwrap();
    assert_eq!(r.accept(0, &[0,1,2,3,4,5,6,7,8,9]), Err(Error::NoSpace));
    assert_eq!(r.persisted_frames(), 4);
    assert_eq!(r.into_inner().sealed, vec![vec![0,1,2,3,4,5,6,7]]);
}

#[test]
fn bounded_queue_drains_before_stop_and_rejects_late_frames() {
    let sink = MemorySink { available: 100, max_write: 3, ..Default::default() };
    let recorder = Recorder::new(sink, 4, 2, 8, 2).unwrap();
    let mut buffered = BufferedRecorder::new(recorder, 8).unwrap();
    buffered.push(0, &[1,2,3,4]).unwrap();
    buffered.push(2, &[5,6,7,8]).unwrap();
    buffered.stop().unwrap();
    assert_eq!(buffered.push(4, &[9,10]), Err(Error::Closed));
    assert_eq!(buffered.stop(), Ok(()));
    let sink = buffered.into_inner().into_inner();
    assert_eq!(sink.sealed.concat(), [1,2,3,4,5,6,7,8]);
}

#[test]
fn buffered_capacity_failure_seals_prefix_and_keeps_original_error() {
    for explicit_drain in [false, true] {
        let sink = MemorySink { available: 12, overhead: 4, max_write: 8, ..Default::default() };
        let recorder = Recorder::new(sink, 4, 2, 8, 4).unwrap();
        let mut buffered = BufferedRecorder::new(recorder, 8).unwrap();
        buffered.push(0, &[1, 2, 3, 4]).unwrap();
        buffered.drain().unwrap();
        buffered.push(2, &[5, 6]).unwrap();
        if explicit_drain { assert_eq!(buffered.drain(), Err(Error::NoSpace)); }
        assert_eq!(buffered.stop(), Err(Error::NoSpace));
        assert_eq!(buffered.stop(), Err(Error::NoSpace));
        assert_eq!(buffered.into_inner().into_inner().sealed, [vec![1, 2, 3, 4]]);
    }
}

#[test]
fn overflow_stops_new_frames_but_drains_accepted_data() {
    let sink = MemorySink { available: 100, max_write: 8, ..Default::default() };
    let recorder = Recorder::new(sink, 4, 2, 8, 2).unwrap();
    let mut buffered = BufferedRecorder::new(recorder, 4).unwrap();
    buffered.push(0, &[1,2,3,4]).unwrap();
    assert_eq!(buffered.push(2, &[5,6]), Err(Error::QueueFull));
    assert_eq!(buffered.push(2, &[5,6]), Err(Error::Closed));
    assert_eq!(buffered.stop(), Err(Error::QueueFull));
    assert_eq!(buffered.stop(), Err(Error::QueueFull));
    assert_eq!(buffered.into_inner().into_inner().sealed.concat(), [1,2,3,4]);
}

#[test]
fn rejects_discontinuity_without_silence_or_duplicate_frames() {
    let sink = MemorySink { available: 100, max_write: 4, ..Default::default() };
    let mut r = Recorder::new(sink, 4, 2, 16, 2).unwrap();
    r.accept(0, &[1, 2]).unwrap();
    assert_eq!(r.accept(2, &[3, 4]), Err(Error::Discontinuity));
    assert_eq!(r.written_frames(), 1);
    assert_eq!(r.persisted_frames(), 0);
    r.stop().unwrap();
    assert_eq!(r.into_inner().sealed, [vec![1, 2]]);
}

#[test]
fn sixteen_minutes_of_synthetic_pcm_use_configurable_small_segments() {
    let total_frames = 16u64 * 60 * 16_000;
    let sink = MemorySink { available: 100_000_000, max_write: 8191, ..Default::default() };
    let mut r = Recorder::with_byte_budget(sink, DEFAULT_SEGMENT_BUDGET_BYTES, 2, 44, 1024).unwrap();
    let mut first = 0u64;
    while first < total_frames {
        let count = (total_frames - first).min(4096);
        let mut bytes = Vec::with_capacity(count as usize * 2);
        for i in first..first + count { bytes.extend_from_slice(&(i as u16).to_le_bytes()); }
        r.accept(first, &bytes).unwrap();
        first += count;
    }
    r.stop().unwrap();
    assert_eq!(r.persisted_frames(), total_frames);
    let sink = r.into_inner();
    assert_eq!(sink.sealed.len(), 118);
    assert!(sink.sealed[..117].iter().all(|s| s.len() == 262_100));
    assert_eq!(sink.sealed[117].len(), 54_300);
    let mut index = 0u64;
    for segment in sink.sealed {
        for sample in segment.chunks_exact(2) {
            assert_eq!(u16::from_le_bytes([sample[0], sample[1]]), index as u16);
            index += 1;
        }
    }
    assert_eq!(index, total_frames);
}

#[test]
fn byte_budget_rounds_down_to_frame_and_reserves_container_overhead() {
    let sink = MemorySink { available: 13, max_write: 8, ..Default::default() };
    assert!(matches!(Recorder::with_byte_budget(sink, 13, 2, 6, 2), Err(Error::NoSpace)));
    let sink = MemorySink { available: 100, max_write: 8, ..Default::default() };
    let mut r = Recorder::with_byte_budget(sink, 13, 2, 6, 2).unwrap();
    r.accept(0, &[0,1,2,3,4,5,6,7]).unwrap();
    r.stop().unwrap();
    assert_eq!(r.into_inner().sealed.iter().map(Vec::len).collect::<Vec<_>>(), vec![6,2]);
}

#[test]
fn long_session_can_accumulate_thousands_of_sealed_segments() {
    let sink = MemorySink { available: 200_000, max_write: 32, ..Default::default() };
    let mut r = Recorder::with_byte_budget(sink, 16, 2, 0, 2).unwrap();
    for i in 0..5000u64 { r.accept(i * 8, &[i as u8; 16]).unwrap(); }
    r.stop().unwrap();
    assert_eq!(r.persisted_frames(), 40_000);
    let sink = r.into_inner();
    assert_eq!(sink.sealed.len(), 5000);
    for (i, bytes) in sink.sealed.iter().enumerate() { assert_eq!(bytes, &[i as u8; 16]); }
}

#[test]
fn no_space_mid_segment_allows_stop_to_seal_accepted_frames() {
    // segment_frames = 4 (8 B), reserve = 4 B -> needs 12 B to begin segment 1.
    // Simulate external/metadata space drop (4 B) after segment 1 begins so available drops to 8 B.
    // Writing 4 B (2 frames) leaves 4 B, which is < 2 + 4 B for the next frame -> NoSpace mid-segment.
    let mut sink = MemorySink { available: 12, max_write: 4, ..Default::default() };
    let mut r = Recorder::new(sink, 4, 2, 8, 4).unwrap();
    r.accept(0, &[1, 2, 3, 4]).unwrap();
    // Simulate external space consumption? Instead use a wrapper sink that deducts 4 B in begin().
    drop(r);
    struct MetaDropSink(MemorySink);
    impl Sink for MetaDropSink {
        type Error = ();
        fn available(&mut self) -> Result<Option<u64>, ()> { self.0.available() }
        fn begin(&mut self, seg: u32, first: u64) -> Result<(), ()> {
            self.0.available = self.0.available.saturating_sub(4);
            self.0.begin(seg, first)
        }
        fn append(&mut self, bytes: &[u8]) -> Result<usize, ()> { self.0.append(bytes) }
        fn seal(&mut self, seg: u32, first: u64, frames: u64) -> Result<(), ()> { self.0.seal(seg, first, frames) }
    }
    sink = MemorySink { available: 12, max_write: 4, ..Default::default() };
    let mut r = Recorder::new(MetaDropSink(sink), 4, 2, 8, 4).unwrap();
    r.accept(0, &[1, 2, 3, 4]).unwrap();
    assert_eq!(r.written_frames(), 2);
    assert_eq!(r.persisted_frames(), 0);
    assert_eq!(r.accept(2, &[5, 6, 7, 8]), Err(Error::NoSpace));
    assert_eq!(r.accept(2, &[5, 6]), Err(Error::Closed));
    r.stop().unwrap();
    assert_eq!(r.persisted_frames(), 2);
    assert_eq!(r.into_inner().0.sealed, vec![vec![1, 2, 3, 4]]);
}

#[test]
fn storage_error_mid_segment_still_fails_closed_on_stop() {
    let sink = MemorySink { available: 100, max_write: 4, fail_at: Some(1), ..Default::default() };
    let mut r = Recorder::new(sink, 4, 2, 8, 2).unwrap();
    r.accept(0, &[1, 2, 3, 4]).unwrap();
    assert_eq!(r.accept(2, &[5, 6, 7, 8]), Err(Error::Storage));
    assert_eq!(r.stop(), Err(Error::Closed));
    assert_eq!(r.persisted_frames(), 0);
    assert!(r.into_inner().sealed.is_empty());
}

#[test]
fn seal_current_segment_allows_resume_into_next_segment() {
    let sink = MemorySink { available: 100, max_write: 4, ..Default::default() };
    let mut r = Recorder::new(sink, 4, 2, 8, 2).unwrap();
    r.accept(0, &[1, 2, 3, 4]).unwrap();
    assert_eq!(r.written_frames(), 2);
    r.seal_current_segment().unwrap();
    assert_eq!(r.persisted_frames(), 2);
    // Calling seal_current_segment when no frames are buffered is a no-op.
    r.seal_current_segment().unwrap();

    // Resuming writes opens segment 2 at first_frame = 2 and continues seamlessly.
    r.accept(2, &[5, 6, 7, 8, 9, 10]).unwrap();
    assert_eq!(r.written_frames(), 5);
    r.stop().unwrap();
    assert_eq!(r.persisted_frames(), 5);
    assert_eq!(r.into_inner().sealed, vec![vec![1, 2, 3, 4], vec![5, 6, 7, 8, 9, 10]]);
}
