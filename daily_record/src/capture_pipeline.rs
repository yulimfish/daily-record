//! Owner-task recording pipeline: `MicCapture` (af_thread SPSC ring) -> `Recorder` -> Canopus FS.
//!
//! Keeps all audio capture and free-space queries inside `daily_record` without modifying upstream Canopus.

use core::cell::Cell;
use core::sync::atomic::{AtomicBool, Ordering};
use canopus_abi::*;
use daily_record_core::recording::{
    Error as RecordingError, Recorder, Sink, DEFAULT_SEGMENT_BUDGET_BYTES,
};
use daily_record_core::recovery::pcm16_header;
use daily_record_core::segment_index::{self, Cursor, REASON_NORMAL};

use crate::adpcm2::{adpcm2_wav_header_with_rate, Adpcm2Encoder, BLOCK_BYTES, BLOCK_SAMPLES};
use crate::fs_space::{Q66cn179SpaceQuery, SpaceQuery, LOW_SPACE_WARN_BYTES};
use crate::mic::{FirmwareMicOps, MicCapture, MicError, Q66cn179FirmwareMic, CHANNELS, SAMPLE_RATE_HZ};
use crate::storage::{
    checkpoint_session, finalize_session, record_sealed_segment, record_segment_time,
    rotate_previous_session, CanopusFs, FsIndexIo, FsOps, SessionMeta, OPEN_TMP, SESSION_FILE,
};

const WAV_HEADER_BYTES: u64 = 44;
const BYTES_PER_FRAME: usize = 2;
// Allow transient background/Flash/app-switch delays before declaring a hard capture stall.
const CAPTURE_STALL_MS: u32 = 30_000;
// Bound per-tick drain work on the shared UI/owner task so concurrent apps (HR, workout, UI) stay responsive.
const MAX_DRAIN_PER_TICK: usize = 8 * 1024;

// Sticky for the current recording, including after its recorder is finalized.
static TIME_MISSING: AtomicBool = AtomicBool::new(false);

pub fn time_missing() -> bool {
    TIME_MISSING.load(Ordering::Acquire)
}

pub fn restore_time_warning(fs: &impl FsOps) {
    TIME_MISSING.store(crate::storage::active_time_missing(fs), Ordering::Release);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PipelineError {
    AlreadyRunning,
    NotRunning,
    SpaceUnavailable,
    OutOfSpace,
    Mic(MicError),
    CaptureDiscontinuity,
    RecorderConfig,
    SinkIo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PipelineStatus {
    pub running: bool,
    pub low_space_warning: bool,
    pub persisted_frames: u64,
    pub written_frames: u64,
    pub segment_count: u32,
    pub buffered_bytes: usize,
    pub dropped_bytes: u32,
}

/// Formats `<segment>.wav\0` into a fixed stack buffer (no heap allocation).
pub fn format_segment_name(segment: u32, out: &mut [u8; 24]) -> usize {
    let mut digits = [0u8; 10];
    let mut n = segment;
    let mut count = 0usize;
    if n == 0 {
        digits[0] = b'0';
        count = 1;
    } else {
        while n > 0 {
            digits[count] = b'0' + (n % 10) as u8;
            n /= 10;
            count += 1;
        }
    }
    let mut pos = 0usize;
    for i in (0..count).rev() {
        out[pos] = digits[i];
        pos += 1;
    }
    for &b in b".wav\0" {
        out[pos] = b;
        pos += 1;
    }
    pos
}

/// Canopus FS v1 `Sink` backed by real `SpaceQuery` (`statfs("/data")`) and `SegmentIndex`.
pub struct CanopusFsSink<Q: SpaceQuery = Q66cn179SpaceQuery> {
    ctx: *const ContextV1,
    fs: *const CanopusFsObj,
    space: Q,
    fd: i32,
    header_written: bool,
    session_id: [u8; 16],
    cursor: Cursor,
    active_segment: u32,
    first_frame: u64,
    pcm_written: u64,
    epoch_anchor_ms: u64,
    epoch_anchor_frame: u64,
    active_segment_epoch_ms: u64,
    active_segment_time_persisted: bool,
    pending_epoch_ms: Cell<u64>,
    clock_fn: Cell<Option<fn() -> u64>>,
    sample_rate_hz: u16,
    compressed_8k: bool,
}

impl<Q: SpaceQuery> CanopusFsSink<Q> {
    pub fn new(ctx: *const ContextV1, fs: *const CanopusFsObj, space: Q, session_id: [u8; 16]) -> Result<Self, ()> {
        Self::new_with_epoch(ctx, fs, space, session_id, 0)
    }

    pub fn new_with_epoch(
        ctx: *const ContextV1,
        fs: *const CanopusFsObj,
        space: Q,
        session_id: [u8; 16],
        start_epoch_ms: u64,
    ) -> Result<Self, ()> {
        if ctx.is_null() || fs.is_null() || crate::mic::release_unconfirmed() { return Err(()); }
        // A failed save must be recovered before rotation can touch its files.
        for path in [OPEN_TMP, SESSION_FILE] {
            if unsafe { ((*fs).exists)(ctx, path.as_ptr().cast()) } != 0 { return Err(()); }
        }
        let cfs = CanopusFs::new(ctx, fs);
        rotate_previous_session(&cfs).map_err(|_| ())?;
        let mut idx_io = FsIndexIo::new(&cfs);
        let cursor = segment_index::scan(&mut idx_io, session_id, |_, _| {}).map_err(|_| ())?;
        TIME_MISSING.store(false, Ordering::Release);
        Ok(Self {
            ctx,
            fs,
            space,
            fd: -1,
            header_written: false,
            session_id,
            cursor,
            active_segment: 0,
            first_frame: 0,
            pcm_written: 0,
            epoch_anchor_ms: start_epoch_ms,
            epoch_anchor_frame: 0,
            active_segment_epoch_ms: 0,
            active_segment_time_persisted: false,
            pending_epoch_ms: Cell::new(0),
            clock_fn: Cell::new(None),
            sample_rate_hz: SAMPLE_RATE_HZ,
            compressed_8k: false,
        })
    }

    pub fn with_sample_rate(mut self, sample_rate_hz: u16) -> Self {
        self.sample_rate_hz = sample_rate_hz;
        self
    }

    pub fn with_compressed_8k(mut self, compressed_8k: bool) -> Self {
        self.compressed_8k = compressed_8k;
        self
    }

    /// Attaches an optional wall-clock UTC millisecond supplier queried at each segment `begin()`.
    pub fn with_clock(self, clock_fn: fn() -> u64) -> Self {
        self.clock_fn.set(Some(clock_fn));
        self
    }

    pub fn set_clock_fn(&self, clock_fn: Option<fn() -> u64>) {
        self.clock_fn.set(clock_fn);
    }

    /// Updates the wall-clock UTC timestamp (ms) to be latched on the next segment `begin()`
    /// (or on the first PCM write of an empty open segment), e.g. after `resume_from_sleep()`.
    pub fn set_current_epoch_ms(&self, epoch_ms: u64) {
        self.pending_epoch_ms.set(epoch_ms);
    }

    fn actual_frames(&self, rec_frames: u64) -> u64 {
        if self.compressed_8k {
            rec_frames.saturating_mul(BLOCK_SAMPLES as u64)
        } else {
            rec_frames
        }
    }

    fn resolve_segment_epoch_ms(&mut self, first_frame: u64) -> u64 {
        let pending = self.pending_epoch_ms.replace(0);
        if pending > 0 {
            self.epoch_anchor_ms = pending;
            self.epoch_anchor_frame = first_frame;
            return pending;
        }
        if let Some(clock) = self.clock_fn.get() {
            let now = clock();
            if now > 0 {
                self.epoch_anchor_ms = now;
                self.epoch_anchor_frame = first_frame;
                return now;
            }
        }
        if self.epoch_anchor_ms > 0 {
            let delta_frames = first_frame.saturating_sub(self.epoch_anchor_frame);
            let delta_ms = delta_frames.saturating_mul(1000) / u64::from(self.sample_rate_hz.max(1));
            return self.epoch_anchor_ms.saturating_add(delta_ms);
        }
        0
    }

    pub fn checkpoint(&self) -> Result<(), ()> {
        if self.fd < 0 || self.active_segment == 0 {
            return Ok(());
        }
        let cfs = CanopusFs::new(self.ctx, self.fs);
        cfs.sync(self.fd)?;
        checkpoint_session(
            &cfs,
            &SessionMeta {
                session_id: self.session_id,
                active_segment: self.active_segment,
                first_frame: self.actual_frames(self.first_frame),
                verified_pcm_len: self.pcm_written,
                sample_rate: u32::from(self.sample_rate_hz),
                channels: CHANNELS,
            },
        )
        .map_err(|_| ())
    }

    pub fn finalize(&mut self, reason: u8) -> Result<(), ()> {
        if self.fd >= 0 {
            if self.pcm_written != 0 { return Err(()); }
            let fd = core::mem::replace(&mut self.fd, -1);
            unsafe {
                let fs = &*self.fs;
                if (fs.close)(self.ctx, fd) != 0 || (fs.remove)(self.ctx, OPEN_TMP.as_ptr().cast()) != 0 {
                    return Err(());
                }
            }
        }
        let cfs = CanopusFs::new(self.ctx, self.fs);
        finalize_session(&cfs, &mut self.cursor, reason).map_err(|_| ())
    }

    pub fn cursor(&self) -> &Cursor {
        &self.cursor
    }

    fn write_all_fd(&mut self, mut bytes: &[u8]) -> Result<(), ()> {
        while !bytes.is_empty() {
            let n = self.append(bytes)?;
            if n == 0 || n > bytes.len() {
                return Err(());
            }
            bytes = &bytes[n..];
        }
        Ok(())
    }
}

impl<Q: SpaceQuery> Drop for CanopusFsSink<Q> {
    fn drop(&mut self) {
        if self.fd >= 0 {
            unsafe {
                let fs = &*self.fs;
                if (fs.close)(self.ctx, self.fd) == 0 && self.pcm_written == 0 {
                    // No PCM was admitted, e.g. microphone start failed.
                    if (fs.remove)(self.ctx, OPEN_TMP.as_ptr().cast()) == 0 {
                        let _ = (fs.remove)(self.ctx, SESSION_FILE.as_ptr().cast());
                    }
                }
            }
            self.fd = -1;
        }
    }
}

impl<Q: SpaceQuery> Sink for CanopusFsSink<Q> {
    type Error = ();

    fn available(&mut self) -> Result<Option<u64>, ()> {
        Ok(self.space.query_data_space().map(|r| r.avail_bytes))
    }

    fn begin(&mut self, segment: u32, first_frame: u64) -> Result<(), ()> {
        if self.fd >= 0 {
            return Err(());
        }
        unsafe {
            let fs = &*self.fs;
            if (fs.exists)(self.ctx, OPEN_TMP.as_ptr().cast()) != 0 {
                return Err(());
            }
            self.fd = (fs.open)(self.ctx, OPEN_TMP.as_ptr().cast(), FS_CREATE | FS_WRITE);
        }
        if self.fd < 0 {
            return Err(());
        }
        self.header_written = false;
        self.active_segment = segment;
        self.first_frame = first_frame;
        self.pcm_written = 0;
        let actual_first = self.actual_frames(first_frame);
        let seg_epoch = self.resolve_segment_epoch_ms(actual_first);
        self.active_segment_epoch_ms = seg_epoch;
        self.active_segment_time_persisted = false;
        if seg_epoch > 0 {
            let cfs = CanopusFs::new(self.ctx, self.fs);
            if record_segment_time(&cfs, segment, seg_epoch).is_ok() {
                self.active_segment_time_persisted = true;
            }
        }
        let placeholder = if self.compressed_8k {
            adpcm2_wav_header_with_rate(u32::from(self.sample_rate_hz), 0)
        } else {
            [0u8; 44]
        };
        self.write_all_fd(&placeholder)?;
        self.header_written = true;
        self.checkpoint()
    }

    fn append(&mut self, bytes: &[u8]) -> Result<usize, ()> {
        if self.fd < 0 {
            return Err(());
        }
        if self.header_written && self.pcm_written == 0 && self.active_segment > 0 {
            let pending = self.pending_epoch_ms.replace(0);
            let updated_epoch = if pending > 0 {
                Some(pending)
            } else if let Some(clock) = self.clock_fn.get() {
                let now = clock();
                if now > 0 && now != self.active_segment_epoch_ms {
                    Some(now)
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(epoch) = updated_epoch {
                self.epoch_anchor_ms = epoch;
                self.epoch_anchor_frame = self.actual_frames(self.first_frame);
                self.active_segment_epoch_ms = epoch;
                let cfs = CanopusFs::new(self.ctx, self.fs);
                self.active_segment_time_persisted =
                    record_segment_time(&cfs, self.active_segment, epoch).is_ok();
            }
        }
        let n = unsafe {
            ((*self.fs).write)(self.ctx, self.fd, bytes.as_ptr().cast(), bytes.len() as u32)
        };
        let written = usize::try_from(n).map_err(|_| ())?;
        if written > bytes.len() { return Err(()); }
        if self.header_written {
            self.pcm_written = self.pcm_written.saturating_add(written as u64);
        }
        Ok(written)
    }

    fn seal(&mut self, segment: u32, first_frame: u64, frames: u64) -> Result<(), ()> {
        let frame_bytes = if self.compressed_8k {
            BLOCK_BYTES as u64
        } else {
            BYTES_PER_FRAME as u64
        };
        if self.fd < 0 || segment != self.active_segment || first_frame != self.first_frame
            || frames.checked_mul(frame_bytes) != Some(self.pcm_written)
        {
            return Err(());
        }
        let header = if self.compressed_8k {
            let data_bytes = u32::try_from(self.pcm_written).map_err(|_| ())?;
            adpcm2_wav_header_with_rate(u32::from(self.sample_rate_hz), data_bytes)
        } else {
            pcm16_header(u32::from(self.sample_rate_hz), CHANNELS, frames).map_err(|_| ())?
        };
        let mut name_buf = [0u8; 24];
        format_segment_name(segment, &mut name_buf);
        let expected_size = i64::try_from(WAV_HEADER_BYTES + self.pcm_written).map_err(|_| ())?;
        self.header_written = false;
        unsafe {
            let fs = &*self.fs;
            if (fs.seek)(self.ctx, self.fd, 0, FS_SEEK_SET) != 0 {
                return Err(());
            }
            self.write_all_fd(&header)?;
            if (fs.size)(self.ctx, self.fd) != expected_size {
                return Err(());
            }
            self.checkpoint()?;
            let fd = core::mem::replace(&mut self.fd, -1);
            if (fs.close)(self.ctx, fd) != 0
                || (fs.exists)(self.ctx, name_buf.as_ptr().cast()) != 0
                || (fs.rename)(self.ctx, OPEN_TMP.as_ptr().cast(), name_buf.as_ptr().cast()) != 0
            {
                return Err(());
            }
        }
        let cfs = CanopusFs::new(self.ctx, self.fs);
        if self.active_segment_epoch_ms > 0 && !self.active_segment_time_persisted {
            if record_segment_time(&cfs, segment, self.active_segment_epoch_ms).is_ok() {
                self.active_segment_time_persisted = true;
            }
        }
        if !self.active_segment_time_persisted {
            TIME_MISSING.store(true, Ordering::Release);
        }
        let actual_first = self.actual_frames(first_frame);
        let actual_frames = self.actual_frames(frames);
        record_sealed_segment(
            &cfs,
            &mut self.cursor,
            segment,
            actual_first,
            actual_frames,
            u32::from(self.sample_rate_hz),
            CHANNELS,
            REASON_NORMAL,
        )
        .map_err(|_| ())
    }
}

/// Owner-task capture pipeline bridging `MicCapture` and `Recorder<S>`.
pub struct CapturePipeline<S: Sink, O: FirmwareMicOps = Q66cn179FirmwareMic> {
    mic: MicCapture<O>,
    recorder: Option<Recorder<S>>,
    written_frames: u64,
    persisted_frames: u64,
    segment_count: u32,
    fault: Option<PipelineError>,
    last_progress_ms: Option<u32>,
    carry_byte: Option<u8>,
    low_space_warning: bool,
    reserve_bytes: u64,
    sample_rate_hz: u16,
    compressed_8k: bool,
    adpcm_enc: Adpcm2Encoder,
    adpcm_buf: [i16; BLOCK_SAMPLES],
    adpcm_pos: usize,
}

impl<S: Sink, O: FirmwareMicOps> CapturePipeline<S, O> {
    pub const fn new(mic: MicCapture<O>, reserve_bytes: u64) -> Self {
        Self {
            mic,
            recorder: None,
            written_frames: 0,
            persisted_frames: 0,
            segment_count: 0,
            fault: None,
            last_progress_ms: None,
            carry_byte: None,
            low_space_warning: false,
            reserve_bytes,
            sample_rate_hz: SAMPLE_RATE_HZ,
            compressed_8k: false,
            adpcm_enc: Adpcm2Encoder::new(),
            adpcm_buf: [0i16; BLOCK_SAMPLES],
            adpcm_pos: 0,
        }
    }

    pub fn set_reserve_bytes(&mut self, reserve_bytes: u64) {
        self.reserve_bytes = reserve_bytes;
    }

    pub fn reserve_bytes(&self) -> u64 {
        self.reserve_bytes
    }

    pub fn set_sample_rate_hz(&mut self, sample_rate_hz: u16) {
        self.sample_rate_hz = sample_rate_hz;
    }

    pub fn sample_rate_hz(&self) -> u16 {
        self.sample_rate_hz
    }

    pub fn set_compressed_8k(&mut self, compressed_8k: bool) {
        self.compressed_8k = compressed_8k;
    }

    pub fn compressed_8k(&self) -> bool {
        self.compressed_8k
    }

    pub fn is_running(&self) -> bool {
        self.recorder.is_some() && self.mic.is_running()
    }

    pub fn has_active_session(&self) -> bool {
        self.recorder.is_some()
    }

    pub fn start(&mut self, mut sink: S) -> Result<(), PipelineError> {
        if self.recorder.is_some() || self.mic.is_running() {
            return Err(PipelineError::AlreadyRunning);
        }
        if crate::mic::release_unconfirmed() { return Err(PipelineError::Mic(MicError::ReleaseUnconfirmed)); }
        let avail = sink
            .available()
            .map_err(|_| PipelineError::SinkIo)?
            .ok_or(PipelineError::SpaceUnavailable)?;
        let net = avail.saturating_sub(self.reserve_bytes);
        if net < DEFAULT_SEGMENT_BUDGET_BYTES {
            return Err(PipelineError::OutOfSpace);
        }
        self.low_space_warning = net <= LOW_SPACE_WARN_BYTES;

        let frame_bytes = if self.compressed_8k {
            BLOCK_BYTES
        } else {
            BYTES_PER_FRAME
        };
        let recorder = Recorder::with_byte_budget(
            sink,
            DEFAULT_SEGMENT_BUDGET_BYTES,
            frame_bytes,
            WAV_HEADER_BYTES,
            self.reserve_bytes,
        )
        .map_err(|err| match err {
            RecordingError::NoSpace => PipelineError::OutOfSpace,
            RecordingError::CapacityUnknown => PipelineError::SpaceUnavailable,
            RecordingError::Storage => PipelineError::SinkIo,
            _ => PipelineError::RecorderConfig,
        })?;

        self.mic.start_with_sample_rate(self.sample_rate_hz).map_err(PipelineError::Mic)?;
        self.recorder = Some(recorder);
        self.written_frames = 0;
        self.persisted_frames = 0;
        self.segment_count = 0;
        self.fault = None;
        self.last_progress_ms = None;
        self.carry_byte = None;
        self.adpcm_enc.reset();
        self.adpcm_pos = 0;
        Ok(())
    }

    fn drain_into_recorder(&mut self) -> Result<usize, PipelineError> {
        let mut total_bytes = 0usize;
        let mut buf = [0u8; 1024];

        loop {
            if self.mic.take_dropped_bytes() != 0 {
                // Soft overrun recovery: drop any partial sample/ADPCM state across the gap
                // and keep recording continuously instead of terminating the whole session.
                self.carry_byte = None;
                self.adpcm_pos = 0;
                self.adpcm_enc.reset();
            }
            // Bound time on the shared owner task while running so heart-rate/workout/UI
            // remain responsive. After stopping, consume the remaining finite prefix.
            if self.mic.is_running() && total_bytes >= MAX_DRAIN_PER_TICK { break; }
            let start = if let Some(carry) = self.carry_byte.take() {
                buf[0] = carry;
                1
            } else {
                0
            };
            let n = self.mic.drain(&mut buf[start..]);
            let len = start + n;
            if n == 0 {
                if start == 1 {
                    self.carry_byte = Some(buf[0]);
                }
                break;
            }
            let aligned = len & !1;
            if len & 1 == 1 {
                self.carry_byte = Some(buf[aligned]);
            }
            if aligned > 0 {
                if self.compressed_8k {
                    for pair in buf[..aligned].chunks_exact(2) {
                        self.adpcm_buf[self.adpcm_pos] = i16::from_le_bytes([pair[0], pair[1]]);
                        self.adpcm_pos += 1;
                        if self.adpcm_pos == BLOCK_SAMPLES {
                            let mut block = [0u8; BLOCK_BYTES];
                            self.adpcm_enc.encode_block(&self.adpcm_buf, &mut block);
                            self.adpcm_pos = 0;
                            let rec = self.recorder.as_mut().ok_or(PipelineError::NotRunning)?;
                            rec.accept(rec.written_frames(), &block).map_err(|err| match err {
                                RecordingError::NoSpace => {
                                    self.low_space_warning = true;
                                    PipelineError::OutOfSpace
                                }
                                RecordingError::CapacityUnknown => PipelineError::SpaceUnavailable,
                                _ => PipelineError::SinkIo,
                            })?;
                        }
                    }
                    total_bytes += aligned;
                } else {
                    let rec = self.recorder.as_mut().ok_or(PipelineError::NotRunning)?;
                    rec.accept(rec.written_frames(), &buf[..aligned]).map_err(|err| match err {
                        RecordingError::NoSpace => {
                            self.low_space_warning = true;
                            PipelineError::OutOfSpace
                        }
                        RecordingError::CapacityUnknown => PipelineError::SpaceUnavailable,
                        _ => PipelineError::SinkIo,
                    })?;
                    total_bytes += aligned;
                }
            }
        }
        if !self.mic.is_running() && self.carry_byte.take().is_some() {
            return Err(PipelineError::CaptureDiscontinuity);
        }
        Ok(total_bytes)
    }

    pub fn poll_drain_at(&mut self, now_ms: u32) -> Result<usize, PipelineError> {
        let bytes = self.poll_drain()?;
        let last = self.last_progress_ms.get_or_insert(now_ms);
        if bytes != 0 {
            *last = now_ms;
        } else if now_ms.wrapping_sub(*last) >= CAPTURE_STALL_MS {
            let err = self.stop_and_drain().err().unwrap_or(PipelineError::CaptureDiscontinuity);
            self.fault = Some(err);
            return Err(err);
        }
        Ok(bytes)
    }

    /// Periodically called from the Canopus owner task timer to flush mic PCM16 to storage.
    pub fn poll_drain(&mut self) -> Result<usize, PipelineError> {
        if !self.is_running() {
            return Err(PipelineError::NotRunning);
        }
        self.drain_into_recorder().map_err(|err| {
            let err = self.stop_capture().err().unwrap_or(err);
            self.fault = Some(err);
            err
        })
    }

    fn stop_capture(&mut self) -> Result<(), PipelineError> {
        if self.mic.is_running() {
            self.mic.stop().map_err(PipelineError::Mic)?;
        }
        Ok(())
    }

    fn stop_and_drain(&mut self) -> Result<(), PipelineError> {
        // MicCapture disables callbacks before stopping firmware, even on close failure.
        let closed = self.stop_capture();
        let drained = self.drain_into_recorder();
        closed.and(drained.map(|_| ()))
    }

    fn flush_adpcm_tail(&mut self) -> Result<(), PipelineError> {
        if self.compressed_8k && self.adpcm_pos > 0 {
            self.adpcm_buf[self.adpcm_pos..].fill(0);
            let mut block = [0u8; BLOCK_BYTES];
            self.adpcm_enc.encode_block(&self.adpcm_buf, &mut block);
            self.adpcm_pos = 0;
            let rec = self.recorder.as_mut().ok_or(PipelineError::NotRunning)?;
            rec.accept(rec.written_frames(), &block).map_err(|err| match err {
                RecordingError::NoSpace => {
                    self.low_space_warning = true;
                    PipelineError::OutOfSpace
                }
                RecordingError::CapacityUnknown => PipelineError::SpaceUnavailable,
                _ => PipelineError::SinkIo,
            })?;
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(Recorder<S>, Option<PipelineError>), PipelineError> {
        if self.recorder.is_none() { return Err(PipelineError::NotRunning); }
        // A failed poll already consumed its batch. Do not replay remaining ring data.
        let error = self.fault.or_else(|| {
            self.stop_and_drain().and_then(|_| self.flush_adpcm_tail()).err()
        });
        let mut rec = self.recorder.take().ok_or(PipelineError::NotRunning)?;
        self.carry_byte = None;
        self.adpcm_pos = 0;
        let sealed = rec.stop();
        let scale = if self.compressed_8k { BLOCK_SAMPLES as u64 } else { 1 };
        self.written_frames = rec.written_frames().saturating_mul(scale);
        self.persisted_frames = rec.persisted_frames().saturating_mul(scale);
        self.segment_count = rec.segment_count();
        if sealed.is_err() {
            self.recorder = Some(rec);
            return Err(PipelineError::SinkIo);
        }
        Ok((rec, error))
    }

    /// Pauses mic capture for sleep, draining buffered audio and sealing any active
    /// non-empty segment without finalizing `SegmentIndex`.
    pub fn pause_for_sleep(&mut self) -> Result<(), PipelineError> {
        let Some(_) = self.recorder.as_ref() else {
            return Err(PipelineError::NotRunning);
        };
        if let Some(err) = self.fault { return Err(err); }
        if let Err(err) = self.stop_and_drain().and_then(|_| self.flush_adpcm_tail()) {
            self.fault = Some(err);
            return Err(err);
        }
        let Some(rec) = self.recorder.as_mut() else {
            return Err(PipelineError::NotRunning);
        };
        rec.seal_current_segment().map_err(|_| {
            self.fault = Some(PipelineError::SinkIo);
            PipelineError::SinkIo
        })
    }

    /// Resumes mic capture after sleep using the existing `Recorder` and `SegmentIndex`.
    pub fn resume_from_sleep(&mut self) -> Result<(), PipelineError> {
        if let Some(err) = self.fault { return Err(err); }
        if self.mic.is_running() {
            return Ok(());
        }
        if self.recorder.is_none() {
            return Err(PipelineError::NotRunning);
        }
        self.mic.start_with_sample_rate(self.sample_rate_hz).map_err(PipelineError::Mic)?;
        self.last_progress_ms = None;
        Ok(())
    }

    /// Cleanly stops mic capture, drains remaining frames, and seals the final partial segment.
    pub fn stop(&mut self) -> Result<Option<Recorder<S>>, PipelineError> {
        let result = self.finish();
        self.recorder = None;
        let (rec, error) = result?;
        error.map_or(Ok(Some(rec)), Err)
    }

    pub fn recorder(&self) -> Option<&Recorder<S>> {
        self.recorder.as_ref()
    }

    /// `(buffered_bytes, capacity_bytes)` for `sender::Backend::capture_buffer_usage()`.
    pub fn buffer_usage(&self) -> (u32, u32) {
        let st = self.mic.stats();
        (st.buffered_bytes as u32, st.capacity_bytes as u32)
    }

    pub fn status(&self) -> PipelineStatus {
        let mst = self.mic.stats();
        let scale = if self.compressed_8k { BLOCK_SAMPLES as u64 } else { 1 };
        let (persisted, written, segment_count) = match self.recorder.as_ref() {
            Some(r) => (
                r.persisted_frames().saturating_mul(scale),
                r.written_frames().saturating_mul(scale),
                r.segment_count(),
            ),
            None => (self.persisted_frames, self.written_frames, self.segment_count),
        };
        PipelineStatus {
            running: self.is_running(),
            low_space_warning: self.low_space_warning,
            persisted_frames: persisted,
            written_frames: written,
            segment_count,
            buffered_bytes: mst.buffered_bytes,
            dropped_bytes: mst.dropped_bytes,
        }
    }
}

impl<Q: SpaceQuery, O: FirmwareMicOps> CapturePipeline<CanopusFsSink<Q>, O> {
    pub fn start_session(&mut self, ctx: *const ContextV1, fs: *const CanopusFsObj,
                         space: Q, session: [u8; 16], epoch_ms: u64) -> Result<(), PipelineError> {
        // Refusing a start must not rotate the last session or invalidate an
        // active transfer. The recorder checks capacity again after rotation.
        if self.has_active_session() { return Err(PipelineError::AlreadyRunning); }
        if crate::mic::release_unconfirmed() { return Err(PipelineError::Mic(MicError::ReleaseUnconfirmed)); }
        let report = space.query_data_space().ok_or(PipelineError::SpaceUnavailable)?;
        if !report.can_accept_segment(self.reserve_bytes, 0) {
            return Err(PipelineError::OutOfSpace);
        }
        let sink = CanopusFsSink::new_with_epoch(ctx, fs, space, session, epoch_ms)
            .map_err(|_| PipelineError::SinkIo)?
            .with_sample_rate(self.sample_rate_hz)
            .with_compressed_8k(self.compressed_8k);
        self.start(sink)
    }

    pub fn checkpoint_open(&mut self) -> Result<(), PipelineError> {
        let Some(rec) = self.recorder.as_ref() else {
            return Ok(());
        };
        rec.sink().checkpoint().map_err(|_| PipelineError::SinkIo)?;
        let report = rec.sink().space.query_data_space().ok_or(PipelineError::SpaceUnavailable)?;
        self.low_space_warning = report.is_low_space(self.reserve_bytes, self.mic.stats().buffered_bytes as u64);
        Ok(())
    }

    /// Updates the wall-clock UTC timestamp (ms) for the next opened segment
    /// (e.g. when resuming after a sleep pause).
    pub fn set_current_epoch_ms(&mut self, epoch_ms: u64) {
        if let Some(rec) = self.recorder.as_ref() {
            rec.sink().set_current_epoch_ms(epoch_ms);
        }
    }

    /// Convenience helper combining `set_current_epoch_ms(epoch_ms)` and `resume_from_sleep()`.
    pub fn resume_from_sleep_at(&mut self, epoch_ms: u64) -> Result<(), PipelineError> {
        self.set_current_epoch_ms(epoch_ms);
        self.resume_from_sleep()
    }

    pub fn stop_and_finalize(&mut self, reason: u8) -> Result<(), PipelineError> {
        let (rec, error) = match self.finish() {
            Ok(finished) => finished,
            Err(err) => {
                // Never append End or remove the recovery marker after a failed seal.
                if let Some(rec) = self.recorder.take() { let _ = rec.sink().checkpoint(); }
                return Err(err);
            }
        };
        let reason = match error {
            Some(PipelineError::OutOfSpace) => segment_index::REASON_NO_SPACE,
            Some(PipelineError::Mic(_) | PipelineError::CaptureDiscontinuity) => segment_index::REASON_CAPTURE_ERROR,
            Some(_) => segment_index::REASON_WRITE_ERROR,
            None => reason,
        };
        rec.into_inner().finalize(reason).map_err(|_| PipelineError::SinkIo)?;
        error.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_space::DEFAULT_RESERVE_BYTES;
    use crate::mic::{af_capture_callback, NuttxAudioCfg};
    use core::ffi::c_void;
    use std::vec::Vec;

    fn lock_mic() -> std::sync::MutexGuard<'static, ()> {
        crate::mic::MIC_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    struct MemSink {
        avail: Option<u64>,
        open_buf: Vec<u8>,
        sealed: Vec<(u32, u64, Vec<u8>)>,
    }

    impl MemSink {
        fn new(avail: Option<u64>) -> Self {
            Self { avail, open_buf: Vec::new(), sealed: Vec::new() }
        }
    }

    impl Sink for MemSink {
        type Error = ();
        fn available(&mut self) -> Result<Option<u64>, ()> { Ok(self.avail) }
        fn begin(&mut self, _seg: u32, _first: u64) -> Result<(), ()> {
            self.open_buf.clear();
            Ok(())
        }
        fn append(&mut self, bytes: &[u8]) -> Result<usize, ()> {
            self.open_buf.extend_from_slice(bytes);
            if let Some(a) = self.avail.as_mut() {
                *a = a.saturating_sub(bytes.len() as u64);
            }
            Ok(bytes.len())
        }
        fn seal(&mut self, seg: u32, _first: u64, frames: u64) -> Result<(), ()> {
            self.sealed.push((seg, frames, core::mem::take(&mut self.open_buf)));
            Ok(())
        }
    }

    struct FakeMicOps;
    impl FirmwareMicOps for FakeMicOps {
        fn verify_firmware(&self) -> Result<(), MicError> { Ok(()) }
        unsafe fn open(&self, _: &NuttxAudioCfg) -> *mut c_void { 0x1 as *mut c_void }
        unsafe fn start(&self, _: *mut c_void) -> u32 { 0 }
        unsafe fn stop(&self, _: *mut c_void) -> u32 { 0 }
        unsafe fn close(&self, _: *mut c_void) -> u32 { 0 }
    }

    #[test]
    fn segment_name_formatting() {
        let mut buf = [0u8; 24];
        let n = format_segment_name(1, &mut buf);
        assert_eq!(&buf[..n], b"1.wav\0");
        let n2 = format_segment_name(10549, &mut buf);
        assert_eq!(&buf[..n2], b"10549.wav\0");
    }

    #[test]
    fn mic_callback_to_recorder_multi_segment_and_final_seal() {
        let _g = lock_mic();
        let mut pipe = CapturePipeline::new(MicCapture::with_ops(FakeMicOps), DEFAULT_RESERVE_BYTES);
        // 16 MiB free -> 8 MiB net -> plenty of space
        pipe.start(MemSink::new(Some(16 * 1024 * 1024))).unwrap();

        // Feed 131,050 + 1,000 = 132,050 frames (264,100 bytes) in 640-byte DMA chunks
        let total_frames = 132_050u64;
        let mut next = 0u64;
        while next < total_frames {
            let chunk_frames = (total_frames - next).min(320) as usize;
            let mut raw = [0u8; 640];
            for i in 0..chunk_frames {
                let s = ((next + i as u64) as u16).to_le_bytes();
                raw[2 * i] = s[0];
                raw[2 * i + 1] = s[1];
            }
            unsafe {
                af_capture_callback(raw.as_mut_ptr(), (chunk_frames * 2) as u32);
            }
            next += chunk_frames as u64;
            pipe.poll_drain().unwrap();
        }

        let rec = pipe.stop().unwrap().unwrap();
        assert_eq!(rec.persisted_frames(), total_frames);
        let sink = rec.into_inner();
        assert_eq!(sink.sealed.len(), 2);
        assert_eq!(sink.sealed[0].1, 131_050);
        assert_eq!(sink.sealed[1].1, 1_000);
    }

    #[test]
    fn refuses_start_when_space_unknown_or_below_budget() {
        let _g = lock_mic();
        let mut pipe = CapturePipeline::new(MicCapture::with_ops(FakeMicOps), DEFAULT_RESERVE_BYTES);
        assert_eq!(pipe.start(MemSink::new(None)), Err(PipelineError::SpaceUnavailable));
        assert_eq!(
            pipe.start(MemSink::new(Some(DEFAULT_RESERVE_BYTES + 1024))),
            Err(PipelineError::OutOfSpace)
        );
    }

    #[test]
    fn low_space_mid_segment_seals_accepted_tail_on_stop() {
        let _g = lock_mic();
        let mut pipe = CapturePipeline::new(MicCapture::with_ops(FakeMicOps), DEFAULT_RESERVE_BYTES);
        // Enough to open segment 1 (256 KiB) + segment 2 (256 KiB), plus 44 B header in begin()
        // shrinks avail just enough so segment 2 runs out of space mid-segment.
        let initial_avail = DEFAULT_RESERVE_BYTES + 2 * 262_144 - 1024;
        struct HeaderAccountingSink(MemSink);
        impl Sink for HeaderAccountingSink {
            type Error = ();
            fn available(&mut self) -> Result<Option<u64>, ()> { self.0.available() }
            fn begin(&mut self, seg: u32, first: u64) -> Result<(), ()> {
                if let Some(a) = self.0.avail.as_mut() {
                    *a = a.saturating_sub(1024);
                }
                self.0.begin(seg, first)
            }
            fn append(&mut self, bytes: &[u8]) -> Result<usize, ()> { self.0.append(bytes) }
            fn seal(&mut self, seg: u32, first: u64, frames: u64) -> Result<(), ()> {
                self.0.seal(seg, first, frames)
            }
        }
        // Start with 2 * 262_144 + 1024: after begin(1) (-1024) and seg 1 (-262_100), net is 262_188
        // (>= 262_144) so seg 2 begins (-1024), leaving 261_164 B -> hits NoSpace mid-segment 2!
        let _ = initial_avail;
        pipe.start(HeaderAccountingSink(MemSink::new(Some(DEFAULT_RESERVE_BYTES + 2 * 262_144 + 1024)))).unwrap();

        let mut next = 0u64;
        let mut hit_oos = false;
        for _ in 0..1000 {
            let mut raw = [0u8; 640];
            for i in 0..320 {
                let s = ((next + i as u64) as u16).to_le_bytes();
                raw[2 * i] = s[0];
                raw[2 * i + 1] = s[1];
            }
            unsafe {
                af_capture_callback(raw.as_mut_ptr(), 640);
            }
            next += 320;
            if let Err(err) = pipe.poll_drain() {
                assert_eq!(err, PipelineError::OutOfSpace);
                hit_oos = true;
                break;
            }
        }
        assert!(hit_oos, "expected OutOfSpace during segment 2");
        assert!(!pipe.is_running());

        let (rec, fault) = pipe.finish().unwrap();
        assert_eq!(fault, Some(PipelineError::OutOfSpace));
        let persisted = rec.persisted_frames();
        let sink = rec.into_inner().0;
        assert_eq!(sink.sealed.len(), 2);
        assert_eq!(sink.sealed[0].1, 131_050);
        assert!(sink.sealed[1].1 > 0 && sink.sealed[1].1 < 131_050);
        assert_eq!(persisted, sink.sealed[0].1 + sink.sealed[1].1);
    }

    #[test]
    fn pause_for_sleep_seals_segment_and_resume_continues_monotonically() {
        let _g = lock_mic();
        let mut pipe = CapturePipeline::new(MicCapture::with_ops(FakeMicOps), DEFAULT_RESERVE_BYTES);
        pipe.start(MemSink::new(Some(DEFAULT_RESERVE_BYTES + 16 * 1024 * 1024))).unwrap();

        let mut raw = [0u8; 640];
        for i in 0..320 {
            let s = (i as u16).to_le_bytes();
            raw[2 * i] = s[0];
            raw[2 * i + 1] = s[1];
        }
        unsafe { af_capture_callback(raw.as_mut_ptr(), 640); }
        pipe.poll_drain().unwrap();

        pipe.pause_for_sleep().unwrap();
        assert!(!pipe.is_running());
        assert!(pipe.has_active_session());
        assert_eq!(pipe.status().persisted_frames, 320);
        assert_eq!(pipe.status().segment_count, 1);

        pipe.resume_from_sleep().unwrap();
        assert!(pipe.is_running());

        for i in 0..320 {
            let s = ((320 + i) as u16).to_le_bytes();
            raw[2 * i] = s[0];
            raw[2 * i + 1] = s[1];
        }
        unsafe { af_capture_callback(raw.as_mut_ptr(), 640); }
        pipe.poll_drain().unwrap();

        assert_eq!(pipe.status().written_frames, 640);
        assert_eq!(pipe.status().segment_count, 1);
        let rec = pipe.stop().unwrap().unwrap();
        assert_eq!(rec.persisted_frames(), 640);
        assert_eq!(pipe.status().persisted_frames, 640);
        assert_eq!(pipe.status().segment_count, 2);
        let sink = rec.into_inner();
        assert_eq!(sink.sealed.len(), 2);
        assert_eq!(sink.sealed[0].0, 1);
        assert_eq!(sink.sealed[0].1, 320);
        assert_eq!(sink.sealed[1].0, 2);
        assert_eq!(sink.sealed[1].1, 320);
    }

    // Host-side CanopusFsObj harness to test real CanopusFsSink + CapturePipeline + FsBackend.
    struct HostCanopusFs {
        files: std::cell::RefCell<std::collections::BTreeMap<std::string::String, Vec<u8>>>,
        fds: std::cell::RefCell<std::collections::BTreeMap<i32, (std::string::String, usize)>>,
        next_fd: std::cell::RefCell<i32>,
        time_failures: Cell<u32>,
    }

    struct HostDirIter {
        entries: Vec<std::string::String>,
        idx: usize,
    }

    impl HostCanopusFs {
        fn new() -> Self {
            Self {
                files: std::cell::RefCell::new(std::collections::BTreeMap::new()),
                fds: std::cell::RefCell::new(std::collections::BTreeMap::new()),
                next_fd: std::cell::RefCell::new(3),
                time_failures: Cell::new(0),
            }
        }
        unsafe fn from_ctx<'a>(ctx: *const ContextV1) -> &'a Self {
            &*(ctx as *const Self)
        }
        unsafe fn cstr(path: *const core::ffi::c_char) -> std::string::String {
            let mut len = 0usize;
            while *path.add(len) != 0 {
                len += 1;
            }
            let slice = core::slice::from_raw_parts(path.cast::<u8>(), len);
            std::string::String::from_utf8_lossy(slice).into_owned()
        }
        unsafe extern "C" fn open(ctx: *const ContextV1, path: *const core::ffi::c_char, flags: u32) -> i32 {
            let fs = Self::from_ctx(ctx);
            let k = Self::cstr(path);
            if k == "seg_times.tmp" && fs.time_failures.get() != 0 {
                fs.time_failures.set(fs.time_failures.get() - 1);
                return -1;
            }
            let mut files = fs.files.borrow_mut();
            if !files.contains_key(&k) {
                if flags & FS_CREATE == 0 {
                    return -1;
                }
                files.insert(k.clone(), Vec::new());
            } else if flags & FS_TRUNC != 0 {
                files.get_mut(&k).unwrap().clear();
            }
            let mut nfd = fs.next_fd.borrow_mut();
            let fd = *nfd;
            *nfd += 1;
            fs.fds.borrow_mut().insert(fd, (k, 0));
            fd
        }
        unsafe extern "C" fn read(ctx: *const ContextV1, fd: i32, buf: *mut c_void, size: u32) -> i32 {
            let fs = Self::from_ctx(ctx);
            let mut fds = fs.fds.borrow_mut();
            let Some((k, pos)) = fds.get_mut(&fd) else { return -1; };
            let files = fs.files.borrow();
            let Some(data) = files.get(k) else { return -1; };
            if *pos >= data.len() {
                return 0;
            }
            let n = (size as usize).min(data.len() - *pos);
            core::ptr::copy_nonoverlapping(data.as_ptr().add(*pos), buf.cast::<u8>(), n);
            *pos += n;
            n as i32
        }
        unsafe extern "C" fn write(ctx: *const ContextV1, fd: i32, buf: *const c_void, size: u32) -> i32 {
            let fs = Self::from_ctx(ctx);
            let mut fds = fs.fds.borrow_mut();
            let Some((k, pos)) = fds.get_mut(&fd) else { return -1; };
            let mut files = fs.files.borrow_mut();
            let Some(file) = files.get_mut(k) else { return -1; };
            let slice = core::slice::from_raw_parts(buf.cast::<u8>(), size as usize);
            if *pos + slice.len() > file.len() {
                file.resize(*pos + slice.len(), 0);
            }
            file[*pos..*pos + slice.len()].copy_from_slice(slice);
            *pos += slice.len();
            slice.len() as i32
        }
        unsafe extern "C" fn seek(ctx: *const ContextV1, fd: i32, offset: i64, whence: i32) -> i64 {
            let fs = Self::from_ctx(ctx);
            let mut fds = fs.fds.borrow_mut();
            let Some((_, pos)) = fds.get_mut(&fd) else { return -1; };
            if whence != FS_SEEK_SET || offset < 0 {
                return -1;
            }
            *pos = offset as usize;
            offset
        }
        unsafe extern "C" fn tell(ctx: *const ContextV1, fd: i32) -> i64 {
            let fs = Self::from_ctx(ctx);
            fs.fds.borrow().get(&fd).map(|(_, p)| *p as i64).unwrap_or(-1)
        }
        unsafe extern "C" fn size(ctx: *const ContextV1, fd: i32) -> i64 {
            let fs = Self::from_ctx(ctx);
            let fds = fs.fds.borrow();
            let Some((k, _)) = fds.get(&fd) else { return -1; };
            fs.files.borrow().get(k).map(|v| v.len() as i64).unwrap_or(-1)
        }
        unsafe extern "C" fn sync(_: *const ContextV1, _: i32) -> i32 { 0 }
        unsafe extern "C" fn close(ctx: *const ContextV1, fd: i32) -> i32 {
            let fs = Self::from_ctx(ctx);
            if fs.fds.borrow_mut().remove(&fd).is_some() { 0 } else { -1 }
        }
        unsafe extern "C" fn remove(ctx: *const ContextV1, path: *const core::ffi::c_char) -> i32 {
            let fs = Self::from_ctx(ctx);
            if fs.files.borrow_mut().remove(&Self::cstr(path)).is_some() { 0 } else { -1 }
        }
        unsafe extern "C" fn rename(ctx: *const ContextV1, old: *const core::ffi::c_char, new: *const core::ffi::c_char) -> i32 {
            let fs = Self::from_ctx(ctx);
            let mut files = fs.files.borrow_mut();
            let Some(data) = files.remove(&Self::cstr(old)) else { return -1; };
            files.insert(Self::cstr(new), data);
            0
        }
        unsafe extern "C" fn stat(_: *const ContextV1, _: *const core::ffi::c_char, _: *mut CanopusFsStat) -> i32 { -1 }
        unsafe extern "C" fn exists(ctx: *const ContextV1, path: *const core::ffi::c_char) -> i32 {
            let fs = Self::from_ctx(ctx);
            i32::from(fs.files.borrow().contains_key(&Self::cstr(path)))
        }
        unsafe extern "C" fn mkdir(_: *const ContextV1, _: *const core::ffi::c_char) -> i32 { -1 }
        unsafe extern "C" fn opendir(ctx: *const ContextV1, _: *const core::ffi::c_char) -> *mut c_void {
            let fs = Self::from_ctx(ctx);
            let entries: Vec<std::string::String> = fs.files.borrow().keys().cloned().collect();
            std::boxed::Box::into_raw(std::boxed::Box::new(HostDirIter { entries, idx: 0 })).cast()
        }
        unsafe extern "C" fn readdir(_: *const ContextV1, dir: *mut c_void, out: *mut CanopusFsDirent) -> i32 {
            let it = &mut *(dir as *mut HostDirIter);
            if it.idx >= it.entries.len() {
                return 1; // Canopus FS v1: >0 = EOF
            }
            let name = it.entries[it.idx].as_bytes();
            it.idx += 1;
            let ent = &mut *out;
            ent.name = [0u8; 64];
            let n = name.len().min(63);
            ent.name[..n].copy_from_slice(&name[..n]);
            ent.is_dir = 0;
            0 // Canopus FS v1: 0 = entry read
        }
        unsafe extern "C" fn closedir(_: *const ContextV1, dir: *mut c_void) -> i32 {
            let _ = std::boxed::Box::from_raw(dir as *mut HostDirIter);
            0
        }
        unsafe extern "C" fn read_all(_: *const ContextV1, _: *const core::ffi::c_char, _: *mut c_void, _: u32) -> i32 { -1 }
        unsafe extern "C" fn write_all(_: *const ContextV1, _: *const core::ffi::c_char, _: *const c_void, _: u32) -> i32 { -1 }
        unsafe extern "C" fn get_data_path(_: *const ContextV1, _: *mut core::ffi::c_char, _: u32) -> i32 { -1 }
        unsafe extern "C" fn rmdir(_: *const ContextV1, _: *const core::ffi::c_char) -> i32 { -1 }

        fn vtable() -> CanopusFsObj {
            CanopusFsObj {
                open: Self::open,
                read: Self::read,
                write: Self::write,
                seek: Self::seek,
                tell: Self::tell,
                size: Self::size,
                sync: Self::sync,
                close: Self::close,
                remove: Self::remove,
                rename: Self::rename,
                stat: Self::stat,
                exists: Self::exists,
                mkdir: Self::mkdir,
                opendir: Self::opendir,
                readdir: Self::readdir,
                closedir: Self::closedir,
                read_all: Self::read_all,
                write_all: Self::write_all,
                get_data_path: Self::get_data_path,
                rmdir: Self::rmdir,
            }
        }
    }

    struct FixedSpace(u64);
    impl SpaceQuery for FixedSpace {
        fn query_data_space(&self) -> Option<crate::fs_space::SpaceReport> {
            Some(crate::fs_space::SpaceReport {
                block_size: 4096,
                total_bytes: self.0,
                free_bytes: self.0,
                avail_bytes: self.0,
            })
        }
    }

    #[test]
    fn close_error_seals_pending_pcm_and_blocks_rotation_on_retry() {
        struct BadClose;
        impl FirmwareMicOps for BadClose {
            fn verify_firmware(&self) -> Result<(), MicError> { Ok(()) }
            unsafe fn open(&self, _: &NuttxAudioCfg) -> *mut c_void { 1 as *mut c_void }
            unsafe fn start(&self, _: *mut c_void) -> u32 { 0 }
            unsafe fn stop(&self, _: *mut c_void) -> u32 { 0 }
            unsafe fn close(&self, _: *mut c_void) -> u32 { 7 }
        }
        let _g = crate::mic::isolate_release_failure();
        let host_fs = HostCanopusFs::new();
        let vtable = HostCanopusFs::vtable();
        let ctx = (&host_fs as *const HostCanopusFs).cast::<ContextV1>();
        let mut pipe = CapturePipeline::new(MicCapture::with_ops(BadClose), DEFAULT_RESERVE_BYTES);
        let id = [6; 16];
        let space = || FixedSpace(32 * 1024 * 1024);
        pipe.start_session(ctx, &vtable, space(), id, 1_700_000_000_000).unwrap();
        let mut pcm = [1, 2, 3, 4];
        unsafe { af_capture_callback(pcm.as_mut_ptr(), 4); }
        assert_eq!(pipe.stop_and_finalize(REASON_NORMAL), Err(PipelineError::Mic(MicError::CloseFailed(7))));
        assert_eq!(&host_fs.files.borrow()["1.wav"][44..], &pcm);
        let cfs = CanopusFs::new(ctx, &vtable);
        let cursor = segment_index::scan(&mut FsIndexIo::new(&cfs), id, |_, _| {}).unwrap();
        assert_eq!(cursor.end_reason(), Some(segment_index::REASON_CAPTURE_ERROR));

        let saved = host_fs.files.borrow().clone();
        let retry = pipe.start_session(ctx, &vtable, space(), [7; 16], 0);
        assert_eq!(*host_fs.files.borrow(), saved);
        assert_eq!(retry, Err(PipelineError::Mic(MicError::ReleaseUnconfirmed)));
        assert!(CanopusFsSink::new(ctx, &vtable, space(), [8; 16]).is_err());
        assert_eq!(*host_fs.files.borrow(), saved);
        assert_eq!(crate::start_recording(core::ptr::null(), [9; 16]), retry);
        let snap = crate::ui::snapshot();
        assert_eq!(snap.recording, crate::ui::RecordingUiState::RestartRequired);
        assert_eq!(crate::ui::primary_button_label(snap.recording), "Restart needed");
        assert_eq!(crate::ui::format_state_line(&snap, &mut [0; 48]), "State: Mic error");
    }

    #[test]
    fn failed_seal_keeps_recoverable_pcm_and_session_marker() {
        let _g = lock_mic();
        let host_fs = HostCanopusFs::new();
        let mut vtable = HostCanopusFs::vtable();
        unsafe extern "C" fn fail_seek(_: *const ContextV1, _: i32, _: i64, _: i32) -> i64 { -1 }
        vtable.seek = fail_seek;
        let ctx = (&host_fs as *const HostCanopusFs).cast::<ContextV1>();
        let mut pipe = CapturePipeline::new(MicCapture::with_ops(FakeMicOps), DEFAULT_RESERVE_BYTES);
        pipe.start(CanopusFsSink::new(ctx, &vtable, FixedSpace(32 * 1024 * 1024), [4; 16]).unwrap()).unwrap();
        let mut pcm = [1, 2, 3, 4];
        unsafe { af_capture_callback(pcm.as_mut_ptr(), 4); }
        pipe.poll_drain().unwrap();
        pipe.checkpoint_open().unwrap();
        assert_eq!(pipe.stop_and_finalize(REASON_NORMAL), Err(PipelineError::SinkIo));
        assert!(host_fs.files.borrow().contains_key("session.bin"));
        assert_eq!(&host_fs.files.borrow()["open.tmp"][44..], &pcm);
        assert!(!host_fs.files.borrow().contains_key("idx_1.bin"));
        assert!(CanopusFsSink::new(ctx, &vtable, FixedSpace(32 * 1024 * 1024), [9; 16]).is_err());
        vtable.seek = HostCanopusFs::seek;
        let cfs = CanopusFs::new(ctx, &vtable);
        crate::storage::recover_pending_session(&cfs).unwrap();
        assert_eq!(&host_fs.files.borrow()["1.wav"][44..], &pcm);
    }

    #[test]
    fn final_drain_reports_capacity_loss_and_seals_only_the_accepted_prefix() {
        let _g = lock_mic();
        struct ShrinkingSpace<'a>(&'a Cell<u64>);
        impl SpaceQuery for ShrinkingSpace<'_> {
            fn query_data_space(&self) -> Option<crate::fs_space::SpaceReport> {
                FixedSpace(self.0.get()).query_data_space()
            }
        }
        let host_fs = HostCanopusFs::new();
        let vtable = HostCanopusFs::vtable();
        let ctx = (&host_fs as *const HostCanopusFs).cast::<ContextV1>();
        let available = Cell::new(32 * 1024 * 1024);
        let mut pipe = CapturePipeline::new(MicCapture::with_ops(FakeMicOps), DEFAULT_RESERVE_BYTES);
        let id = [5; 16];
        pipe.start(CanopusFsSink::new(ctx, &vtable, ShrinkingSpace(&available), id).unwrap()).unwrap();
        let mut pcm = [1, 2, 3, 4];
        unsafe { af_capture_callback(pcm.as_mut_ptr(), 4); }
        pipe.poll_drain().unwrap();
        available.set(DEFAULT_RESERVE_BYTES + LOW_SPACE_WARN_BYTES);
        pipe.checkpoint_open().unwrap();
        assert!(pipe.status().low_space_warning);
        available.set(DEFAULT_RESERVE_BYTES);
        unsafe { af_capture_callback(pcm.as_mut_ptr(), 4); }
        assert_eq!(pipe.stop_and_finalize(REASON_NORMAL), Err(PipelineError::OutOfSpace));
        assert_eq!(&host_fs.files.borrow()["1.wav"][44..], &pcm);
        let cfs = CanopusFs::new(ctx, &vtable);
        let cursor = segment_index::scan(&mut FsIndexIo::new(&cfs), id, |_, _| {}).unwrap();
        assert_eq!(cursor.end_reason(), Some(segment_index::REASON_NO_SPACE));
        assert_eq!(pipe.status().persisted_frames, 2);
        assert_eq!(pipe.start_session(ctx, &vtable, ShrinkingSpace(&available), [7; 16], 0),
                   Err(PipelineError::OutOfSpace));
        assert_eq!(&host_fs.files.borrow()["1.wav"][44..], &pcm);
        assert!(cfs.exists(b"idx_1.bin\0"));
    }

    #[test]
    fn stalled_capture_stops_and_seals_audio_across_clock_wrap() {
        let _g = lock_mic();
        let host_fs = HostCanopusFs::new();
        let vtable = HostCanopusFs::vtable();
        let ctx = (&host_fs as *const HostCanopusFs).cast::<ContextV1>();
        let mut pipe = CapturePipeline::new(MicCapture::with_ops(FakeMicOps), DEFAULT_RESERVE_BYTES);
        let id = [8; 16];
        pipe.start_session(ctx, &vtable, FixedSpace(32 * 1024 * 1024), id, 0).unwrap();
        assert_eq!(pipe.poll_drain_at(100), Ok(0));
        pipe.pause_for_sleep().unwrap();
        pipe.resume_from_sleep().unwrap();
        assert_eq!(pipe.poll_drain_at(u32::MAX - 6000), Ok(0));
        let mut pcm = [1, 2, 3, 4];
        unsafe { af_capture_callback(pcm.as_mut_ptr(), 4); }
        assert_eq!(pipe.poll_drain_at(u32::MAX - 2100), Ok(4));
        assert_eq!(pipe.poll_drain_at(u32::MAX - 2000), Ok(0));
        assert_eq!(pipe.poll_drain_at(25_000), Ok(0));
        assert_eq!(pipe.poll_drain_at(28_000), Err(PipelineError::CaptureDiscontinuity));
        assert!(!pipe.is_running());
        assert_eq!(pipe.stop_and_finalize(REASON_NORMAL), Err(PipelineError::CaptureDiscontinuity));
        assert_eq!(&host_fs.files.borrow()["1.wav"][44..], &pcm);
        let fs = CanopusFs::new(ctx, &vtable);
        let cursor = segment_index::scan(&mut FsIndexIo::new(&fs), id, |_, _| {}).unwrap();
        assert_eq!(cursor.end_reason(), Some(segment_index::REASON_CAPTURE_ERROR));
    }

    #[test]
    fn capture_overflow_recovers_and_continues_recording() {
        let _g = lock_mic();
        let mut pipe = CapturePipeline::new(MicCapture::with_ops(FakeMicOps), DEFAULT_RESERVE_BYTES);
        pipe.start(MemSink::new(Some(32 * 1024 * 1024))).unwrap();
        let mut pcm = [0x5a; crate::mic::RING_CAPACITY];
        unsafe {
            af_capture_callback(pcm.as_mut_ptr(), pcm.len() as u32);
            af_capture_callback(pcm.as_mut_ptr(), 2);
        }
        let drained = pipe.poll_drain();
        assert!(drained.is_ok());
        assert!(pipe.is_running());
        assert_eq!(pipe.status().dropped_bytes, 2);

        // Subsequent DMA frames continue to be accepted after soft overrun recovery.
        let mut tail = [0x11, 0x22, 0x33, 0x44];
        unsafe { af_capture_callback(tail.as_mut_ptr(), tail.len() as u32); }
        let stopped = pipe.stop();
        assert!(stopped.is_ok());
        assert_eq!(
            pipe.status().persisted_frames,
            ((crate::mic::RING_CAPACITY + tail.len()) / 2) as u64
        );
    }

    #[test]
    fn canopus_sink_multi_session_rotation_and_sleep_wall_clock_timestamps() {
        use crate::sender::{Backend, Entry, FsBackend, SnapshotStore};
        use crate::storage::{pending_wav_count, CanopusFs};

        let _g = lock_mic();
        let host_fs = HostCanopusFs::new();
        let vtable = HostCanopusFs::vtable();
        let ctx = (&host_fs as *const HostCanopusFs).cast::<ContextV1>();
        let fs_ptr = &vtable as *const CanopusFsObj;
        let cfs = CanopusFs::new(ctx, fs_ptr);

        let mut pipe = CapturePipeline::new(MicCapture::with_ops(FakeMicOps), DEFAULT_RESERVE_BYTES);
        let t0 = 1_700_000_000_000u64;
        let t_wake = t0 + 21_600_000; // +6 hours sleep jump
        let t_s2 = t_wake + 60_000;

        // Session 1: record seg 1 at t0, pause for sleep, resume at t_wake, record seg 2, stop & finalize.
        let sid1 = [0x11u8; 16];
        let sink1 = CanopusFsSink::new_with_epoch(ctx, fs_ptr, FixedSpace(32 * 1024 * 1024), sid1, t0).unwrap();
        pipe.start(sink1).unwrap();

        let mut raw = [0u8; 640];
        for i in 0..320 {
            let s = (i as u16).to_le_bytes();
            raw[2 * i] = s[0];
            raw[2 * i + 1] = s[1];
        }
        unsafe { af_capture_callback(raw.as_mut_ptr(), 640); }
        pipe.poll_drain().unwrap();
        pipe.pause_for_sleep().unwrap();

        pipe.resume_from_sleep_at(t_wake).unwrap();
        unsafe { af_capture_callback(raw.as_mut_ptr(), 640); }
        pipe.poll_drain().unwrap();
        pipe.stop_and_finalize(REASON_NORMAL).unwrap();

        // Active flat filenames must be preserved for Session 1 before rotation.
        assert_eq!(pipe.status().segment_count, 2);
        assert_eq!(pipe.status().written_frames, 640);
        assert!(cfs.exists(b"1.wav\0"));
        assert!(cfs.exists(b"2.wav\0"));
        assert!(cfs.exists(b"idx_1.bin\0"));
        assert!(cfs.exists(b"seg_times.bin\0"));
        assert_eq!(pending_wav_count(&cfs), 2);

        // Session 2 starts while Session 1 is STILL unsynced (previously failed with SessionMismatch!).
        let sid2 = [0x22u8; 16];
        let sink2 = CanopusFsSink::new_with_epoch(ctx, fs_ptr, FixedSpace(32 * 1024 * 1024), sid2, t_s2).unwrap();
        pipe.start(sink2).unwrap();
        assert_eq!(pipe.status().segment_count, 0);
        assert_eq!(pipe.status().written_frames, 0);
        unsafe { af_capture_callback(raw.as_mut_ptr(), 640); }
        pipe.poll_drain().unwrap();
        pipe.stop_and_finalize(REASON_NORMAL).unwrap();

        // Session 1 rotated to archive slot 1; Session 2 uses active flat filenames.
        assert!(cfs.exists(b"a1_1.wav\0"));
        assert!(cfs.exists(b"a1_2.wav\0"));
        assert!(cfs.exists(b"a1_idx_1.bin\0"));
        assert!(cfs.exists(b"a1_times.bin\0"));
        assert!(cfs.exists(b"1.wav\0"));
        assert!(cfs.exists(b"idx_1.bin\0"));
        assert_eq!(pending_wav_count(&cfs), 3);

        // FsBackend lists oldest-first across archive slot 1 + active session with real wall-clock timestamps.
        let mut store = SnapshotStore::new();
        let peer = crate::consent::Identity { device: [1; 16], plugin: [2; 16], pairing_generation: 1 };
        let mut backend = FsBackend::new(&mut store, &cfs, true, 1, 1000, Some(peer), (0, 0))
            .with_auto_reclaim(true);
        backend.refresh_snapshot().unwrap();
        let empty = Entry { id: [0; 16], session: [0; 16], seq: 0, start_ms: 0, duration_ms: 0, bytes: 0, interrupted: false };
        let mut page = [empty; 4];
        let (cnt, next) = backend.list(0, &mut page).unwrap();
        assert_eq!(cnt, 3);
        assert_eq!(next, 0);
        assert_eq!((page[0].session, page[0].seq, page[0].start_ms), (sid1, 1, t0));
        assert_eq!((page[1].session, page[1].seq, page[1].start_ms), (sid1, 2, t_wake));
        assert_eq!((page[2].session, page[2].seq, page[2].start_ms), (sid2, 1, t_s2));

        // Commit both archived segments -> archive slot 1 cleans up completely!
        for e in &page[..2] {
            let (hash, mlen) = backend.manifest_info(&e.id).unwrap();
            let mut mbuf = [0u8; 256];
            let got = backend.manifest_read(&e.id, &hash, 0, &mut mbuf).unwrap();
            assert_eq!(got, mlen as usize);
            // Verify real start_ms is encoded inside CBOR manifest bytes as well.
            let expected_ts_be = e.start_ms.to_be_bytes();
            assert!(mbuf[..got].windows(8).any(|w| w == expected_ts_be));
            let mut wav_head = [0u8; 4];
            assert_eq!(backend.read_sealed(&e.id, &hash, 1, 0, &mut wav_head).unwrap(), 4);
            assert_eq!(&wav_head, b"RIFF");
            backend.commit(&e.id, &hash).unwrap();
        }
        assert!(!cfs.exists(b"a1_1.wav\0"));
        assert!(!cfs.exists(b"a1_2.wav\0"));
        assert!(!cfs.exists(b"a1_idx_1.bin\0"));
        assert!(!cfs.exists(b"a1_idx_2.bin\0"));
        assert!(!cfs.exists(b"a1_idx_3.bin\0"));
        assert!(!cfs.exists(b"a1_times.bin\0"));
        assert_eq!(pending_wav_count(&cfs), 1);

        // Commit active Session 2 segment -> pending count reaches 0.
        let (h2, _) = backend.manifest_info(&page[2].id).unwrap();
        backend.commit(&page[2].id, &h2).unwrap();
        assert!(!cfs.exists(b"1.wav\0"));
        assert_eq!(pending_wav_count(&cfs), 0);

        // Session 3 starts when Session 2 has 0 WAVs left -> removes old idx without creating archive slot.
        let sid3 = [0x33u8; 16];
        let sink3 = CanopusFsSink::new_with_epoch(ctx, fs_ptr, FixedSpace(32 * 1024 * 1024), sid3, t_s2 + 10_000).unwrap();
        assert!(!cfs.exists(b"a1_idx_1.bin\0"));
        assert!(!cfs.exists(b"a2_idx_1.bin\0"));
        pipe.start(sink3).unwrap();
        unsafe { af_capture_callback(raw.as_mut_ptr(), 640); }
        pipe.poll_drain().unwrap();
        pipe.stop_and_finalize(REASON_NORMAL).unwrap();
        assert!(cfs.exists(b"1.wav\0"));
        assert_eq!(pending_wav_count(&cfs), 1);
    }

    #[test]
    fn missing_time_warns_after_seal_and_preserves_audio_for_export() {
        use crate::sender::{Backend, Entry, FsBackend, SnapshotStore};
        let _g = lock_mic();
        for failures in [3, 2] {
            let host = HostCanopusFs::new();
            host.time_failures.set(failures);
            let vtable = HostCanopusFs::vtable();
            let ctx = (&host as *const HostCanopusFs).cast::<ContextV1>();
            let fs = CanopusFs::new(ctx, &vtable);
            let mut pipe = CapturePipeline::new(MicCapture::with_ops(FakeMicOps), DEFAULT_RESERVE_BYTES);
            let sink = CanopusFsSink::new_with_epoch(ctx, &vtable, FixedSpace(32 * 1024 * 1024), [7; 16], 1000).unwrap();
            pipe.start(sink).unwrap();
            pipe.set_current_epoch_ms(1100);
            let pcm = [0x51u8; 640];
            unsafe { af_capture_callback(pcm.as_ptr().cast_mut(), 640); }
            pipe.poll_drain().unwrap();
            pipe.stop_and_finalize(REASON_NORMAL).unwrap();
            assert_eq!(host.time_failures.get(), 0);
            assert_eq!(&host.files.borrow()["1.wav"][44..], pcm);
            assert!(fs.exists(b"idx_2.bin\0"));
            let mut store = SnapshotStore::new();
            let mut backend = FsBackend::new(&mut store, &fs, true, 1, 1000, None, (0, 0));
            let mut page = [Entry { id: [0; 16], session: [0; 16], seq: 0, start_ms: 0, duration_ms: 0, bytes: 0, interrupted: false }; 4];
            assert_eq!(backend.list(0, &mut page), Ok((1, 0)));
            assert_eq!(page[0].start_ms, if failures == 3 { 0 } else { 1100 });
            let mut buf = [0; 48];
            let line = crate::ui::format_space_line(&crate::ui::snapshot(), &mut buf);
            assert_eq!(line.contains("Time missing"), failures == 3, "{line}");
            TIME_MISSING.store(false, Ordering::Release);
            restore_time_warning(&fs);
            assert_eq!(time_missing(), failures == 3);
            assert!(fs.exists(b"1.wav\0"));
        }
    }

    #[test]
    fn canopus_sink_with_clock_callback_records_dynamic_segment_timestamps() {
        use core::sync::atomic::{AtomicU64, Ordering};
        use crate::storage::{load_segment_times, CanopusFs};

        static TEST_CLOCK: AtomicU64 = AtomicU64::new(0);
        fn read_clock() -> u64 {
            TEST_CLOCK.load(Ordering::Acquire)
        }

        let _g = lock_mic();
        let host_fs = HostCanopusFs::new();
        let vtable = HostCanopusFs::vtable();
        let ctx = (&host_fs as *const HostCanopusFs).cast::<ContextV1>();
        let fs_ptr = &vtable as *const CanopusFsObj;
        let cfs = CanopusFs::new(ctx, fs_ptr);

        TEST_CLOCK.store(1_710_000_000_000, Ordering::Release);
        let mut pipe = CapturePipeline::new(MicCapture::with_ops(FakeMicOps), DEFAULT_RESERVE_BYTES);
        let sink = CanopusFsSink::new(ctx, fs_ptr, FixedSpace(32 * 1024 * 1024), [0x44; 16])
            .unwrap()
            .with_clock(read_clock);
        pipe.start(sink).unwrap();

        let raw = [0u8; 640];
        unsafe { af_capture_callback(raw.as_ptr().cast_mut(), 640); }
        pipe.poll_drain().unwrap();
        pipe.pause_for_sleep().unwrap();

        TEST_CLOCK.store(1_710_003_600_000, Ordering::Release);
        pipe.resume_from_sleep().unwrap();
        unsafe { af_capture_callback(raw.as_ptr().cast_mut(), 640); }
        pipe.poll_drain().unwrap();
        pipe.stop_and_finalize(REASON_NORMAL).unwrap();

        let mut times = [(1u64, 0u64), (2u64, 0u64)];
        load_segment_times(&cfs, 0, &mut times).unwrap();
        assert_eq!(times[0].1, 1_710_000_000_000);
        assert_eq!(times[1].1, 1_710_003_600_000);
    }

    #[test]
    fn canopus_sink_with_clock_updates_empty_open_segment_and_handles_concurrent_reclaim() {
        use core::sync::atomic::{AtomicU64, Ordering};
        use crate::sender::{Backend, Entry, FsBackend, SnapshotStore};
        use crate::storage::{load_segment_times, pending_wav_count, CanopusFs};

        static EMPTY_SEG_CLOCK: AtomicU64 = AtomicU64::new(0);
        fn read_clock2() -> u64 {
            EMPTY_SEG_CLOCK.load(Ordering::Acquire)
        }

        let _g = lock_mic();
        let host_fs = HostCanopusFs::new();
        let vtable = HostCanopusFs::vtable();
        let ctx = (&host_fs as *const HostCanopusFs).cast::<ContextV1>();
        let fs_ptr = &vtable as *const CanopusFsObj;
        let cfs = CanopusFs::new(ctx, fs_ptr);

        // 1. Start at T0 (opens empty segment 1), pause BEFORE any PCM arrives, sleep +6h, resume, then write PCM.
        let t0 = 1_715_000_000_000u64;
        let t_wake = t0 + 21_600_000;
        EMPTY_SEG_CLOCK.store(t0, Ordering::Release);
        let mut pipe = CapturePipeline::new(MicCapture::with_ops(FakeMicOps), DEFAULT_RESERVE_BYTES);
        let sink = CanopusFsSink::new(ctx, fs_ptr, FixedSpace(32 * 1024 * 1024), [0x66; 16])
            .unwrap()
            .with_clock(read_clock2);
        pipe.start(sink).unwrap();
        pipe.pause_for_sleep().unwrap();

        EMPTY_SEG_CLOCK.store(t_wake, Ordering::Release);
        pipe.resume_from_sleep().unwrap();

        let raw = [0x12u8; 640];
        unsafe { af_capture_callback(raw.as_ptr().cast_mut(), 640); }
        pipe.poll_drain().unwrap();
        pipe.pause_for_sleep().unwrap(); // seals segment 1

        // 2. While session is STILL active, FsBackend syncs & auto-reclaims 1.wav!
        assert!(cfs.exists(b"1.wav\0"));
        let mut store = SnapshotStore::new();
        let peer = crate::consent::Identity { device: [1; 16], plugin: [2; 16], pairing_generation: 1 };
        let mut backend = FsBackend::new(&mut store, &cfs, true, 1, 1000, Some(peer), (0, 0))
            .with_auto_reclaim(true);
        backend.refresh_snapshot().unwrap();
        let empty = Entry { id: [0; 16], session: [0; 16], seq: 0, start_ms: 0, duration_ms: 0, bytes: 0, interrupted: false };
        let mut page = [empty; 4];
        let (cnt, _) = backend.list(0, &mut page).unwrap();
        assert_eq!(cnt, 1);
        assert_eq!(page[0].start_ms, t_wake);
        let (h1, _) = backend.manifest_info(&page[0].id).unwrap();
        backend.commit(&page[0].id, &h1).unwrap();
        assert!(!cfs.exists(b"1.wav\0"));

        // 3. Recording continues into segment 2 and finalizes cleanly even though 1.wav was deleted!
        let t_seg2 = t_wake + 60_000;
        EMPTY_SEG_CLOCK.store(t_seg2, Ordering::Release);
        pipe.resume_from_sleep().unwrap();
        unsafe { af_capture_callback(raw.as_ptr().cast_mut(), 640); }
        pipe.poll_drain().unwrap();
        pipe.stop_and_finalize(REASON_NORMAL).unwrap();

        assert!(cfs.exists(b"2.wav\0"));
        assert_eq!(pending_wav_count(&cfs), 1);

        let mut times = [(1u64, 0u64), (2u64, 0u64)];
        load_segment_times(&cfs, 0, &mut times).unwrap();
        assert_eq!(times[0].1, t_wake);
        assert_eq!(times[1].1, t_seg2);

        // FsBackend skips reclaimed 1.wav and lists only 2.wav with real timestamp t_seg2.
        backend.refresh_snapshot().unwrap();
        let (cnt2, _) = backend.list(0, &mut page).unwrap();
        assert_eq!(cnt2, 1);
        assert_eq!(page[0].seq, 2);
        assert_eq!(page[0].start_ms, t_seg2);
    }
}
