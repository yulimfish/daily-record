use daily_record_core::session::{Controller, Error, State};

#[test]
fn unsupported_capture_never_starts() {
    let mut c = Controller::new(false, false);
    assert_eq!(c.start(), Err(Error::CaptureUnavailable));
    assert_eq!(c.state(), State::Idle);
}

#[test]
fn background_guarantee_required_before_start() {
    let mut c = Controller::new(true, false);
    assert_eq!(c.start(), Err(Error::BackgroundUnavailable));
    assert_eq!(c.state(), State::Idle);
}

#[test]
fn repeated_start_reuses_active_session() {
    let mut c = Controller::new(true, true);
    let id = c.start().unwrap();
    assert_eq!(c.start(), Ok(id));
    c.frames(id, 1).unwrap();
    assert_eq!(c.start(), Ok(id));
    assert_eq!(c.received_frames(), 1);
}

#[test]
fn cancelling_start_rejects_late_frames_until_close() {
    let mut c = Controller::new(true, true);
    let generation = c.start().unwrap();
    assert_eq!(c.state(), State::Starting);
    c.stop();
    assert_eq!(c.state(), State::Closing);
    assert_eq!(c.frames(generation, 4), Err(Error::InvalidState));
    assert_eq!(c.start(), Err(Error::InvalidState));
    c.closed(generation).unwrap();
    assert_eq!(c.state(), State::Interrupted);
    let next = c.start().unwrap();
    assert_ne!(next, generation);
    assert_eq!(c.frames(generation, 1), Err(Error::Stale));
    c.frames(next, 12).unwrap();
    assert_eq!(c.state(), State::Recording);
    assert_eq!(c.received_frames(), 12);
}

#[test]
fn stop_waits_for_capture_close_and_received_frames_to_be_persisted() {
    let mut c = Controller::new(true, true);
    let generation = c.start().unwrap();
    c.frames(generation, 10).unwrap();
    c.stop();
    assert_eq!(c.closed(generation), Err(Error::PendingDrain));
    assert_eq!(c.state(), State::Closing);
    assert_eq!(c.persisted(generation, 11), Err(Error::InvalidState));
    c.persisted(generation, 10).unwrap();
    c.closed(generation).unwrap();
    assert_eq!(c.state(), State::Stopped);
    assert_eq!(c.persisted_frames(), 10);
}

#[test]
fn write_failure_marks_the_unpersisted_tail_as_interrupted() {
    let mut c = Controller::new(true, true);
    let generation = c.start().unwrap();
    c.frames(generation, 10).unwrap();
    c.persisted(generation, 4).unwrap();
    c.interrupt(generation).unwrap();
    assert_eq!(c.state(), State::Closing);
    c.closed(generation).unwrap();
    assert_eq!(c.state(), State::Interrupted);
    assert_eq!(c.unpersisted_frames(), 6);
    assert_eq!(c.persisted_frames(), 4);
}
