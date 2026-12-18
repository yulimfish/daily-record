//! Direct Q66CN 4.100.179 firmware microphone capture adapter.
//!
//! Calls `nuttx_audio_open/start/stop/close` -> `af_stream_*` directly inside
//! `daily_record` without adding audio capture services to upstream Canopus.
//!
//! Safety invariants:
//! - Only binds on target `xiaomi-band-11-4.100.179` (`vela_ap.bin` SHA-256
//!   `307adabe0ff61c77be73d045a8260e279cddd131c7a535a2678eb34199278a2b`).
//! - Before jumping to any raw address, verifies `af_thread` is initialized,
//!   all four Thumb-2 function prologues match via the cached flash data alias
//!   (`0x2C00_0000`), and `cfg_aud_input_path_cfg` matches `(1, 0x0005_0007)`.
//! - AudioFlinger invokes the DMA callback on `af_thread`, not the Canopus
//!   owner task; the callback only copies PCM16 bytes into a lock-free SPSC
//!   ring buffer and never touches Canopus FS or `Recorder`.
//! - `stop()` always stops and closes the firmware stream before releasing
//!   state; stale callbacks arriving after stop are dropped via `CAPTURING`.

use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicUsize, Ordering};

/// Default capture format matching `DESIGN.md` (16 kHz mono PCM16, 20 ms DMA half-buffer = 640 B).
pub const SAMPLE_RATE_HZ: u16 = 16_000;
pub const FRAME_MS: u16 = 20;
pub const CHANNELS: u16 = 1;
pub const CHANNEL_MAP_CH0: u32 = 1;
pub const SAMPLE_BITS: u8 = 16;
pub const MIC_VOLUME: u16 = 16;

/// Lock-free SPSC ring buffer capacity (power of 2; 32 KiB = ~1.02 s of 16 kHz / ~2.05 s of 8 kHz mono PCM16).
pub const RING_CAPACITY: usize = 32 * 1024;

/// Q66CN 4.100.179 (`user-4.100.179-cn-202609302100`) verified firmware addresses.
pub mod q66cn_179 {
    pub const TARGET_ID: &str = "xiaomi-band-11-4.100.179";
    pub const FLASH_DATA_DELTA: usize = 0x2000_0000;

    pub const AF_THREAD_HANDLE_ADDR: usize = 0x200F_3948;
    pub const CFG_AUD_INPUT_PATH_ADDR: usize = 0x2CB0_5EB0;
    pub const EXPECTED_INPUT_PATH: u32 = 1; // AUD_IO_PATH_INPUT_MIC
    pub const EXPECTED_MIC_MAP: u32 = 0x0005_0007;

    pub const NUTTX_AUDIO_OPEN_ENTRY: usize = 0x0C91_8A74;
    pub const NUTTX_AUDIO_CLOSE_ENTRY: usize = 0x0C91_8C0C;
    pub const NUTTX_AUDIO_START_ENTRY: usize = 0x0C91_8C60;
    pub const NUTTX_AUDIO_STOP_ENTRY: usize = 0x0C91_8CA8;

    pub const NUTTX_AUDIO_OPEN_PROLOGUE: u32 = 0x4606_B573;
    pub const NUTTX_AUDIO_CLOSE_PROLOGUE: u32 = 0x4604_B530;
    pub const NUTTX_AUDIO_START_PROLOGUE: u32 = 0x4605_B537;
    pub const NUTTX_AUDIO_STOP_PROLOGUE: u32 = 0x4605_B537;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicError {
    UnsupportedTarget,
    AudioFlingerNotReady,
    FirmwareMismatch,
    AlreadyRunning,
    ReleaseUnconfirmed,
    NotRunning,
    OpenFailed,
    StartFailed(u32),
    StopFailed(u32),
    CloseFailed(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MicStats {
    pub running: bool,
    pub buffered_bytes: usize,
    pub capacity_bytes: usize,
    pub callback_count: u32,
    pub received_bytes: u32,
    pub dropped_bytes: u32,
}

/// Binary layout expected by `nuttx_audio_open` (`0x0c918a74`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct NuttxAudioCfg {
    pub sample_rate: u16,
    pub frame_ms: u16,
    pub vol: u16,
    pub channel_num: u16,
    pub channel_map: u32,
    pub sample_bits: u8,
    pub device_type: u8, // 0 = INT_CODEC -> AUD_STREAM_USE_INT_CODEC (2)
    pub opttype: u8,     // 1 = CAPTURE -> AUD_STREAM_CAPTURE (1), io_path = 1
    pub _pad: u8,
    pub handler: AfStreamHandler,
}

pub type AfStreamHandler = unsafe extern "C" fn(buf: *mut u8, len: u32) -> u32;

/// Lock-free single-producer (af_thread) / single-consumer (Canopus owner task) ring buffer.
struct SpscRing<const N: usize> {
    buf: UnsafeCell<[u8; N]>,
    head: AtomicUsize, // consumer read cursor
    tail: AtomicUsize, // producer write cursor
}

unsafe impl<const N: usize> Sync for SpscRing<N> {}

impl<const N: usize> SpscRing<N> {
    pub const fn new() -> Self {
        assert!(N.is_power_of_two() && N >= 2);
        Self {
            buf: UnsafeCell::new([0u8; N]),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    pub fn reset(&self) {
        self.head.store(0, Ordering::Release);
        self.tail.store(0, Ordering::Release);
    }

    pub fn len(&self) -> usize {
        let tail = self.tail.load(Ordering::Acquire);
        let head = self.head.load(Ordering::Acquire);
        tail.wrapping_sub(head)
    }

    /// Producer side (called from `af_thread` DMA callback).
    /// Drops incoming bytes beyond free space and returns `(written, dropped)`.
    pub fn push(&self, src: &[u8]) -> (usize, usize) {
        let mask = N - 1;
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        let used = tail.wrapping_sub(head);
        let avail = N.saturating_sub(used);
        let raw_write = src.len().min(avail);
        // On truncation, keep writes aligned to 2-byte PCM16 sample boundaries
        // so subsequent samples never suffer byte-swap corruption.
        let to_write = if raw_write < src.len() { raw_write & !1 } else { raw_write };
        if to_write > 0 {
            let start = tail & mask;
            let first = to_write.min(N - start);
            unsafe {
                let dst = self.buf.get().cast::<u8>();
                core::ptr::copy_nonoverlapping(src.as_ptr(), dst.add(start), first);
                if to_write > first {
                    core::ptr::copy_nonoverlapping(src.as_ptr().add(first), dst, to_write - first);
                }
            }
            self.tail.store(tail.wrapping_add(to_write), Ordering::Release);
        }
        (to_write, src.len() - to_write)
    }

    /// Consumer side (called from Canopus owner task).
    pub fn pop(&self, dst: &mut [u8]) -> usize {
        let mask = N - 1;
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        let avail = tail.wrapping_sub(head);
        let to_read = dst.len().min(avail);
        if to_read > 0 {
            let start = head & mask;
            let first = to_read.min(N - start);
            unsafe {
                let src = self.buf.get().cast::<u8>();
                core::ptr::copy_nonoverlapping(src.add(start), dst.as_mut_ptr(), first);
                if to_read > first {
                    core::ptr::copy_nonoverlapping(src, dst.as_mut_ptr().add(first), to_read - first);
                }
            }
            self.head.store(head.wrapping_add(to_read), Ordering::Release);
        }
        to_read
    }
}

static RING: SpscRing<RING_CAPACITY> = SpscRing::new();
static RESERVED: AtomicBool = AtomicBool::new(false);
// Keep the slot reserved after a failed stop or close. Firmware may have
// consumed the handle even on error. Never dereference or close it again.
static UNCONFIRMED_HANDLE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static GENERATION: AtomicU32 = AtomicU32::new(0);
static READING: AtomicBool = AtomicBool::new(false);
static WRITING: AtomicBool = AtomicBool::new(false);
static CAPTURING: AtomicBool = AtomicBool::new(false);
static CB_COUNT: AtomicU32 = AtomicU32::new(0);
static CB_RECEIVED: AtomicU32 = AtomicU32::new(0);
static CB_DROPPED: AtomicU32 = AtomicU32::new(0);
static CB_DROPPED_PENDING: AtomicU32 = AtomicU32::new(0);

pub(crate) fn release_unconfirmed() -> bool {
    !UNCONFIRMED_HANDLE.load(Ordering::Acquire).is_null()
}

/// DMA half-buffer callback executed on BES `af_thread`.
pub unsafe extern "C" fn af_capture_callback(buf: *mut u8, len: u32) -> u32 {
    if len == 0 { return 0; }
    if WRITING.swap(true, Ordering::Acquire) {
        if CAPTURING.load(Ordering::Acquire) {
            CB_DROPPED.update(Ordering::AcqRel, Ordering::Acquire, |n| n.saturating_add(len));
            CB_DROPPED_PENDING.update(Ordering::AcqRel, Ordering::Acquire, |n| n.saturating_add(len));
        }
        return 0;
    }
    if !CAPTURING.load(Ordering::Acquire) {
        WRITING.store(false, Ordering::Release);
        return 0;
    }
    // Never slice a malformed DMA buffer.
    if buf.is_null() || len as usize > RING_CAPACITY {
        CB_DROPPED.update(Ordering::AcqRel, Ordering::Acquire, |n| n.saturating_add(len));
        CB_DROPPED_PENDING.update(Ordering::AcqRel, Ordering::Acquire, |n| n.saturating_add(len));
        WRITING.store(false, Ordering::Release);
        return 0;
    }
    let slice = core::slice::from_raw_parts(buf, len as usize);
    let (_written, dropped) = RING.push(slice);
    CB_COUNT.fetch_add(1, Ordering::Relaxed);
    CB_RECEIVED.fetch_add(len, Ordering::Relaxed);
    if dropped > 0 {
        let d = dropped as u32;
        CB_DROPPED.update(Ordering::AcqRel, Ordering::Acquire, |n| n.saturating_add(d));
        CB_DROPPED_PENDING.update(Ordering::AcqRel, Ordering::Acquire, |n| n.saturating_add(d));
    }
    WRITING.store(false, Ordering::Release);
    0
}

/// Low-level firmware backend trait so host tests can exercise the full lifecycle.
pub trait FirmwareMicOps {
    fn verify_firmware(&self) -> Result<(), MicError>;
    unsafe fn open(&self, cfg: &NuttxAudioCfg) -> *mut c_void;
    unsafe fn start(&self, handle: *mut c_void) -> u32;
    unsafe fn stop(&self, handle: *mut c_void) -> u32;
    unsafe fn close(&self, handle: *mut c_void) -> u32;
}

/// Real Q66CN 4.100.179 direct-firmware backend.
pub struct Q66cn179FirmwareMic;

impl Q66cn179FirmwareMic {
    pub const fn new() -> Self {
        Self
    }

    #[cfg(all(target_arch = "arm", target_os = "none"))]
    #[inline]
    fn target_matches() -> bool {
        match option_env!("CANOPUS_TARGET_ID") {
            Some(id) => id.as_bytes() == q66cn_179::TARGET_ID.as_bytes(),
            None => false,
        }
    }
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
impl FirmwareMicOps for Q66cn179FirmwareMic {
    fn verify_firmware(&self) -> Result<(), MicError> {
        if !Self::target_matches() {
            return Err(MicError::UnsupportedTarget);
        }
        unsafe {
            let af_thread = core::ptr::read_volatile(q66cn_179::AF_THREAD_HANDLE_ADDR as *const u32);
            if af_thread == 0 {
                return Err(MicError::AudioFlingerNotReady);
            }
            let check_prologue = |entry: usize, expected: u32| -> bool {
                let data_addr = entry + q66cn_179::FLASH_DATA_DELTA;
                core::ptr::read_volatile(data_addr as *const u32) == expected
            };
            if !check_prologue(q66cn_179::NUTTX_AUDIO_OPEN_ENTRY, q66cn_179::NUTTX_AUDIO_OPEN_PROLOGUE)
                || !check_prologue(q66cn_179::NUTTX_AUDIO_CLOSE_ENTRY, q66cn_179::NUTTX_AUDIO_CLOSE_PROLOGUE)
                || !check_prologue(q66cn_179::NUTTX_AUDIO_START_ENTRY, q66cn_179::NUTTX_AUDIO_START_PROLOGUE)
                || !check_prologue(q66cn_179::NUTTX_AUDIO_STOP_ENTRY, q66cn_179::NUTTX_AUDIO_STOP_PROLOGUE)
            {
                return Err(MicError::FirmwareMismatch);
            }
            let io_path = core::ptr::read_volatile(q66cn_179::CFG_AUD_INPUT_PATH_ADDR as *const u32);
            let mic_map = core::ptr::read_volatile((q66cn_179::CFG_AUD_INPUT_PATH_ADDR + 4) as *const u32);
            if io_path != q66cn_179::EXPECTED_INPUT_PATH || mic_map != q66cn_179::EXPECTED_MIC_MAP {
                return Err(MicError::FirmwareMismatch);
            }
        }
        Ok(())
    }

    unsafe fn open(&self, cfg: &NuttxAudioCfg) -> *mut c_void {
        type OpenFn = unsafe extern "C" fn(*const NuttxAudioCfg) -> *mut c_void;
        let f: OpenFn = core::mem::transmute(q66cn_179::NUTTX_AUDIO_OPEN_ENTRY | 1);
        f(cfg)
    }

    unsafe fn start(&self, handle: *mut c_void) -> u32 {
        type CtrlFn = unsafe extern "C" fn(*mut c_void) -> u32;
        let f: CtrlFn = core::mem::transmute(q66cn_179::NUTTX_AUDIO_START_ENTRY | 1);
        f(handle)
    }

    unsafe fn stop(&self, handle: *mut c_void) -> u32 {
        type CtrlFn = unsafe extern "C" fn(*mut c_void) -> u32;
        let f: CtrlFn = core::mem::transmute(q66cn_179::NUTTX_AUDIO_STOP_ENTRY | 1);
        f(handle)
    }

    unsafe fn close(&self, handle: *mut c_void) -> u32 {
        type CtrlFn = unsafe extern "C" fn(*mut c_void) -> u32;
        let f: CtrlFn = core::mem::transmute(q66cn_179::NUTTX_AUDIO_CLOSE_ENTRY | 1);
        f(handle)
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none")))]
impl FirmwareMicOps for Q66cn179FirmwareMic {
    fn verify_firmware(&self) -> Result<(), MicError> {
        Err(MicError::UnsupportedTarget)
    }
    unsafe fn open(&self, _cfg: &NuttxAudioCfg) -> *mut c_void { null_mut() }
    unsafe fn start(&self, _handle: *mut c_void) -> u32 { 1 }
    unsafe fn stop(&self, _handle: *mut c_void) -> u32 { 1 }
    unsafe fn close(&self, _handle: *mut c_void) -> u32 { 1 }
}

/// Owner-task microphone capture controller.
pub struct MicCapture<O: FirmwareMicOps = Q66cn179FirmwareMic> {
    ops: O,
    handle: *mut c_void,
    generation: Option<u32>,
}

impl MicCapture<Q66cn179FirmwareMic> {
    pub const fn new_q66cn_179() -> Self {
        Self::with_ops(Q66cn179FirmwareMic::new())
    }
}

impl<O: FirmwareMicOps> MicCapture<O> {
    pub const fn with_ops(ops: O) -> Self {
        Self { ops, handle: null_mut(), generation: None }
    }

    pub fn is_running(&self) -> bool {
        !self.handle.is_null() && CAPTURING.load(Ordering::Acquire)
    }

    pub fn start(&mut self) -> Result<(), MicError> {
        self.start_with_sample_rate(SAMPLE_RATE_HZ)
    }

    pub fn start_with_sample_rate(&mut self, sample_rate_hz: u16) -> Result<(), MicError> {
        if release_unconfirmed() { return Err(MicError::ReleaseUnconfirmed); }
        if !self.handle.is_null() || CAPTURING.load(Ordering::Acquire) {
            return Err(MicError::AlreadyRunning);
        }
        self.ops.verify_firmware()?;
        if RESERVED.swap(true, Ordering::AcqRel) {
            return Err(MicError::AlreadyRunning);
        }
        if WRITING.load(Ordering::Acquire) || READING.swap(true, Ordering::Acquire) {
            RESERVED.store(false, Ordering::Release);
            return Err(MicError::AlreadyRunning);
        }
        self.generation = None;
        let generation = GENERATION.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        RING.reset();
        READING.store(false, Ordering::Release);
        CB_COUNT.store(0, Ordering::Relaxed);
        CB_RECEIVED.store(0, Ordering::Relaxed);
        CB_DROPPED.store(0, Ordering::Relaxed);
        CB_DROPPED_PENDING.store(0, Ordering::Relaxed);

        let cfg = NuttxAudioCfg {
            sample_rate: sample_rate_hz,
            frame_ms: FRAME_MS,
            vol: MIC_VOLUME,
            channel_num: CHANNELS,
            channel_map: CHANNEL_MAP_CH0,
            sample_bits: SAMPLE_BITS,
            device_type: 0, // INT_CODEC
            opttype: 1,     // CAPTURE
            _pad: 0,
            handler: af_capture_callback,
        };

        let handle = unsafe { self.ops.open(&cfg) };
        if handle.is_null() {
            RESERVED.store(false, Ordering::Release);
            return Err(MicError::OpenFailed);
        }
        CAPTURING.store(true, Ordering::Release);
        let ret = unsafe { self.ops.start(handle) };
        if ret != 0 {
            CAPTURING.store(false, Ordering::Release);
            self.close_stream(handle, 0)?;
            return Err(MicError::StartFailed(ret));
        }
        self.generation = Some(generation);
        self.handle = handle;
        Ok(())
    }

    /// Drain captured PCM16 bytes from the SPSC ring buffer on the owner task.
    pub fn drain(&self, out: &mut [u8]) -> usize {
        if READING.swap(true, Ordering::Acquire) { return 0; }
        let n = if self.generation == Some(GENERATION.load(Ordering::Relaxed)) {
            RING.pop(out)
        } else { 0 };
        READING.store(false, Ordering::Release);
        n
    }

    /// Stop and close the firmware capture stream before returning.
    pub fn stop(&mut self) -> Result<(), MicError> {
        if self.handle.is_null() {
            return Err(MicError::NotRunning);
        }
        CAPTURING.store(false, Ordering::Release);
        let handle = core::mem::replace(&mut self.handle, null_mut());
        let stop_ret = unsafe { self.ops.stop(handle) };
        self.close_stream(handle, stop_ret)
    }

    fn close_stream(&self, handle: *mut c_void, stop_ret: u32) -> Result<(), MicError> {
        let close_ret = unsafe { self.ops.close(handle) };
        if stop_ret == 0 && close_ret == 0 {
            RESERVED.store(false, Ordering::Release);
            return Ok(());
        }
        UNCONFIRMED_HANDLE.store(handle, Ordering::Release);
        if stop_ret != 0 {
            Err(MicError::StopFailed(stop_ret))
        } else {
            Err(MicError::CloseFailed(close_ret))
        }
    }

    /// Returns and clears newly dropped byte count since the last check (soft overrun recovery).
    pub fn take_dropped_bytes(&self) -> u32 {
        CB_DROPPED_PENDING.swap(0, Ordering::AcqRel)
    }

    pub fn stats(&self) -> MicStats {
        MicStats {
            running: self.is_running(),
            buffered_bytes: RING.len(),
            capacity_bytes: RING_CAPACITY,
            callback_count: CB_COUNT.load(Ordering::Relaxed),
            received_bytes: CB_RECEIVED.load(Ordering::Relaxed),
            dropped_bytes: CB_DROPPED.load(Ordering::Acquire),
        }
    }
}

impl<O: FirmwareMicOps> Drop for MicCapture<O> {
    fn drop(&mut self) {
        if !self.handle.is_null() { let _ = self.stop(); }
    }
}

#[cfg(test)]
pub(crate) static MIC_GLOBAL_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) fn isolate_release_failure() -> impl Drop {
    // Both UI snapshots and capture tests observe the simulated device. Reset
    // before unlocking either, including when an assertion unwinds the test.
    struct Guard {
        _global: std::sync::MutexGuard<'static, ()>,
        _mic: std::sync::MutexGuard<'static, ()>,
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            UNCONFIRMED_HANDLE.store(null_mut(), Ordering::Release);
            RESERVED.store(false, Ordering::Release);
        }
    }
    Guard {
        _global: crate::GLOBAL_STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner()),
        _mic: MIC_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::AtomicUsize;

    fn lock_mic() -> std::sync::MutexGuard<'static, ()> {
        MIC_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    struct MockOps {
        verify: Result<(), MicError>,
        open_null: bool,
        start_ret: u32,
        stop_ret: u32,
        close_ret: u32,
        opened: AtomicUsize,
        started: AtomicUsize,
        stopped: AtomicUsize,
        closed: AtomicUsize,
    }

    impl MockOps {
        fn ok() -> Self {
            Self {
                verify: Ok(()),
                open_null: false,
                start_ret: 0,
                stop_ret: 0,
                close_ret: 0,
                opened: AtomicUsize::new(0),
                started: AtomicUsize::new(0),
                stopped: AtomicUsize::new(0),
                closed: AtomicUsize::new(0),
            }
        }
    }

    impl FirmwareMicOps for MockOps {
        fn verify_firmware(&self) -> Result<(), MicError> { self.verify }
        unsafe fn open(&self, cfg: &NuttxAudioCfg) -> *mut c_void {
            assert_eq!(cfg.sample_rate, 16_000);
            assert_eq!(cfg.frame_ms, 20);
            assert_eq!(cfg.channel_num, 1);
            assert_eq!(cfg.channel_map, 1);
            assert_eq!(cfg.sample_bits, 16);
            assert_eq!(cfg.device_type, 0);
            assert_eq!(cfg.opttype, 1);
            self.opened.fetch_add(1, Ordering::Relaxed);
            if self.open_null { null_mut() } else { 0x1234_5678usize as *mut c_void }
        }
        unsafe fn start(&self, _handle: *mut c_void) -> u32 {
            self.started.fetch_add(1, Ordering::Relaxed);
            self.start_ret
        }
        unsafe fn stop(&self, _handle: *mut c_void) -> u32 {
            self.stopped.fetch_add(1, Ordering::Relaxed);
            self.stop_ret
        }
        unsafe fn close(&self, _handle: *mut c_void) -> u32 {
            self.closed.fetch_add(1, Ordering::Relaxed);
            self.close_ret
        }
    }

    #[test]
    fn ring_wraparound_and_overflow_accounting() {
        let ring = SpscRing::<16>::new();
        assert_eq!(ring.push(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]), (10, 0));
        let mut out = [0u8; 6];
        assert_eq!(ring.pop(&mut out), 6);
        assert_eq!(out, [1, 2, 3, 4, 5, 6]);
        // 4 bytes remain, 12 bytes free -> push 14 wraps around and drops 2
        assert_eq!(ring.push(&[11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24]), (12, 2));
        assert_eq!(ring.len(), 16);
        assert_eq!(ring.push(&[25]), (0, 1));
        let mut all = [0u8; 16];
        assert_eq!(ring.pop(&mut all), 16);
        assert_eq!(all, [7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22]);
    }

    #[test]
    fn lifecycle_callback_drain_and_stale_callback_rejection() {
        let _g = lock_mic();
        let mut mic = MicCapture::with_ops(MockOps::ok());
        assert_eq!(mic.start(), Ok(()));
        assert!(mic.is_running());

        let mut frame = [0u8; 640];
        for (i, b) in frame.iter_mut().enumerate() {
            *b = (i & 0xFF) as u8;
        }
        unsafe {
            assert_eq!(af_capture_callback(frame.as_mut_ptr(), frame.len() as u32), 0);
        }
        let st = mic.stats();
        assert_eq!(st.callback_count, 1);
        assert_eq!(st.received_bytes, 640);
        assert_eq!(st.dropped_bytes, 0);
        assert_eq!(st.buffered_bytes, 640);

        let mut drained = [0u8; 640];
        assert_eq!(mic.drain(&mut drained), 640);
        assert_eq!(drained, frame);

        assert_eq!(mic.stop(), Ok(()));
        assert!(!mic.is_running());

        // Stale callback after stop must be ignored.
        unsafe {
            assert_eq!(af_capture_callback(frame.as_mut_ptr(), frame.len() as u32), 0);
        }
        assert_eq!(mic.stats().buffered_bytes, 0);
        assert_eq!(mic.stats().callback_count, 1);
    }

    #[test]
    fn start_failure_closes_handle_and_firmware_mismatch_fails_closed() {
        let _g = lock_mic();
        let mut bad_fw = MockOps::ok();
        bad_fw.verify = Err(MicError::FirmwareMismatch);
        let mut mic = MicCapture::with_ops(bad_fw);
        assert_eq!(mic.start(), Err(MicError::FirmwareMismatch));
        assert_eq!(mic.ops.opened.load(Ordering::Relaxed), 0);

        let mut fail_start = MockOps::ok();
        fail_start.start_ret = 1;
        let mut mic2 = MicCapture::with_ops(fail_start);
        assert_eq!(mic2.start(), Err(MicError::StartFailed(1)));
        assert_eq!(mic2.ops.opened.load(Ordering::Relaxed), 1);
        assert_eq!(mic2.ops.closed.load(Ordering::Relaxed), 1);
        assert!(!mic2.is_running());
    }

    #[test]
    fn idle_controller_cannot_stop_or_drain_the_live_owner() {
        let _g = lock_mic();
        let mut owner = MicCapture::with_ops(MockOps::ok());
        let mut idle = MicCapture::with_ops(MockOps::ok());
        owner.start().unwrap();
        let mut samples = [1, 2, 3, 4];
        unsafe { af_capture_callback(samples.as_mut_ptr(), 4); }
        let stolen = idle.drain(&mut [0; 4]);
        assert_eq!(idle.stop(), Err(MicError::NotRunning));
        let still_running = owner.is_running();
        owner.stop().unwrap();
        assert!(still_running);
        assert_eq!(stolen, 0);
        let mut out = [0; 4];
        assert_eq!(owner.drain(&mut out), 4);
        assert_eq!(out, samples);
    }

    #[test]
    fn invalid_dma_length_drops_malformed_packet_without_freezing() {
        let _g = lock_mic();
        let mut mic = MicCapture::with_ops(MockOps::ok());
        mic.start().unwrap();
        let mut frame = [1, 2];
        unsafe {
            af_capture_callback(frame.as_mut_ptr(), 2);
            af_capture_callback(frame.as_mut_ptr(), u32::MAX);
            af_capture_callback(frame.as_mut_ptr(), 2);
        }
        assert_eq!(mic.stats().dropped_bytes, u32::MAX);
        assert_eq!(mic.drain(&mut [0; 8]), 4);
        drop(mic);
        let mut next = MicCapture::with_ops(MockOps::ok());
        next.start().unwrap();
        assert_eq!(next.stats().dropped_bytes, 0);
    }

    #[test]
    fn close_failure_prevents_reopening_an_uncertain_stream() {
        let _g = isolate_release_failure();
        let mut ops = MockOps::ok();
        ops.close_ret = 7;
        let mut mic = MicCapture::with_ops(ops);
        mic.start().unwrap();
        assert_eq!(mic.stop(), Err(MicError::CloseFailed(7)));
        assert_eq!(mic.start(), Err(MicError::ReleaseUnconfirmed));
        assert_eq!(mic.stop(), Err(MicError::NotRunning));
        assert_eq!(mic.ops.closed.load(Ordering::Relaxed), 1);
        assert_eq!(mic.ops.opened.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn failed_start_cleanup_blocks_a_fresh_controller() {
        let _g = isolate_release_failure();
        let mut ops = MockOps::ok();
        ops.start_ret = 1;
        ops.close_ret = 7;
        assert_eq!(MicCapture::with_ops(ops).start(), Err(MicError::CloseFailed(7)));
        assert_eq!(MicCapture::with_ops(MockOps::ok()).start(), Err(MicError::ReleaseUnconfirmed));
    }

    #[test]
    fn failed_stop_keeps_the_reservation_even_if_close_succeeds() {
        let _g = isolate_release_failure();
        let mut ops = MockOps::ok();
        ops.stop_ret = 2;
        let mut mic = MicCapture::with_ops(ops);
        mic.start().unwrap();
        assert_eq!(mic.stop(), Err(MicError::StopFailed(2)));
        assert_eq!(mic.start(), Err(MicError::ReleaseUnconfirmed));
    }

    #[test]
    fn host_q66cn_179_backend_fails_closed() {
        let _g = lock_mic();
        let mut mic = MicCapture::new_q66cn_179();
        assert_eq!(mic.start(), Err(MicError::UnsupportedTarget));
    }
}
