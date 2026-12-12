//! Host adapter. Until a trusted host security contract exists, only probing is allowed.
use std::sync::Mutex;
use crate::{astrobox::psys_host_v4::{canopusconnect::{self, Payload}, device}, receiver::Receiver, wire};

const MODULE: &str = "daily_record";
struct Active { address: String, receiver: Receiver, status: ProbeStatus }
static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeStatus { Waiting, Responded, Disconnected }

/// Future UI may call this to populate a device selector. Addresses are not identities.
pub async fn devices() -> Vec<device::DeviceInfo> { device::get_connected_device_list().await }

/// Start a non-sensitive probe. No caller can authorize a sensitive operation here.
pub async fn probe(address: String) -> Result<(), String> {
    let mut random = [0u8; 8];
    getrandom::fill(&mut random).map_err(|_| "E_RANDOM_UNAVAILABLE".to_string())?;
    let mut receiver = Receiver::new(u64::from_le_bytes(random)).ok_or("E_RANDOM_UNAVAILABLE")?;
    let request = receiver.hello().map_err(str::to_string)?;
    let bytes = wire::encode(&request).map_err(|_| "E_PROTOCOL".to_string())?;
    {
        let mut guard = ACTIVE.lock().map_err(|_| "E_INTERNAL")?;
        if guard.is_some() { return Err("E_BUSY".into()); }
        *guard = Some(Active { address: address.clone(), receiver, status: ProbeStatus::Waiting });
    }
    if let Err(e) = canopusconnect::listen(address.clone(), MODULE.into()).await {
        clear_matching(&address); return Err(e);
    }
    if let Err(e) = canopusconnect::send(address.clone(), MODULE.into(), Payload::Binary(bytes)).await {
        clear_matching(&address);
        let _ = canopusconnect::unlisten(address, MODULE.into()).await;
        return Err(e);
    }
    Ok(())
}

fn clear_matching(address: &str) {
    if let Ok(mut guard) = ACTIVE.lock() {
        if guard.as_ref().is_some_and(|a| a.address == address) { *guard = None; }
    }
}
pub fn status() -> Option<ProbeStatus> { ACTIVE.lock().ok()?.as_ref().map(|s| s.status) }
pub fn receive(address: &str, module: &str, payload: Payload) {
    if module != MODULE { return; }
    let Payload::Binary(bytes) = payload else { return; };
    let Ok(frame) = wire::decode(&bytes) else { return; };
    if let Ok(mut guard) = ACTIVE.lock() {
        if let Some(active) = guard.as_mut() {
            if active.address == address && active.receiver.accept(&frame) { active.status = ProbeStatus::Responded; }
        }
    }
}
pub async fn disconnect() {
    let address = ACTIVE.lock().ok().and_then(|mut state| {
        state.take().map(|mut active| { active.receiver.disconnect(); active.address })
    });
    if let Some(address) = address { let _ = canopusconnect::unlisten(address, MODULE.into()).await; }
}

/// Sensitive reads require a future audited host interface, unavailable in API v4.
pub fn request_recordings() -> Result<(), &'static str> { Err("E_PEER_UNVERIFIED") }

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    struct ActiveGuard;
    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            if let Ok(mut guard) = ACTIVE.lock() {
                *guard = None;
            }
        }
    }

    fn install_waiting(address: &str, transfer: u64) -> (std::sync::MutexGuard<'static, ()>, ActiveGuard, wire::Frame) {
        let lock = TEST_LOCK.lock().unwrap();
        *ACTIVE.lock().unwrap() = None;
        let mut receiver = Receiver::new(transfer).unwrap();
        let req = receiver.hello().unwrap();
        *ACTIVE.lock().unwrap() = Some(Active {
            address: address.to_string(),
            receiver,
            status: ProbeStatus::Waiting,
        });
        (lock, ActiveGuard, req)
    }

    #[test]
    fn request_recordings_is_fail_closed() {
        assert_eq!(request_recordings(), Err("E_PEER_UNVERIFIED"));
    }

    #[test]
    fn receive_filters_invalid_inputs_and_transitions_waiting_to_responded() {
        let (_lock, _guard, req) = install_waiting("AA:BB:CC:DD:EE:01", 42);
        assert_eq!(status(), Some(ProbeStatus::Waiting));

        let caps_bytes = wire::encode(&wire::Frame {
            opcode: 129,
            transfer: req.transfer,
            request: req.request,
            segment: 0,
            offset: 0,
            flags: 0,
            payload: vec![0x84, 1, 0x19, 1, 0xc0, 1, 0xf4],
        })
        .unwrap();

        // Wrong module ignored.
        receive("AA:BB:CC:DD:EE:01", "other_module", Payload::Binary(caps_bytes.clone()));
        assert_eq!(status(), Some(ProbeStatus::Waiting));

        // Non-binary payload ignored.
        receive("AA:BB:CC:DD:EE:01", MODULE, Payload::Text("caps".into()));
        assert_eq!(status(), Some(ProbeStatus::Waiting));

        // Bad wire frame (corrupted CRC / truncated) ignored.
        let mut bad_crc = caps_bytes.clone();
        *bad_crc.last_mut().unwrap() ^= 1;
        receive("AA:BB:CC:DD:EE:01", MODULE, Payload::Binary(bad_crc));
        receive("AA:BB:CC:DD:EE:01", MODULE, Payload::Binary(vec![0x44, 0x52, 1]));
        assert_eq!(status(), Some(ProbeStatus::Waiting));

        // Address mismatch ignored.
        receive("AA:BB:CC:DD:EE:99", MODULE, Payload::Binary(caps_bytes.clone()));
        assert_eq!(status(), Some(ProbeStatus::Waiting));

        // Matching address, module, binary CAPS response transitions Waiting -> Responded.
        receive("AA:BB:CC:DD:EE:01", MODULE, Payload::Binary(caps_bytes));
        assert_eq!(status(), Some(ProbeStatus::Responded));
    }

    #[test]
    fn receive_accepts_error_for_hello_and_ignores_unrelated_error_opcode() {
        let (_lock, _guard, req) = install_waiting("AA:BB:CC:DD:EE:02", 77);
        assert_eq!(status(), Some(ProbeStatus::Waiting));

        // ERROR(2, 2) does not match HELLO (opcode 1) and must leave status Waiting.
        let non_hello_err = wire::encode(&wire::Frame {
            opcode: 255,
            transfer: req.transfer,
            request: req.request,
            segment: 0,
            offset: 0,
            flags: 0,
            payload: vec![0x82, 2, 2],
        })
        .unwrap();
        receive("AA:BB:CC:DD:EE:02", MODULE, Payload::Binary(non_hello_err));
        assert_eq!(status(), Some(ProbeStatus::Waiting));

        // ERROR(1, 2) matches HELLO and transitions Waiting -> Responded.
        let hello_err = wire::encode(&wire::Frame {
            opcode: 255,
            transfer: req.transfer,
            request: req.request,
            segment: 0,
            offset: 0,
            flags: 0,
            payload: vec![0x82, 1, 2],
        })
        .unwrap();
        receive("AA:BB:CC:DD:EE:02", MODULE, Payload::Binary(hello_err));
        assert_eq!(status(), Some(ProbeStatus::Responded));
    }
}
