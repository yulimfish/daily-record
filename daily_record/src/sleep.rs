//! Q66CN 4.100.179 firmware sleep-state detection and capture auto-pause controller.
//!
//! Reads the firmware sleep status maintained by `topic_algo_sleep_cb` (`0x0C6D_3C22`)
//! at `ALGO_SLEEP_STATUS_ADDR` (`0x200C_1BA4 + 0x80 = 0x200C_1C24`) strictly inside
//! `daily_record` without modifying upstream Canopus.
//!
//! Safety invariants:
//! - Only binds on target `xiaomi-band-11-4.100.179` (`vela_ap.bin` SHA-256
//!   `307adabe0ff61c77be73d045a8260e279cddd131c7a535a2678eb34199278a2b`).
//! - Before reading `ALGO_SLEEP_STATUS_ADDR`, verifies the Thumb-2 prologues of
//!   `algo_sleep_status_change_cb` (`0x0C61_C640`) and the `algo_sleep_status_get`
//!   caller (`0x0C6C_D96C`) via the cached flash data alias (`0x2C00_0000`).
//! - Fails closed on host or mismatched firmware (`UnsupportedTarget` / `FirmwareMismatch`).

/// Q66CN 4.100.179 (`user-4.100.179-cn-202609302100`) verified sleep-state addresses.
pub mod q66cn_179 {
    pub const TARGET_ID: &str = "xiaomi-band-11-4.100.179";
    pub const FLASH_DATA_DELTA: usize = 0x2000_0000;

    /// `algo_sleep_status` byte inside global MiWear state (`0x200C_1BA4 + 128`).
    /// Updated by `topic_algo_sleep_cb` (`0x0C6D_3C22`) from the `algo_sleep` uORB topic.
    pub const ALGO_SLEEP_STATUS_ADDR: usize = 0x200C_1C24;

    /// 4-byte aligned Thumb-2 firmware functions referencing `ALGO_SLEEP_STATUS_ADDR`.
    pub const ALGO_SLEEP_STATUS_CHANGE_CB_ENTRY: usize = 0x0C61_C640;
    pub const ALGO_SLEEP_STATUS_GET_CALLER_ENTRY: usize = 0x0C6C_D96C;

    pub const ALGO_SLEEP_STATUS_CHANGE_CB_PROLOGUE: u32 = 0x47F0_E92D;
    pub const ALGO_SLEEP_STATUS_GET_CALLER_PROLOGUE: u32 = 0xB082_B5B0;
}

/// Firmware sleep status values observed in `vela_ap.bin` (`0x2CA3_C228` table).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SleepStatus {
    Unknown = 0,
    Sleeping = 1,
    SleepingReal = 2,
    Awake = 3,
}

impl SleepStatus {
    pub const fn from_raw(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Unknown),
            1 => Some(Self::Sleeping),
            2 => Some(Self::SleepingReal),
            3 => Some(Self::Awake),
            _ => None,
        }
    }

    pub const fn is_sleeping(self) -> bool {
        matches!(self, Self::Sleeping | Self::SleepingReal)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SleepError {
    UnsupportedTarget,
    FirmwareMismatch,
    InvalidState(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SleepTransition {
    None,
    EnteredSleep(SleepStatus),
    WokeUp(SleepStatus),
}

pub trait SleepSource {
    fn probe(&self) -> Result<SleepStatus, SleepError>;
}

/// Production Q66CN 4.100.179 firmware sleep-state reader.
#[derive(Clone, Copy, Default)]
pub struct Q66cn179FirmwareSleep;

impl Q66cn179FirmwareSleep {
    pub const fn new() -> Self {
        Self
    }
}

#[cfg(all(target_arch = "arm", not(test)))]
fn verify_firmware_prologue(entry: usize, expected: u32) -> bool {
    let data_addr = entry.wrapping_add(q66cn_179::FLASH_DATA_DELTA);
    let actual = unsafe { core::ptr::read_volatile(data_addr as *const u32) };
    actual == expected
}

impl SleepSource for Q66cn179FirmwareSleep {
    #[cfg(all(target_arch = "arm", not(test)))]
    fn probe(&self) -> Result<SleepStatus, SleepError> {
        if option_env!("CANOPUS_TARGET_ID") != Some(q66cn_179::TARGET_ID) {
            return Err(SleepError::UnsupportedTarget);
        }
        if !verify_firmware_prologue(
            q66cn_179::ALGO_SLEEP_STATUS_CHANGE_CB_ENTRY,
            q66cn_179::ALGO_SLEEP_STATUS_CHANGE_CB_PROLOGUE,
        ) || !verify_firmware_prologue(
            q66cn_179::ALGO_SLEEP_STATUS_GET_CALLER_ENTRY,
            q66cn_179::ALGO_SLEEP_STATUS_GET_CALLER_PROLOGUE,
        ) {
            return Err(SleepError::FirmwareMismatch);
        }
        let raw = unsafe { core::ptr::read_volatile(q66cn_179::ALGO_SLEEP_STATUS_ADDR as *const u8) };
        SleepStatus::from_raw(raw).ok_or(SleepError::InvalidState(raw))
    }

    #[cfg(any(not(target_arch = "arm"), test))]
    fn probe(&self) -> Result<SleepStatus, SleepError> {
        Err(SleepError::UnsupportedTarget)
    }
}

/// Tracks sleep-state transitions and tells the capture owner when to pause or resume.
pub struct SleepController<S: SleepSource = Q66cn179FirmwareSleep> {
    source: S,
    last_status: SleepStatus,
    sleeping: bool,
}

impl<S: SleepSource> SleepController<S> {
    pub const fn new(source: S) -> Self {
        Self {
            source,
            last_status: SleepStatus::Unknown,
            sleeping: false,
        }
    }

    pub const fn last_status(&self) -> SleepStatus {
        self.last_status
    }

    pub const fn is_sleeping(&self) -> bool {
        self.sleeping
    }

    pub fn reset(&mut self) {
        self.last_status = SleepStatus::Unknown;
        self.sleeping = false;
    }

    pub fn poll(&mut self) -> Result<SleepTransition, SleepError> {
        let status = self.source.probe()?;
        self.last_status = status;
        if status == SleepStatus::Unknown {
            return Ok(SleepTransition::None);
        }
        let now_sleeping = status.is_sleeping();
        let transition = match (self.sleeping, now_sleeping) {
            (false, true) => SleepTransition::EnteredSleep(status),
            (true, false) => SleepTransition::WokeUp(status),
            _ => SleepTransition::None,
        };
        self.sleeping = now_sleeping;
        Ok(transition)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;

    struct MockSleepSource {
        next: Cell<Result<SleepStatus, SleepError>>,
    }

    impl MockSleepSource {
        fn new(initial: SleepStatus) -> Self {
            Self {
                next: Cell::new(Ok(initial)),
            }
        }

        fn set(&self, val: Result<SleepStatus, SleepError>) {
            self.next.set(val);
        }
    }

    impl SleepSource for MockSleepSource {
        fn probe(&self) -> Result<SleepStatus, SleepError> {
            self.next.get()
        }
    }

    #[test]
    fn sleep_status_enum_maps_firmware_values() {
        assert_eq!(SleepStatus::from_raw(0), Some(SleepStatus::Unknown));
        assert_eq!(SleepStatus::from_raw(1), Some(SleepStatus::Sleeping));
        assert_eq!(SleepStatus::from_raw(2), Some(SleepStatus::SleepingReal));
        assert_eq!(SleepStatus::from_raw(3), Some(SleepStatus::Awake));
        assert_eq!(SleepStatus::from_raw(4), None);
        assert_eq!(SleepStatus::from_raw(255), None);

        assert!(!SleepStatus::Unknown.is_sleeping());
        assert!(SleepStatus::Sleeping.is_sleeping());
        assert!(SleepStatus::SleepingReal.is_sleeping());
        assert!(!SleepStatus::Awake.is_sleeping());
    }

    #[test]
    fn host_q66cn_179_sleep_backend_fails_closed() {
        let src = Q66cn179FirmwareSleep::new();
        assert_eq!(src.probe(), Err(SleepError::UnsupportedTarget));
    }

    #[test]
    fn controller_emits_transitions_only_on_sleep_wake_edges() {
        let src = MockSleepSource::new(SleepStatus::Unknown);
        let mut ctrl = SleepController::new(src);

        assert_eq!(ctrl.poll(), Ok(SleepTransition::None));
        assert!(!ctrl.is_sleeping());

        ctrl.source.set(Ok(SleepStatus::Sleeping));
        assert_eq!(
            ctrl.poll(),
            Ok(SleepTransition::EnteredSleep(SleepStatus::Sleeping))
        );
        assert!(ctrl.is_sleeping());

        // Transitioning Sleeping -> SleepingReal stays sleeping without re-emitting EnteredSleep.
        ctrl.source.set(Ok(SleepStatus::SleepingReal));
        assert_eq!(ctrl.poll(), Ok(SleepTransition::None));
        assert_eq!(ctrl.last_status(), SleepStatus::SleepingReal);
        assert!(ctrl.is_sleeping());

        // Waking up emits WokeUp.
        ctrl.source.set(Ok(SleepStatus::Unknown));
        assert_eq!(ctrl.poll(), Ok(SleepTransition::None));
        assert!(ctrl.is_sleeping());
        ctrl.source.set(Ok(SleepStatus::Awake));
        assert_eq!(
            ctrl.poll(),
            Ok(SleepTransition::WokeUp(SleepStatus::Awake))
        );
        assert!(!ctrl.is_sleeping());

        // Re-entering real sleep emits EnteredSleep again.
        ctrl.source.set(Ok(SleepStatus::SleepingReal));
        assert_eq!(
            ctrl.poll(),
            Ok(SleepTransition::EnteredSleep(SleepStatus::SleepingReal))
        );
        assert!(ctrl.is_sleeping());

        // Errors preserve previous state without panicking.
        ctrl.source.set(Err(SleepError::InvalidState(99)));
        assert_eq!(ctrl.poll(), Err(SleepError::InvalidState(99)));
        assert!(ctrl.is_sleeping());
    }
}
