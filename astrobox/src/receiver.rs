#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disconnect_and_cancel_drop_old_responses() {
        let mut state = Receiver::new(9).unwrap();
        let request = state.hello().unwrap();
        state.disconnect();
        assert!(!state.accept(&Frame { opcode: 129, transfer: 9, request: request.request, segment: 0, offset: 0, flags: 0, payload: vec![0x84,1,0x19,1,0xc0,1,0xf5] }));
    }
    #[test]
    fn only_hello_is_allowed_without_proven_security() {
        let mut state = Receiver::new(1).unwrap();
        assert!(state.hello().is_ok());
        assert_eq!(state.sensitive_request(), Err("E_PEER_UNVERIFIED"));
    }
    #[test]
    fn accepts_only_correlated_canonical_caps_once() {
        let mut state = Receiver::new(5).unwrap();
        let request = state.hello().unwrap();
        let mut reply = Frame { opcode: 129, transfer: 4, request: request.request, segment: 0, offset: 0, flags: 0, payload: vec![0x84,1,0x19,1,0xc0,1,0xf4] };
        assert!(!state.accept(&reply));
        reply.transfer = 5;
        assert!(state.accept(&reply));
        assert!(!state.accept(&reply));
    }
}
use crate::{control, wire::Frame};

pub struct Receiver { transfer: u64, next: u32, pending: Option<u32>, connected: bool }
impl Receiver {
    pub fn new(transfer: u64) -> Option<Self> {
        (transfer != 0).then_some(Self { transfer, next: 1, pending: None, connected: true })
    }
    pub fn hello(&mut self) -> Result<Frame, &'static str> {
        if !self.connected || self.pending.is_some() { return Err("E_BUSY"); }
        let request = self.next;
        self.next = self.next.checked_add(1).ok_or("E_REHANDSHAKE")?;
        self.pending = Some(request);
        Ok(Frame { opcode: 1, transfer: self.transfer, request, segment: 0, offset: 0, flags: 0, payload: control::hello() })
    }
    pub fn sensitive_request(&self) -> Result<(), &'static str> { Err("E_PEER_UNVERIFIED") }
    pub fn disconnect(&mut self) { self.connected = false; self.pending = None; }
    pub fn accept(&mut self, frame: &Frame) -> bool {
        if !self.connected || frame.transfer != self.transfer || self.pending != Some(frame.request) || frame.segment != 0 || frame.offset != 0 || frame.flags != 0 { return false; }
        let valid = match frame.opcode { 129 => control::caps(&frame.payload).is_ok(), 255 => matches!(control::error(&frame.payload), Ok((1, _))), _ => false };
        if valid { self.pending = None; }
        valid
    }
}

