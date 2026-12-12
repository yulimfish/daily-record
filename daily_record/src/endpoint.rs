//! Serialized callback path shared by the device and host tests. No outbox is
//! retained: busy sends are retried by replaying the request. A trusted backend
//! must supply an authenticated connection generation on every callback.
use crate::consent::Identity;
use crate::sender::{Backend, Sender};

pub trait Transport {
    fn listening(&mut self) -> bool;
    fn generation(&self) -> Option<u64>;
    fn send(&mut self, frame: &[u8]) -> i32;
}

pub struct Endpoint {
    sender: Sender,
}

impl Endpoint {
    pub const fn new() -> Self {
        Self { sender: Sender::new() }
    }

    pub fn disconnected<B: Backend>(&mut self, backend: &mut B) {
        self.sender.revoke(backend);
    }

    #[allow(dead_code)]
    pub fn allow_session(&mut self, session: [u8; 16], identity: Identity) {
        self.sender.allow_session(session, identity);
    }

    #[allow(dead_code)]
    pub fn stop_session(&mut self, last_seq: u64) {
        self.sender.stop_session(last_seq);
    }

    pub fn revoke_consent<B: Backend>(&mut self, backend: &mut B) {
        self.sender.revoke_consent(backend);
    }

    pub fn on_message<B: Backend, T: Transport>(
        &mut self,
        backend: &mut B,
        transport: &mut T,
        event_generation: Option<u64>,
        kind: u32,
        data: &[u8],
    ) {
        if !transport.listening() {
            self.disconnected(backend);
            return;
        }
        let generation = transport.generation();
        if backend.verified()
            && (generation.is_none()
                || event_generation != generation
                || generation != Some(backend.generation()))
        {
            self.disconnected(backend);
            return;
        }
        if !backend.verified() {
            self.sender.reset_unverified(backend);
        }
        if kind != 2 || data.len() > 480 {
            return;
        }
        let mut response = [0u8; 480];
        let Some(n) = self.sender.handle(backend, data, &mut response) else {
            return;
        };
        if !transport.listening() || transport.generation() != generation {
            self.disconnected(backend);
            return;
        }
        if !self.sender.can_send(backend, &response[..n]) {
            return;
        }
        if !transport.listening() || transport.generation() != generation {
            self.disconnected(backend);
            return;
        }
        if matches!(response[3], 130..=133)
            && (!backend.verified() || generation != Some(backend.generation()))
        {
            self.disconnected(backend);
            return;
        }
        if transport.send(&response[..n]) == 1 {
            self.disconnected(backend);
        }
    }
}
