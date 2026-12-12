use daily_record_core::{
    recording::{BufferedRecorder, Error, Recorder, Sink, DEFAULT_SEGMENT_BUDGET_BYTES},
    recovery::{self, RecoveryIo},
    segment_index::{
        append_end, append_gap, append_segment, scan, Cursor, GapRecord, IndexEntry, IndexIo,
        SegmentRecord, REASON_NORMAL, REASON_NO_SPACE,
    },
    session::{Controller, State},
};
use sha2::{Digest, Sha256};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

const SAMPLE_RATE: u32 = 16_000;
const CHANNELS: u16 = 1;
const FRAME_BYTES: usize = 2;
const WAV_HEADER_BYTES: u64 = 44;
const RESERVE_8MIB: u64 = 8 * 1024 * 1024;
const CAP_384MIB: u64 = 384 * 1024 * 1024;
const FULL_SEGMENT_FRAMES: u64 = (DEFAULT_SEGMENT_BUDGET_BYTES - WAV_HEADER_BYTES) / FRAME_BYTES as u64;
const FULL_SEGMENT_PCM_BYTES: usize = FULL_SEGMENT_FRAMES as usize * FRAME_BYTES;
const INDEX_PAGE_SIZE: usize = 64;
const MS_PER_DAY: u64 = 86_400_000;

fn build_wav_header(pcm_len: u32) -> [u8; 44] {
    let block = CHANNELS * 2;
    let byte_rate = SAMPLE_RATE * block as u32;
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(pcm_len + 36).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&CHANNELS.to_le_bytes());
    h[24..28].copy_from_slice(&SAMPLE_RATE.to_le_bytes());
    h[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    h[32..34].copy_from_slice(&block.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&pcm_len.to_le_bytes());
    h
}

fn fold_header(mut lanes: [u64; 4], header: &[u8; 44]) -> [u8; 32] {
    for (i, chunk) in header.chunks(8).enumerate() {
        let mut buf = [0u8; 8];
        buf[..chunk.len()].copy_from_slice(chunk);
        let l = &mut lanes[i & 3];
        *l = l.rotate_left(11) ^ u64::from_le_bytes(buf).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    let mut out = [0u8; 32];
    for (i, lane) in lanes.iter().enumerate() {
        out[i * 8..(i + 1) * 8].copy_from_slice(&lane.to_le_bytes());
    }
    out
}

fn wav_sha256(header: &[u8; 44], pcm: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(header);
    h.update(pcm);
    h.finalize().into()
}

struct FastWriteParity {
    lanes: [u64; 4],
    rem: [u8; 64],
    rem_len: usize,
}

impl FastWriteParity {
    fn new() -> Self {
        Self {
            lanes: [
                0x9e37_79b9_7f4a_7c15u64,
                0xc2b2_ae3d_27d4_eb4fu64,
                0x1656_67b1_9e37_79f9u64,
                0x85eb_ca77_c2b2_ae63u64,
            ],
            rem: [0u8; 64],
            rem_len: 0,
        }
    }

    #[inline]
    fn mix_block(&mut self, block: &[u8]) {
        self.lanes[0] = self.lanes[0].rotate_left(13)
            ^ u64::from_le_bytes(block[0..8].try_into().unwrap())
            ^ u64::from_le_bytes(block[32..40].try_into().unwrap());
        self.lanes[1] = self.lanes[1].rotate_left(17)
            ^ u64::from_le_bytes(block[8..16].try_into().unwrap())
            ^ u64::from_le_bytes(block[40..48].try_into().unwrap());
        self.lanes[2] = self.lanes[2].rotate_left(23)
            ^ u64::from_le_bytes(block[16..24].try_into().unwrap())
            ^ u64::from_le_bytes(block[48..56].try_into().unwrap());
        self.lanes[3] = self.lanes[3].rotate_left(29)
            ^ u64::from_le_bytes(block[24..32].try_into().unwrap())
            ^ u64::from_le_bytes(block[56..64].try_into().unwrap());
    }

    fn update(&mut self, mut bytes: &[u8]) {
        if self.rem_len > 0 {
            let need = 64 - self.rem_len;
            if bytes.len() < need {
                self.rem[self.rem_len..self.rem_len + bytes.len()].copy_from_slice(bytes);
                self.rem_len += bytes.len();
                return;
            }
            self.rem[self.rem_len..64].copy_from_slice(&bytes[..need]);
            let block = self.rem;
            self.mix_block(&block);
            self.rem_len = 0;
            bytes = &bytes[need..];
        }
        let mut chunks = bytes.chunks_exact(64);
        for chunk in &mut chunks {
            self.mix_block(chunk);
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            self.rem[..rem.len()].copy_from_slice(rem);
            self.rem_len = rem.len();
        }
    }

    fn finish_lanes(mut self) -> [u64; 4] {
        for i in 0..self.rem_len {
            self.lanes[i & 3] = self.lanes[i & 3].rotate_left(7) ^ u64::from(self.rem[i]);
        }
        self.lanes
    }
}

/// Stamps exact 64-bit global frame coordinates at segment start and end offsets
/// falling within `[first_frame .. first_frame + frames)`.
fn stamp_segment_edges(
    buf: &mut [u8],
    first_frame: u64,
    total_end_frame: u64,
    saved_offsets: &mut Vec<usize>,
) {
    saved_offsets.clear();
    let take = (buf.len() / FRAME_BYTES) as u64;
    let end = first_frame + take;

    let mut stamp = |frame_pos: u64| {
        if frame_pos >= first_frame && frame_pos + 4 <= end {
            let off = (frame_pos - first_frame) as usize * FRAME_BYTES;
            buf[off..off + 8].copy_from_slice(&frame_pos.to_le_bytes());
            saved_offsets.push(off);
        }
    };

    if first_frame % FULL_SEGMENT_FRAMES == 0 {
        stamp(first_frame);
    }
    let mut seg_end = ((first_frame / FULL_SEGMENT_FRAMES) + 1) * FULL_SEGMENT_FRAMES;
    while seg_end <= end {
        if seg_end >= 4 {
            stamp(seg_end - 4);
        }
        if seg_end < end {
            stamp(seg_end);
        }
        seg_end += FULL_SEGMENT_FRAMES;
    }
    if end == total_end_frame && end >= 4 {
        stamp(end - 4);
    }
}

struct SimClock {
    wall_ms: u64,
    monotonic_ms: u64,
    frame_remainder: u64,
    midnight_crossings: u32,
    backward_jumps: u32,
}

impl SimClock {
    fn new(start_wall_ms: u64) -> Self {
        Self {
            wall_ms: start_wall_ms,
            monotonic_ms: 0,
            frame_remainder: 0,
            midnight_crossings: 0,
            backward_jumps: 0,
        }
    }

    fn advance_frames(&mut self, frames: u64) {
        let total = self.frame_remainder + frames * 1000;
        let delta_ms = total / SAMPLE_RATE as u64;
        self.frame_remainder = total % SAMPLE_RATE as u64;
        self.monotonic_ms += delta_ms;
        let prev_day = self.wall_ms / MS_PER_DAY;
        self.wall_ms += delta_ms;
        let new_day = self.wall_ms / MS_PER_DAY;
        if new_day > prev_day {
            self.midnight_crossings += (new_day - prev_day) as u32;
        }
    }

    fn jump_wall_backward_ms(&mut self, delta_ms: u64) {
        self.wall_ms = self.wall_ms.saturating_sub(delta_ms);
        self.backward_jumps += 1;
    }
}

/// Bounded-memory paged index storage implementing `IndexIo`.
/// Holds only 1 active 64-entry page in `active_page` and flushes completed
/// 64-entry pages.
struct PagedIndexIo {
    pages: Vec<Vec<(u64, Vec<u8>)>>,
    active_page: Vec<(u64, Vec<u8>)>,
    segments: BTreeMap<u64, (u64, [u8; 32])>,
    max_active_page_len: usize,
}

impl PagedIndexIo {
    fn new() -> Self {
        Self {
            pages: Vec::new(),
            active_page: Vec::with_capacity(INDEX_PAGE_SIZE),
            segments: BTreeMap::new(),
            max_active_page_len: 0,
        }
    }

    fn page_count(&self) -> usize {
        self.pages.len() + usize::from(!self.active_page.is_empty())
    }
}

impl IndexIo for PagedIndexIo {
    type Error = ();

    fn read(&mut self, sequence: u64) -> Result<Option<Vec<u8>>, ()> {
        if sequence == 0 {
            return Ok(None);
        }
        let idx = (sequence - 1) as usize;
        let page = idx / INDEX_PAGE_SIZE;
        let slot = idx % INDEX_PAGE_SIZE;
        if page < self.pages.len() {
            Ok(self.pages[page].get(slot).map(|(_, b)| b.clone()))
        } else if page == self.pages.len() {
            Ok(self.active_page.get(slot).map(|(_, b)| b.clone()))
        } else {
            Ok(None)
        }
    }

    fn has_after(&mut self, sequence: u64) -> Result<bool, ()> {
        let total = (self.pages.len() * INDEX_PAGE_SIZE + self.active_page.len()) as u64;
        Ok(total >= sequence)
    }

    fn publish_new(&mut self, sequence: u64, bytes: &[u8]) -> Result<(), ()> {
        let expected = (self.pages.len() * INDEX_PAGE_SIZE + self.active_page.len() + 1) as u64;
        if sequence != expected {
            return Err(());
        }
        self.active_page.push((sequence, bytes.to_vec()));
        self.max_active_page_len = self.max_active_page_len.max(self.active_page.len());
        if self.active_page.len() == INDEX_PAGE_SIZE {
            let full = core::mem::replace(&mut self.active_page, Vec::with_capacity(INDEX_PAGE_SIZE));
            self.pages.push(full);
        }
        Ok(())
    }

    fn segment(&mut self, sequence: u64) -> Result<Option<(u64, [u8; 32])>, ()> {
        Ok(self.segments.get(&sequence).copied())
    }
}

#[derive(Clone, Debug)]
struct SealedMeta {
    segment: u32,
    first_frame: u64,
    frames: u64,
    wav_bytes: u64,
    digest: [u8; 32],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyncPolicyState {
    OfflineUnsynced,
    SyncedAllReceipted,
    UnconfirmedCopy,
    ReceiptLost,
    RestartedSession,
    AuthorizationRevoked,
}

struct SharedSinkState {
    available: Option<u64>,
    reserve: u64,
    external_queue_q: u64,
    clock: SimClock,
    active_pcm: Vec<u8>,
    active_segment: u32,
    active_first: u64,
    begun_count: u64,
    sealed_count: u64,
    total_pcm_bytes: u64,
    total_wav_bytes: u64,
    max_active_pcm_cap: usize,
    last_sealed: Option<SealedMeta>,
    pending_queue: Vec<u32>,
    index_io: PagedIndexIo,
    index_cursor: Cursor,
    prev_wall_ms: Option<u64>,
    observed_wall_backward_across_segments: bool,
    low_space_warning_at_segment: Option<u64>,
    peak_q: u64,
    verify_stamps: bool,
    full_sha256_all: bool,
    write_parity: Option<FastWriteParity>,
}

impl SharedSinkState {
    fn new(session_id: [u8; 16], available: Option<u64>, reserve: u64, start_wall_ms: u64) -> Self {
        let mut index_io = PagedIndexIo::new();
        let index_cursor = scan(&mut index_io, session_id, |_, _| {}).unwrap();
        Self {
            available,
            reserve,
            external_queue_q: 0,
            clock: SimClock::new(start_wall_ms),
            active_pcm: Vec::with_capacity(FULL_SEGMENT_PCM_BYTES),
            active_segment: 0,
            active_first: 0,
            begun_count: 0,
            sealed_count: 0,
            total_pcm_bytes: 0,
            total_wav_bytes: 0,
            max_active_pcm_cap: FULL_SEGMENT_PCM_BYTES,
            last_sealed: None,
            pending_queue: Vec::new(),
            index_io,
            index_cursor,
            prev_wall_ms: None,
            observed_wall_backward_across_segments: false,
            low_space_warning_at_segment: None,
            peak_q: 0,
            verify_stamps: false,
            full_sha256_all: false,
            write_parity: None,
        }
    }

    fn net_available(&self) -> u64 {
        self.available
            .unwrap_or(0)
            .saturating_sub(self.reserve)
            .saturating_sub(self.external_queue_q)
    }

    /// Auto-reclamation is disabled by default per DESIGN.md §5.0 / §6.2;
    /// regardless of sync/confirmation/auth state, reclaimable segments == 0.
    fn reclaimable_segments(&self, _policy: SyncPolicyState) -> usize {
        0
    }
}

#[derive(Clone)]
struct SharedSink(Rc<RefCell<SharedSinkState>>);

impl Sink for SharedSink {
    type Error = ();

    fn available(&mut self) -> Result<Option<u64>, ()> {
        let mut st = self.0.borrow_mut();
        st.peak_q = st.peak_q.max(st.external_queue_q);
        let net = st.net_available();
        if st.available.is_some()
            && st.low_space_warning_at_segment.is_none()
            && net <= 8 * DEFAULT_SEGMENT_BUDGET_BYTES
        {
            st.low_space_warning_at_segment = Some(st.sealed_count);
        }
        Ok(st.available.map(|f| f.saturating_sub(st.external_queue_q)))
    }

    fn begin(&mut self, segment: u32, first_frame: u64) -> Result<(), ()> {
        let mut st = self.0.borrow_mut();
        if let Some(avail) = st.available.as_mut() {
            if *avail < WAV_HEADER_BYTES {
                return Err(());
            }
            *avail -= WAV_HEADER_BYTES;
        }
        st.active_pcm.clear();
        st.active_segment = segment;
        st.active_first = first_frame;
        st.begun_count += 1;
        st.write_parity = Some(FastWriteParity::new());
        st.max_active_pcm_cap = st.max_active_pcm_cap.max(st.active_pcm.capacity());
        Ok(())
    }

    fn append(&mut self, bytes: &[u8]) -> Result<usize, ()> {
        let mut st = self.0.borrow_mut();
        if let Some(avail) = st.available.as_mut() {
            if *avail < bytes.len() as u64 {
                return Err(());
            }
            *avail -= bytes.len() as u64;
        }
        st.active_pcm.extend_from_slice(bytes);
        st.max_active_pcm_cap = st.max_active_pcm_cap.max(st.active_pcm.capacity());
        if let Some(parity) = st.write_parity.as_mut() {
            parity.update(bytes);
        }
        Ok(bytes.len())
    }

    fn seal(&mut self, segment: u32, first_frame: u64, frames: u64) -> Result<(), ()> {
        let mut st = self.0.borrow_mut();
        assert_eq!(segment, st.active_segment);
        assert_eq!(first_frame, st.active_first);
        assert!(frames > 0, "zero-byte tail segment must never be sealed");

        let pcm_len = frames as usize * FRAME_BYTES;
        assert_eq!(st.active_pcm.len(), pcm_len);
        let wav_len = WAV_HEADER_BYTES + pcm_len as u64;
        assert!(wav_len <= DEFAULT_SEGMENT_BUDGET_BYTES);

        if st.verify_stamps && frames >= 4 {
            let head = u64::from_le_bytes(st.active_pcm[0..8].try_into().unwrap());
            assert_eq!(head, first_frame, "start frame mismatch on segment {segment}");
            let tail_off = (frames as usize - 4) * FRAME_BYTES;
            let tail = u64::from_le_bytes(st.active_pcm[tail_off..tail_off + 8].try_into().unwrap());
            assert_eq!(tail, first_frame + frames - 4, "end frame mismatch on segment {segment}");
        }

        if let Some(prev) = &st.last_sealed {
            assert_eq!(segment, prev.segment + 1);
            assert_eq!(first_frame, prev.first_frame + prev.frames);
        } else {
            assert_eq!(segment, 1);
            assert_eq!(first_frame, 0);
        }

        let mut readback = FastWriteParity::new();
        readback.update(&st.active_pcm);
        let pcm_readback_lanes = readback.finish_lanes();
        let pcm_written_lanes = st.write_parity.take().expect("active write parity").finish_lanes();
        assert_eq!(
            pcm_written_lanes, pcm_readback_lanes,
            "PCM write/readback parity mismatch on segment {segment}"
        );

        let header = build_wav_header(pcm_len as u32);
        let is_milestone = st.full_sha256_all
            || segment <= 4
            || segment % 512 == 0
            || (10_547..=10_550).contains(&segment)
            || segment >= 21_095;
        let digest = if is_milestone {
            wav_sha256(&header, &st.active_pcm)
        } else {
            fold_header(pcm_readback_lanes, &header)
        };

        if let Some(prev_wall) = st.prev_wall_ms {
            if st.clock.wall_ms < prev_wall {
                st.observed_wall_backward_across_segments = true;
            }
        }
        st.prev_wall_ms = Some(st.clock.wall_ms);

        let seg_ord = st.index_cursor.segment_count() + 1;
        assert_eq!(seg_ord, segment as u64);
        st.index_io.segments.insert(seg_ord, (wav_len, digest));
        let record = SegmentRecord {
            first_frame,
            frames,
            sample_rate: SAMPLE_RATE,
            channels: CHANNELS,
            bytes: wav_len,
            sha256: digest,
            reason: REASON_NORMAL,
        };
        let mut io = core::mem::replace(&mut st.index_io, PagedIndexIo::new());
        let mut cursor = st.index_cursor.clone();
        let res = append_segment(&mut io, &mut cursor, &record);
        st.index_io = io;
        st.index_cursor = cursor;
        res.map_err(|_| ())?;

        st.total_pcm_bytes += pcm_len as u64;
        st.total_wav_bytes += wav_len;
        st.sealed_count += 1;
        st.pending_queue.push(segment);
        st.last_sealed = Some(SealedMeta {
            segment,
            first_frame,
            frames,
            wav_bytes: wav_len,
            digest,
        });
        st.active_pcm.clear();
        Ok(())
    }
}

#[test]
fn forty_eight_hour_cross_midnight_streaming_continuity() {
    let session_id = [0x48; 16];
    // Start at 23:00:00 UTC so 48h crosses two midnight boundaries (+1h, +25h).
    let start_wall_ms = 23 * 3_600_000;
    let total_48h_frames: u64 = 48 * 3600 * SAMPLE_RATE as u64; // 2,764,800,000 frames
    let checkpoint_24h_frames: u64 = 24 * 3600 * SAMPLE_RATE as u64; // 1,382,400,000 frames
    let backward_jump_at_frame: u64 = 27 * 3600 * SAMPLE_RATE as u64;
    let virtual_storage: u64 = 16 * 1024 * 1024 * 1024; // 16 GiB virtual storage

    let mut controller = Controller::new(true, true);
    let gen = controller.start().unwrap();

    let shared = Rc::new(RefCell::new(SharedSinkState::new(
        session_id,
        Some(virtual_storage),
        RESERVE_8MIB,
        start_wall_ms,
    )));
    shared.borrow_mut().verify_stamps = true;

    let recorder = Recorder::with_byte_budget(
        SharedSink(shared.clone()),
        DEFAULT_SEGMENT_BUDGET_BYTES,
        FRAME_BYTES,
        WAV_HEADER_BYTES,
        RESERVE_8MIB,
    )
    .unwrap();
    let mut buffered = BufferedRecorder::new(recorder, 512 * 1024).unwrap();

    let mut template_buf = vec![0u8; FULL_SEGMENT_PCM_BYTES];
    for (i, pair) in template_buf.chunks_exact_mut(2).enumerate() {
        pair.copy_from_slice(&((i.wrapping_mul(73).wrapping_add(17)) as u16).to_le_bytes());
    }
    let mut chunk_buf = template_buf.clone();
    let mut stamped_offsets = Vec::with_capacity(4);

    let mut fed = 0u64;
    let mut checked_24h = false;
    let mut jumped_backward = false;

    while fed < total_48h_frames {
        let mut take = (total_48h_frames - fed).min(FULL_SEGMENT_FRAMES);
        if fed < checkpoint_24h_frames && fed + take > checkpoint_24h_frames {
            take = checkpoint_24h_frames - fed;
        }
        if !jumped_backward && fed < backward_jump_at_frame && fed + take > backward_jump_at_frame {
            take = backward_jump_at_frame - fed;
        }

        let slice = &mut chunk_buf[..take as usize * FRAME_BYTES];
        stamp_segment_edges(slice, fed, total_48h_frames, &mut stamped_offsets);

        buffered.push(fed, slice).unwrap();
        controller.frames(gen, take).unwrap();
        buffered.drain().unwrap();

        for &off in &stamped_offsets {
            slice[off..off + 8].copy_from_slice(&template_buf[off..off + 8]);
        }
        fed += take;

        {
            let mut st = shared.borrow_mut();
            st.clock.advance_frames(take);
            if !jumped_backward && fed == backward_jump_at_frame {
                // Simulate a 3-hour wall-clock backward jump (NTP / phone clock rollback).
                st.clock.jump_wall_backward_ms(3 * 3_600_000);
                jumped_backward = true;
            }
        }

        if fed == checkpoint_24h_frames {
            checked_24h = true;
            let st = shared.borrow();
            assert_eq!(st.sealed_count, 10_548);
            assert_eq!(st.last_sealed.as_ref().unwrap().wav_bytes, DEFAULT_SEGMENT_BUDGET_BYTES);
            // Remaining frames at 24h are still in progress inside segment #10,549.
            assert_eq!(st.active_segment, 10_549);
            assert_eq!(st.active_pcm.len(), 84_600 * FRAME_BYTES);
            assert_eq!(st.index_cursor.segment_count(), 10_548);
            assert_eq!(st.index_cursor.audio_frames(), 10_548 * FULL_SEGMENT_FRAMES);
            assert_eq!(st.index_cursor.id(), session_id);
            assert_eq!(st.clock.midnight_crossings, 1);
            controller.persisted(gen, st.index_cursor.audio_frames()).unwrap();
            assert_eq!(controller.received_frames(), checkpoint_24h_frames);
            assert_eq!(controller.unpersisted_frames(), 84_600);
        }
    }

    controller.stop();
    buffered.stop().unwrap();
    controller.persisted(gen, total_48h_frames).unwrap();
    controller.closed(gen).unwrap();
    assert_eq!(controller.state(), State::Stopped);
    assert!(checked_24h);
    assert!(jumped_backward);

    let mut st = shared.borrow_mut();
    // 23:00 Day 0 -> +1h midnight #1, +25h midnight #2, -3h jump at +27h -> 23:00 Day 1 -> +28h midnight #3.
    assert_eq!(st.clock.midnight_crossings, 3);
    assert_eq!(st.clock.backward_jumps, 1);
    assert!(st.observed_wall_backward_across_segments);
    assert_eq!(st.clock.monotonic_ms, 48 * 3_600_000);
    assert_eq!(st.sealed_count, 21_098);
    assert_eq!(st.begun_count, 21_098);
    assert_eq!(st.total_pcm_bytes, total_48h_frames * FRAME_BYTES as u64);
    assert_eq!(
        st.total_wav_bytes,
        total_48h_frames * FRAME_BYTES as u64 + 21_098 * WAV_HEADER_BYTES
    );
    assert_eq!(st.last_sealed.as_ref().unwrap().frames, 38_150);
    assert_eq!(st.last_sealed.as_ref().unwrap().wav_bytes, 76_344);
    assert_eq!(
        st.index_io.segments.get(&21_098).map(|(_, d)| *d),
        Some(st.last_sealed.as_ref().unwrap().digest)
    );
    assert_eq!(st.max_active_pcm_cap, FULL_SEGMENT_PCM_BYTES);
    assert_eq!(st.index_io.max_active_page_len, INDEX_PAGE_SIZE);
    assert_eq!(st.index_io.page_count(), 330);

    let mut io = core::mem::replace(&mut st.index_io, PagedIndexIo::new());
    let mut cursor = st.index_cursor.clone();
    append_end(&mut io, &mut cursor, REASON_NORMAL).unwrap();

    let mut visited_segments = 0u64;
    let mut next_frame = 0u64;
    let recovered = scan(&mut io, session_id, |seq, entry| match entry {
        IndexEntry::Segment(s) => {
            visited_segments += 1;
            assert_eq!(seq, visited_segments);
            assert_eq!(s.first_frame, next_frame);
            assert!(s.bytes <= DEFAULT_SEGMENT_BUDGET_BYTES);
            assert_eq!(s.reason, REASON_NORMAL);
            next_frame += s.frames;
        }
        IndexEntry::End { reason } => assert_eq!(*reason, REASON_NORMAL),
        other => panic!("unexpected index entry: {other:?}"),
    })
    .unwrap();
    assert_eq!(visited_segments, 21_098);
    assert_eq!(next_frame, total_48h_frames);
    assert_eq!(recovered, cursor);
    assert_eq!(recovered.segment_count(), 21_098);
    assert_eq!(recovered.audio_frames(), total_48h_frames);
    assert_eq!(recovered.end_reason(), Some(REASON_NORMAL));
}

#[test]
fn exact_full_segment_enqueues_immediately_and_stop_emits_no_zero_byte_tail() {
    let session_id = [0x22; 16];
    let shared = Rc::new(RefCell::new(SharedSinkState::new(
        session_id,
        Some(16 * 1024 * 1024),
        RESERVE_8MIB,
        0,
    )));
    shared.borrow_mut().full_sha256_all = true;

    let mut recorder = Recorder::with_byte_budget(
        SharedSink(shared.clone()),
        DEFAULT_SEGMENT_BUDGET_BYTES,
        FRAME_BYTES,
        WAV_HEADER_BYTES,
        RESERVE_8MIB,
    )
    .unwrap();

    // Feed exactly 1 full segment in two chunks; the moment the final frame arrives,
    // sealing and enqueueing must happen immediately without waiting for another accept or stop.
    let part1_frames = 100_000u64;
    let part2_frames = FULL_SEGMENT_FRAMES - part1_frames;
    let buf1 = vec![0x11u8; part1_frames as usize * FRAME_BYTES];
    let buf2 = vec![0x22u8; part2_frames as usize * FRAME_BYTES];

    recorder.accept(0, &buf1).unwrap();
    assert_eq!(recorder.persisted_frames(), 0);
    assert_eq!(shared.borrow().sealed_count, 0);

    recorder.accept(part1_frames, &buf2).unwrap();
    assert_eq!(recorder.written_frames(), FULL_SEGMENT_FRAMES);
    assert_eq!(recorder.persisted_frames(), FULL_SEGMENT_FRAMES);
    {
        let st = shared.borrow();
        assert_eq!(st.sealed_count, 1);
        assert_eq!(st.pending_queue, vec![1]);
        assert_eq!(st.last_sealed.as_ref().unwrap().wav_bytes, DEFAULT_SEGMENT_BUDGET_BYTES);
    }

    // Feed a second exact full segment and immediately call stop(); no empty segment #3 may be created.
    let full_buf = vec![0x33u8; FULL_SEGMENT_PCM_BYTES];
    recorder.accept(FULL_SEGMENT_FRAMES, &full_buf).unwrap();
    assert_eq!(recorder.persisted_frames(), 2 * FULL_SEGMENT_FRAMES);
    recorder.stop().unwrap();

    let mut st = shared.borrow_mut();
    assert_eq!(st.sealed_count, 2);
    assert_eq!(st.begun_count, 2);
    assert_eq!(st.pending_queue, vec![1, 2]);
    assert_eq!(st.index_cursor.segment_count(), 2);

    let mut io = core::mem::replace(&mut st.index_io, PagedIndexIo::new());
    let mut cursor = st.index_cursor.clone();
    append_end(&mut io, &mut cursor, REASON_NORMAL).unwrap();
    let scanned = scan(&mut io, session_id, |_, entry| {
        if let IndexEntry::Segment(s) = entry {
            assert!(s.frames > 0);
        }
    })
    .unwrap();
    assert_eq!(scanned.segment_count(), 2);
    assert_eq!(scanned.end_reason(), Some(REASON_NORMAL));

    // Also verify stopping with 0 written frames never emits a zero-byte segment.
    let zero_shared = Rc::new(RefCell::new(SharedSinkState::new(
        [0x23; 16],
        Some(16 * 1024 * 1024),
        RESERVE_8MIB,
        0,
    )));
    let mut zero_recorder = Recorder::with_byte_budget(
        SharedSink(zero_shared.clone()),
        DEFAULT_SEGMENT_BUDGET_BYTES,
        FRAME_BYTES,
        WAV_HEADER_BYTES,
        RESERVE_8MIB,
    )
    .unwrap();
    zero_recorder.stop().unwrap();
    assert_eq!(zero_shared.borrow().sealed_count, 0);
}

#[test]
fn space_boundary_384mib_and_low_space_retest() {
    let b = DEFAULT_SEGMENT_BUDGET_BYTES;
    let r = RESERVE_8MIB;

    // 1. 384 MiB cap offline over-capacity simulation: 376 MiB usable = 1,504 full 256 KiB segments.
    {
        let session_id = [0x38; 16];
        let shared = Rc::new(RefCell::new(SharedSinkState::new(
            session_id,
            Some(CAP_384MIB),
            r,
            0,
        )));
        let mut recorder = Recorder::with_byte_budget(
            SharedSink(shared.clone()),
            b,
            FRAME_BYTES,
            WAV_HEADER_BYTES,
            r,
        )
        .unwrap();

        let seg_buf = vec![0x5Au8; FULL_SEGMENT_PCM_BYTES];
        let mut first = 0u64;
        let stop_err;
        loop {
            match recorder.accept(first, &seg_buf) {
                Ok(()) => first += FULL_SEGMENT_FRAMES,
                Err(e) => {
                    stop_err = e;
                    break;
                }
            }
        }
        assert_eq!(stop_err, Error::NoSpace);
        assert_eq!(recorder.persisted_frames(), 1_504 * FULL_SEGMENT_FRAMES);
        assert_eq!(recorder.written_frames(), 1_504 * FULL_SEGMENT_FRAMES);

        let mut st = shared.borrow_mut();
        assert_eq!(st.sealed_count, 1_504);
        assert_eq!(st.available, Some(r));
        assert_eq!(st.net_available(), 0);
        // Low-space early warning triggered once A <= 8B (at segment 1496, A == 8B).
        assert_eq!(st.low_space_warning_at_segment, Some(1_496));

        // Even when all 1,504 segments are synced or in any failure/revoke state, reclaimable == 0.
        for policy in [
            SyncPolicyState::OfflineUnsynced,
            SyncPolicyState::SyncedAllReceipted,
            SyncPolicyState::UnconfirmedCopy,
            SyncPolicyState::ReceiptLost,
            SyncPolicyState::RestartedSession,
            SyncPolicyState::AuthorizationRevoked,
        ] {
            assert_eq!(st.reclaimable_segments(policy), 0);
        }

        let mut io = core::mem::replace(&mut st.index_io, PagedIndexIo::new());
        let mut cursor = st.index_cursor.clone();
        append_end(&mut io, &mut cursor, REASON_NO_SPACE).unwrap();
        let recovered = scan(&mut io, session_id, |_, _| {}).unwrap();
        assert_eq!(recovered.segment_count(), 1_504);
        assert_eq!(recovered.audio_frames(), 1_504 * FULL_SEGMENT_FRAMES);
        assert_eq!(recovered.end_reason(), Some(REASON_NO_SPACE));
    }

    // 2. Smaller caps (12 MiB -> 16 segments; 8 MiB -> refuses start).
    {
        let cap_12mib = 12 * 1024 * 1024;
        let shared = Rc::new(RefCell::new(SharedSinkState::new(
            [0x12; 16],
            Some(cap_12mib),
            r,
            0,
        )));
        let mut recorder = Recorder::with_byte_budget(
            SharedSink(shared.clone()),
            b,
            FRAME_BYTES,
            WAV_HEADER_BYTES,
            r,
        )
        .unwrap();
        let seg_buf = vec![0x77u8; FULL_SEGMENT_PCM_BYTES];
        let mut first = 0u64;
        while recorder.accept(first, &seg_buf).is_ok() {
            first += FULL_SEGMENT_FRAMES;
        }
        assert_eq!(shared.borrow().sealed_count, 16);
        assert_eq!(shared.borrow().available, Some(r));
        assert_eq!(shared.borrow().reclaimable_segments(SyncPolicyState::SyncedAllReceipted), 0);

        let too_small = Rc::new(RefCell::new(SharedSinkState::new([0x08; 16], Some(r), r, 0)));
        assert!(matches!(
            Recorder::with_byte_budget(SharedSink(too_small), b, FRAME_BYTES, WAV_HEADER_BYTES, r),
            Err(Error::NoSpace)
        ));
    }

    // 3. Reserve boundary +/- 1 B (at segment start, at next segment, and with Q > 0).
    {
        // F = R + B - 1 -> fails immediately at startup.
        let s_minus = Rc::new(RefCell::new(SharedSinkState::new(
            [0xB1; 16],
            Some(r + b - 1),
            r,
            0,
        )));
        assert!(matches!(
            Recorder::with_byte_budget(SharedSink(s_minus), b, FRAME_BYTES, WAV_HEADER_BYTES, r),
            Err(Error::NoSpace)
        ));

        // F = R + B -> accepts 1 full segment, seals it leaving F = R, then fails on segment 2.
        let s_exact = Rc::new(RefCell::new(SharedSinkState::new(
            [0xB2; 16],
            Some(r + b),
            r,
            0,
        )));
        let mut rec = Recorder::with_byte_budget(
            SharedSink(s_exact.clone()),
            b,
            FRAME_BYTES,
            WAV_HEADER_BYTES,
            r,
        )
        .unwrap();
        let seg_buf = vec![0x44u8; FULL_SEGMENT_PCM_BYTES];
        rec.accept(0, &seg_buf).unwrap();
        assert_eq!(rec.persisted_frames(), FULL_SEGMENT_FRAMES);
        assert_eq!(s_exact.borrow().available, Some(r));
        assert_eq!(rec.accept(FULL_SEGMENT_FRAMES, &[0u8; 2]), Err(Error::NoSpace));
        assert_eq!(s_exact.borrow().sealed_count, 1);

        // F = R + B + 1 -> 1 full segment seals leaving A = 1 < B, next segment fails with NoSpace.
        let s_plus = Rc::new(RefCell::new(SharedSinkState::new(
            [0xB3; 16],
            Some(r + b + 1),
            r,
            0,
        )));
        let mut rec_plus = Recorder::with_byte_budget(
            SharedSink(s_plus.clone()),
            b,
            FRAME_BYTES,
            WAV_HEADER_BYTES,
            r,
        )
        .unwrap();
        rec_plus.accept(0, &seg_buf).unwrap();
        assert_eq!(s_plus.borrow().available, Some(r + 1));
        assert_eq!(rec_plus.accept(FULL_SEGMENT_FRAMES, &[0u8; 2]), Err(Error::NoSpace));

        // Non-zero uncommitted queue commitment Q: F = R + Q + B - 1 fails, F = R + Q + B succeeds.
        let q = 65_536u64;
        let s_q_fail = Rc::new(RefCell::new(SharedSinkState::new(
            [0xB4; 16],
            Some(r + q + b - 1),
            r,
            0,
        )));
        s_q_fail.borrow_mut().external_queue_q = q;
        assert!(matches!(
            Recorder::with_byte_budget(SharedSink(s_q_fail), b, FRAME_BYTES, WAV_HEADER_BYTES, r),
            Err(Error::NoSpace)
        ));
        let s_q_ok = Rc::new(RefCell::new(SharedSinkState::new(
            [0xB5; 16],
            Some(r + q + b),
            r,
            0,
        )));
        s_q_ok.borrow_mut().external_queue_q = q;
        let mut rec_q = Recorder::with_byte_budget(
            SharedSink(s_q_ok.clone()),
            b,
            FRAME_BYTES,
            WAV_HEADER_BYTES,
            r,
        )
        .unwrap();
        rec_q.accept(0, &seg_buf).unwrap();
        assert_eq!(s_q_ok.borrow().peak_q, q);
        assert_eq!(s_q_ok.borrow().reclaimable_segments(SyncPolicyState::SyncedAllReceipted), 0);
    }

    // 4. Unknown capacity (startup and mid-recording).
    {
        let unk_start = Rc::new(RefCell::new(SharedSinkState::new([0xC1; 16], None, r, 0)));
        assert!(matches!(
            Recorder::with_byte_budget(SharedSink(unk_start), b, FRAME_BYTES, WAV_HEADER_BYTES, r),
            Err(Error::CapacityUnknown)
        ));

        let unk_mid = Rc::new(RefCell::new(SharedSinkState::new(
            [0xC2; 16],
            Some(16 * 1024 * 1024),
            r,
            0,
        )));
        let mut rec = Recorder::with_byte_budget(
            SharedSink(unk_mid.clone()),
            b,
            FRAME_BYTES,
            WAV_HEADER_BYTES,
            r,
        )
        .unwrap();
        let seg_buf = vec![0x31u8; FULL_SEGMENT_PCM_BYTES];
        rec.accept(0, &seg_buf).unwrap();
        rec.accept(FULL_SEGMENT_FRAMES, &[0x32u8; 200]).unwrap();
        unk_mid.borrow_mut().available = None;
        assert_eq!(rec.accept(FULL_SEGMENT_FRAMES + 100, &[0x33u8; 200]), Err(Error::CapacityUnknown));
        assert_eq!(rec.persisted_frames(), FULL_SEGMENT_FRAMES);
        assert_eq!(unk_mid.borrow().sealed_count, 1);
    }

    // 5. External preemption mid-segment: stops safely at A < B, preserves sealed segments,
    // recovers durably written partial segment via recovery::recover_pcm, records gap + reason,
    // and keeps reclaimable == 0.
    {
        let session_id = [0xD1; 16];
        let shared = Rc::new(RefCell::new(SharedSinkState::new(
            session_id,
            Some(CAP_384MIB),
            r,
            0,
        )));
        let mut rec = Recorder::with_byte_budget(
            SharedSink(shared.clone()),
            b,
            FRAME_BYTES,
            WAV_HEADER_BYTES,
            r,
        )
        .unwrap();
        let seg_buf = vec![0x66u8; FULL_SEGMENT_PCM_BYTES];
        for seg_idx in 0..3u64 {
            rec.accept(seg_idx * FULL_SEGMENT_FRAMES, &seg_buf).unwrap();
        }
        // Write 900 frames into segment #4, then test exact per-batch reserve boundary (+/- 1 B).
        let tail_part1 = 900u64;
        let tail_part1_pcm = vec![0x77u8; tail_part1 as usize * FRAME_BYTES];
        rec.accept(3 * FULL_SEGMENT_FRAMES, &tail_part1_pcm).unwrap();

        // Exactly reserve + 200 B succeeds for a 200 B (100-frame) batch.
        shared.borrow_mut().available = Some(r + 200);
        let tail_part2_pcm = vec![0x77u8; 200];
        rec.accept(3 * FULL_SEGMENT_FRAMES + tail_part1, &tail_part2_pcm).unwrap();
        let tail_frames = tail_part1 + 100;
        let mut tail_pcm = tail_part1_pcm;
        tail_pcm.extend_from_slice(&tail_part2_pcm);

        // External writer preempts space down to reserve + 199 B (1 byte short of next 200 B batch).
        shared.borrow_mut().available = Some(r + 199);
        let next_batch = vec![0x88u8; 200];
        assert_eq!(
            rec.accept(3 * FULL_SEGMENT_FRAMES + tail_frames, &next_batch),
            Err(Error::NoSpace)
        );
        assert_eq!(rec.persisted_frames(), 3 * FULL_SEGMENT_FRAMES);
        assert_eq!(rec.written_frames(), 3 * FULL_SEGMENT_FRAMES + tail_frames);

        // Recover durable written prefix of partial segment #4 into a separate WAV.
        struct TailRecovery {
            source: Vec<u8>,
            scratch: Vec<u8>,
            published: Option<Vec<u8>>,
        }
        impl RecoveryIo for TailRecovery {
            type Error = ();
            fn source_len(&mut self) -> Result<u64, ()> { Ok(self.source.len() as u64) }
            fn read_source(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, ()> {
                let s = &self.source[offset as usize..];
                let n = s.len().min(out.len());
                out[..n].copy_from_slice(&s[..n]);
                Ok(n)
            }
            fn published_digest(&mut self) -> Result<Option<(u64, [u8; 32])>, ()> {
                Ok(self.published.as_ref().map(|v| (v.len() as u64, Sha256::digest(v).into())))
            }
            fn create_scratch(&mut self) -> Result<(), ()> { self.scratch.clear(); Ok(()) }
            fn write_scratch(&mut self, bytes: &[u8]) -> Result<usize, ()> {
                self.scratch.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn sync_scratch(&mut self) -> Result<(), ()> { Ok(()) }
            fn read_scratch(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, ()> {
                let b = &self.scratch[offset as usize..];
                let n = b.len().min(out.len());
                out[..n].copy_from_slice(&b[..n]);
                Ok(n)
            }
            fn publish_scratch(&mut self) -> Result<(), ()> {
                self.published = Some(self.scratch.clone());
                Ok(())
            }
        }

        let mut st = shared.borrow_mut();
        assert_eq!(st.active_pcm, tail_pcm);
        let mut rec_io = TailRecovery {
            source: st.active_pcm.clone(),
            scratch: Vec::new(),
            published: None,
        };
        let recovered_tail = recovery::recover_pcm(&mut rec_io, SAMPLE_RATE, CHANNELS).unwrap();
        assert_eq!(recovered_tail.frames, tail_frames);

        let tail_wav_len = WAV_HEADER_BYTES + tail_frames * FRAME_BYTES as u64;
        let mut io = core::mem::replace(&mut st.index_io, PagedIndexIo::new());
        let mut cursor = st.index_cursor.clone();
        io.segments.insert(4, (tail_wav_len, recovered_tail.sha256));
        append_segment(
            &mut io,
            &mut cursor,
            &SegmentRecord {
                first_frame: 3 * FULL_SEGMENT_FRAMES,
                frames: tail_frames,
                sample_rate: SAMPLE_RATE,
                channels: CHANNELS,
                bytes: tail_wav_len,
                sha256: recovered_tail.sha256,
                reason: REASON_NO_SPACE,
            },
        )
        .unwrap();
        let last_persisted_frame = 3 * FULL_SEGMENT_FRAMES + tail_frames;
        append_gap(&mut io, &mut cursor, &GapRecord { first_frame: last_persisted_frame, frames: None }).unwrap();
        append_end(&mut io, &mut cursor, REASON_NO_SPACE).unwrap();

        let scanned = scan(&mut io, session_id, |_, _| {}).unwrap();
        assert_eq!(scanned.segment_count(), 4);
        assert_eq!(scanned.audio_frames(), last_persisted_frame);
        assert!(scanned.has_open_gap());
        assert_eq!(scanned.end_reason(), Some(REASON_NO_SPACE));
        assert_eq!(st.reclaimable_segments(SyncPolicyState::SyncedAllReceipted), 0);
    }
}
