#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State { Idle, Starting, Recording, Closing, Stopped, Interrupted }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error { CaptureUnavailable, BackgroundUnavailable, InvalidState, Stale, EmptyFrames, Overflow, PendingDrain }

/// Pure session bookkeeping. Callers must obtain actual platform guarantees;
/// this controller does not grant permissions or open any microphone.
pub struct Controller {
    capture_available: bool,
    background_available: bool,
    state: State,
    generation: u64,
    received: u64,
    persisted: u64,
    interrupted: bool,
}

impl Controller {
    pub fn new(capture_available: bool, background_available: bool) -> Self {
        Self { capture_available, background_available, state: State::Idle, generation: 0, received: 0, persisted: 0, interrupted: false }
    }
    pub fn state(&self) -> State { self.state }
    pub fn received_frames(&self) -> u64 { self.received }
    pub fn persisted_frames(&self) -> u64 { self.persisted }
    pub fn unpersisted_frames(&self) -> u64 { self.received - self.persisted }
    pub fn start(&mut self) -> Result<u64, Error> {
        if matches!(self.state, State::Starting | State::Recording) { return Ok(self.generation); }
        if !matches!(self.state, State::Idle | State::Stopped | State::Interrupted) { return Err(Error::InvalidState); }
        if !self.capture_available { return Err(Error::CaptureUnavailable); }
        if !self.background_available { return Err(Error::BackgroundUnavailable); }
        self.generation = self.generation.checked_add(1).ok_or(Error::Overflow)?;
        self.received = 0;
        self.persisted = 0;
        self.interrupted = false;
        self.state = State::Starting;
        Ok(self.generation)
    }
    pub fn frames(&mut self, generation: u64, count: u64) -> Result<(), Error> {
        if generation != self.generation { return Err(Error::Stale); }
        if !matches!(self.state, State::Starting | State::Recording) { return Err(Error::InvalidState); }
        if count == 0 { return Err(Error::EmptyFrames); }
        self.received = self.received.checked_add(count).ok_or(Error::Overflow)?;
        self.state = State::Recording;
        Ok(())
    }
    pub fn stop(&mut self) {
        match self.state {
            State::Starting => { self.interrupted = true; self.state = State::Closing; }
            State::Recording => self.state = State::Closing,
            _ => {}
        }
    }
    /// Report the cumulative number of frames durably sealed by the sink.
    pub fn persisted(&mut self, generation: u64, frames: u64) -> Result<(), Error> {
        if generation != self.generation { return Err(Error::Stale); }
        if !matches!(self.state, State::Recording | State::Closing) || frames < self.persisted || frames > self.received { return Err(Error::InvalidState); }
        self.persisted = frames;
        Ok(())
    }
    /// Stop accepting new frames after an unrecoverable capture or write error.
    /// Closing still requires a real capture-close confirmation from the adapter.
    pub fn interrupt(&mut self, generation: u64) -> Result<(), Error> {
        if generation != self.generation { return Err(Error::Stale); }
        if !matches!(self.state, State::Starting | State::Recording | State::Closing) { return Err(Error::InvalidState); }
        self.interrupted = true;
        self.state = State::Closing;
        Ok(())
    }
    pub fn closed(&mut self, generation: u64) -> Result<(), Error> {
        if generation != self.generation { return Err(Error::Stale); }
        if self.state != State::Closing { return Err(Error::InvalidState); }
        if !self.interrupted && self.persisted != self.received { return Err(Error::PendingDrain); }
        self.state = if self.interrupted { State::Interrupted } else { State::Stopped };
        Ok(())
    }
}
