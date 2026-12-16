//! Synchronous, frame-aligned segmentation. The sink owns durable sealing and
//! recovery; a platform adapter must prove its own capacity and sync guarantees.

/// Provisional maximum sealed WAV size, including the container header.
pub const DEFAULT_SEGMENT_BUDGET_BYTES: u64 = 256 * 1024;

pub trait Sink {
    type Error;
    fn available(&mut self) -> Result<Option<u64>, Self::Error>;
    fn begin(&mut self, segment: u32, first_frame: u64) -> Result<(), Self::Error>;
    fn append(&mut self, bytes: &[u8]) -> Result<usize, Self::Error>;
    /// Must return success only after the segment and its metadata are durable.
    fn seal(&mut self, segment: u32, first_frame: u64, frames: u64) -> Result<(), Self::Error>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error { InvalidFormat, NoSpace, CapacityUnknown, Storage, WriteZero, Discontinuity, Closed, Overflow, QueueFull }

pub struct Recorder<S> {
    sink: S, segment_frames: u64, frame_bytes: usize, segment_reservation: u64,
    reserve: u64, segment: u32, first: u64, in_segment: u64,
    written: u64, persisted: u64, sealed: u32, segment_open: bool, failed: bool, stopped: bool,
    sealable_on_stop: bool,
}

/// Bounded copy queue between capture callbacks and the synchronous writer.
/// The owner must serialize calls and confirm capture is closed before `stop`.
pub struct BufferedRecorder<S> {
    recorder: Recorder<S>, queue: alloc::vec::Vec<u8>, max_bytes: usize,
    next: u64, fault: Option<Error>, outcome: Option<Result<(), Error>>,
}

impl<S: Sink> BufferedRecorder<S> {
    pub fn new(recorder: Recorder<S>, max_bytes: usize) -> Result<Self, Error> {
        if max_bytes < recorder.frame_bytes { return Err(Error::InvalidFormat); }
        let next = recorder.written_frames();
        Ok(Self { recorder, queue: alloc::vec::Vec::new(), max_bytes, next, fault: None, outcome: None })
    }
    pub fn push(&mut self, first: u64, bytes: &[u8]) -> Result<(), Error> {
        if self.fault.is_some() || self.outcome.is_some() { return Err(Error::Closed); }
        let issue = if first != self.next { Some(Error::Discontinuity) }
            else if bytes.is_empty() || bytes.len() % self.recorder.frame_bytes != 0 { Some(Error::InvalidFormat) }
            else if bytes.len() > self.max_bytes.saturating_sub(self.queue.len()) { Some(Error::QueueFull) }
            else { None };
        if let Some(issue) = issue { self.fault = Some(issue); return Err(issue); }
        let frames = (bytes.len() / self.recorder.frame_bytes) as u64;
        let Some(next) = self.next.checked_add(frames) else {
            self.fault = Some(Error::Overflow);
            return Err(Error::Overflow);
        };
        self.queue.extend_from_slice(bytes);
        self.next = next;
        Ok(())
    }
    pub fn drain(&mut self) -> Result<(), Error> {
        if self.outcome.is_some() { return Err(Error::Closed); }
        if !self.queue.is_empty() {
            if let Err(error) = self.recorder.accept(self.recorder.written_frames(), &self.queue) {
                // An accept failure is terminal and may have consumed a prefix.
                // Never replay that batch or overwrite its error with Closed.
                self.queue.clear();
                self.fault = Some(error); return Err(error);
            }
            self.queue.clear();
        }
        Ok(())
    }
    pub fn stop(&mut self) -> Result<(), Error> {
        if let Some(result) = self.outcome { return result; }
        let drain = self.drain();
        let result = match (self.recorder.stop(), self.fault) {
            (Ok(()) | Err(Error::Closed), Some(error)) => Err(error),
            (Ok(()), None) => drain,
            (Err(error), _) => Err(error),
        };
        self.outcome = Some(result);
        result
    }
    pub fn into_inner(self) -> Recorder<S> { self.recorder }
}

impl<S: Sink> Recorder<S> {
    /// The budget includes container overhead. Round the PCM portion down to a
    /// full frame; the residual capacity is never treated as audio.
    pub fn with_byte_budget(sink: S, budget: u64, frame_bytes: usize, overhead: u64, reserve: u64) -> Result<Self, Error> {
        if frame_bytes == 0 { return Err(Error::InvalidFormat); }
        let payload = budget.checked_sub(overhead).ok_or(Error::InvalidFormat)?;
        let frames = payload / frame_bytes as u64;
        if frames == 0 { return Err(Error::InvalidFormat); }
        let reservation = frames.checked_mul(frame_bytes as u64).and_then(|n| n.checked_add(overhead)).ok_or(Error::Overflow)?;
        Self::new(sink, frames, frame_bytes, reservation, reserve)
    }
    pub fn new(mut sink: S, segment_frames: u64, frame_bytes: usize, segment_reservation: u64, reserve: u64) -> Result<Self, Error> {
        if segment_frames == 0 || frame_bytes == 0 || segment_frames.checked_mul(frame_bytes as u64).ok_or(Error::Overflow)? > segment_reservation { return Err(Error::InvalidFormat); }
        Self::check_space(&mut sink, segment_reservation.checked_add(reserve).ok_or(Error::Overflow)?)?;
        sink.begin(1, 0).map_err(|_| Error::Storage)?;
        Ok(Self { sink, segment_frames, frame_bytes, segment_reservation, reserve, segment: 1, first: 0, in_segment: 0, written: 0, persisted: 0, sealed: 0, segment_open: true, failed: false, stopped: false, sealable_on_stop: false })
    }
    fn check_space(sink: &mut S, needed: u64) -> Result<(), Error> {
        match sink.available().map_err(|_| Error::Storage)? { None => Err(Error::CapacityUnknown), Some(n) if n < needed => Err(Error::NoSpace), Some(_) => Ok(()) }
    }
    pub fn written_frames(&self) -> u64 { self.written }
    pub fn persisted_frames(&self) -> u64 { self.persisted }
    pub fn segment_count(&self) -> u32 { self.sealed }
    pub fn sink(&self) -> &S { &self.sink }
    pub fn into_inner(self) -> S { self.sink }
    fn seal(&mut self) -> Result<(), Error> {
        self.sink.seal(self.segment, self.first, self.in_segment).map_err(|_| Error::Storage)?;
        self.persisted = self.written;
        self.sealed = self.segment;
        Ok(())
    }
    pub fn accept(&mut self, first_frame: u64, bytes: &[u8]) -> Result<(), Error> {
        if self.stopped || self.failed { return Err(Error::Closed); }
        let result = if first_frame != self.written { Err(Error::Discontinuity) }
            else if bytes.is_empty() || bytes.len() % self.frame_bytes != 0 { Err(Error::InvalidFormat) }
            else { self.write_frames(bytes) };
        if let Err(err) = result {
            self.failed = true;
            self.sealable_on_stop = matches!(err, Error::NoSpace | Error::CapacityUnknown | Error::Discontinuity | Error::InvalidFormat);
        }
        result
    }
    fn write_frames(&mut self, mut bytes: &[u8]) -> Result<(), Error> {
        while !bytes.is_empty() {
            if !self.segment_open {
                Self::check_space(&mut self.sink, self.segment_reservation.checked_add(self.reserve).ok_or(Error::Overflow)?)?;
                self.segment = self.segment.checked_add(1).ok_or(Error::Overflow)?;
                self.first = self.written;
                self.in_segment = 0;
                self.sink.begin(self.segment, self.first).map_err(|_| Error::Storage)?;
                self.segment_open = true;
            }
            let frames = ((bytes.len() / self.frame_bytes) as u64).min(self.segment_frames - self.in_segment) as usize;
            let nbytes = frames.checked_mul(self.frame_bytes).ok_or(Error::Overflow)?;
            Self::check_space(&mut self.sink, (nbytes as u64).checked_add(self.reserve).ok_or(Error::Overflow)?)?;
            let mut offset = 0;
            while offset < nbytes {
                let count = self.sink.append(&bytes[offset..nbytes]).map_err(|_| Error::Storage)?;
                if count == 0 { return Err(Error::WriteZero); }
                if count > nbytes - offset { return Err(Error::Storage); }
                offset += count;
                // Count only complete PCM frames, even if a short write splits one.
                let complete = offset / self.frame_bytes;
                let previously = (offset - count) / self.frame_bytes;
                let delta = (complete - previously) as u64;
                self.in_segment = self.in_segment.checked_add(delta).ok_or(Error::Overflow)?;
                self.written = self.written.checked_add(delta).ok_or(Error::Overflow)?;
            }
            if self.in_segment == self.segment_frames {
                self.seal()?;
                self.in_segment = 0;
                self.segment_open = false;
            }
            bytes = &bytes[nbytes..];
        }
        Ok(())
    }
    /// Seals any buffered frames in the active segment without permanently stopping
    /// the recorder, allowing subsequent `accept()` calls to open the next segment.
    pub fn seal_current_segment(&mut self) -> Result<(), Error> {
        if self.stopped || self.failed {
            return Err(Error::Closed);
        }
        if self.in_segment > 0 {
            if let Err(error) = self.seal() {
                self.failed = true;
                return Err(error);
            }
            self.in_segment = 0;
            self.segment_open = false;
        }
        Ok(())
    }
    pub fn stop(&mut self) -> Result<(), Error> {
        if self.stopped { return Ok(()); }
        if self.failed && !self.sealable_on_stop { return Err(Error::Closed); }
        if self.in_segment > 0 {
            if let Err(error) = self.seal() {
                self.failed = true;
                self.sealable_on_stop = false;
                return Err(error);
            }
            self.in_segment = 0;
            self.segment_open = false;
        }
        self.stopped = true;
        Ok(())
    }
}
