//! daily_record - Canopus no_std Rust module. The C shim `canopus build` links in
//! registers `canopus_module_descriptor` with the Supervisor
//! (sdk/c/canopus_module_entry.h) and calls `canopus_mod_stop` on unload.
#![no_std]
#[cfg(test)] extern crate std;

use canopus_abi::*;
use canopus_runtime::*;
use core::ffi::c_char;
use core::ffi::c_void;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU8, Ordering};
use daily_record_core::segment_index::REASON_NORMAL;
use crate::storage::FsOps;

pub mod adpcm2;
pub mod capture_pipeline;
pub mod config;
pub mod consent;
pub mod fs_space;
pub mod heap;
pub mod i18n;
pub mod mic;
mod protocol;
mod endpoint;
pub mod sender;
pub mod sleep;
pub mod storage;
pub mod ui;
#[cfg(test)] mod sender_tests;
#[cfg(test)] mod protocol_tests;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static RESIDENT: AtomicBool = AtomicBool::new(false);
static EXPORT_ENABLED: AtomicBool = AtomicBool::new(true);
static EXPORT_GEN: AtomicU32 = AtomicU32::new(1);
static SLEEP_PAUSE_EXPERIMENTAL: AtomicBool = AtomicBool::new(false);
static AUTO_FREE_AFTER_SYNC: AtomicBool = AtomicBool::new(true);
static OTA_RESERVE_ENABLED: AtomicBool = AtomicBool::new(true);
static RECORDING_QUALITY: AtomicU8 = AtomicU8::new(config::RecordingQuality::High16k as u8);
static SESSION_SEQ: AtomicU32 = AtomicU32::new(1);
// 0 available, -38 unavailable; failures from listen are retained verbatim.
static CONNECT_STATUS: AtomicI32 = AtomicI32::new(-38);
static CALLBACK_BUSY: AtomicBool = AtomicBool::new(false);
static TIMER_ID: AtomicI32 = AtomicI32::new(-1);
static CHECKPOINT_TICKS: AtomicU32 = AtomicU32::new(0);
static PAUSED_FOR_SLEEP: AtomicBool = AtomicBool::new(false);
// 0 = clean, 1 = recovered unsealed segment, 2 = closed without tail, 3 = recovery error
static STARTUP_RECOVERY: AtomicU32 = AtomicU32::new(0);
// Canopus delivers Connect & timer callbacks on the serialized module/UI owner.
static mut ENDPOINT: endpoint::Endpoint = endpoint::Endpoint::new();
static mut SNAPSHOT_STORE: sender::SnapshotStore = sender::SnapshotStore::new();
static mut SLEEP_CTRL: sleep::SleepController<sleep::Q66cn179FirmwareSleep> =
    sleep::SleepController::new(sleep::Q66cn179FirmwareSleep::new());
static mut ACTIVE_SESSION_ID: Option<[u8; 16]> = None;
static mut PIPELINE: capture_pipeline::CapturePipeline<
    capture_pipeline::CanopusFsSink<fs_space::Q66cn179SpaceQuery>,
    mic::Q66cn179FirmwareMic,
> = capture_pipeline::CapturePipeline::new(
    mic::MicCapture::new_q66cn_179(),
    fs_space::DEFAULT_RESERVE_BYTES,
);

struct UnverifiedBackend;
impl sender::Backend for UnverifiedBackend {
    fn verified(&self) -> bool { false }
    fn generation(&self) -> u64 { 0 }
    fn now_ms(&self) -> u64 { 0 }
    fn peer_identity(&self) -> Option<consent::Identity> { None }
    fn approve_list(&mut self, _: u64, _: u32) -> sender::Approval<()> { sender::Approval::Denied }
    fn approve_select(&mut self, _: u64, _: u32, _: &[u8; 16]) -> sender::Approval<[u8; 16]> { sender::Approval::Denied }
    fn issue_token(&mut self, _: u64, _: u32, _: &[u8; 16]) -> Result<[u8; 16], u8> { Err(2) }
    fn cancel_approval(&mut self, _: u64, _: u32) {}
    fn list(&mut self, _: u32, _: &mut [sender::Entry; 4]) -> Result<(usize, u32), u8> { Err(2) }
    fn snapshot_contains(&mut self, _: &[u8; 16]) -> Result<bool, u8> { Err(2) }
    fn object_scope(&mut self, _: &[u8; 16]) -> Result<([u8; 16], u64), u8> { Err(2) }
    fn manifest_info(&mut self, _: &[u8; 16]) -> Result<([u8; 32], u32), u8> { Err(2) }
    fn manifest_read(&mut self, _: &[u8; 16], _: &[u8; 32], _: u32, _: &mut [u8]) -> Result<usize, u8> { Err(2) }
    fn segment_len(&mut self, _: &[u8; 16], _: &[u8; 32], _: u32) -> Result<u32, u8> { Err(2) }
    fn read_sealed(&mut self, _: &[u8; 16], _: &[u8; 32], _: u32, _: u32, _: &mut [u8]) -> Result<usize, u8> { Err(2) }
    fn commit(&mut self, _: &[u8; 16], _: &[u8; 32]) -> Result<(), u8> { Err(2) }
    fn capture_buffer_usage(&self) -> (u32, u32) { (0, 0) }
}

struct DeviceTransport {
    ctx: *const ContextV1,
    connect: *const CanopusConnectObj,
    generation: Option<u64>,
    remote_not_listening: bool,
    last_response_op: Option<u8>,
    last_send_rc: i32,
}
impl endpoint::Transport for DeviceTransport {
    fn listening(&mut self) -> bool {
        let ok = unsafe { ((*self.connect).remote_listening)(self.ctx) == 1 };
        if !ok {
            self.remote_not_listening = true;
        }
        ok
    }
    fn generation(&self) -> Option<u64> { self.generation }
    fn send(&mut self, frame: &[u8]) -> i32 {
        self.last_response_op = frame.get(3).copied();
        let rc = unsafe { ((*self.connect).send)(self.ctx, 2, frame.as_ptr().cast(), frame.len() as u32) };
        self.last_send_rc = rc;
        rc
    }
}

pub(crate) fn next_export_ui_state(
    current: ui::ExportUiState,
    export_enabled: bool,
    remote_not_listening: bool,
    response_op: Option<u8>,
    send_rc: i32,
) -> ui::ExportUiState {
    if !export_enabled {
        return ui::ExportUiState::Idle;
    }
    if remote_not_listening || send_rc == CONNECT_NOT_LISTENING {
        return if current == ui::ExportUiState::Verified {
            ui::ExportUiState::Verified
        } else {
            ui::ExportUiState::AwaitingConsent
        };
    }
    if send_rc != 0 {
        return current;
    }
    match response_op {
        Some(130..=132) => ui::ExportUiState::Transferring,
        Some(133) => ui::ExportUiState::Verified,
        Some(134) => {
            if current == ui::ExportUiState::Verified {
                ui::ExportUiState::Verified
            } else {
                ui::ExportUiState::AwaitingConsent
            }
        }
        Some(129) => {
            if current == ui::ExportUiState::Idle {
                ui::ExportUiState::AwaitingConsent
            } else {
                current
            }
        }
        _ => current,
    }
}

/// Gate watch-side CanopusConnect export on explicit local user consent/toggle.
pub fn set_export_enabled(enabled: bool) {
    EXPORT_GEN.fetch_add(1, Ordering::AcqRel);
    EXPORT_ENABLED.store(enabled, Ordering::Release);
    if enabled {
        ui::set_export_state(ui::ExportUiState::AwaitingConsent);
    } else {
        ui::set_export_state(ui::ExportUiState::Idle);
        if CALLBACK_BUSY.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok() {
            unsafe {
                let endpoint = &mut *core::ptr::addr_of_mut!(ENDPOINT);
                endpoint.disconnected(&mut UnverifiedBackend);
                endpoint.revoke_consent(&mut UnverifiedBackend);
                (*core::ptr::addr_of_mut!(SNAPSHOT_STORE)).clear();
            }
            CALLBACK_BUSY.store(false, Ordering::Release);
        }
    }
}

pub fn is_export_enabled() -> bool {
    EXPORT_ENABLED.load(Ordering::Acquire)
}

fn persist_watch_config(
    ctx: *const ContextV1,
    sleep: bool,
    reclaim: bool,
    ota_reserve: bool,
    quality: config::RecordingQuality,
) -> bool {
    let Some(c) = context(ctx) else { return false; };
    let cfg = config::WatchConfig {
        sleep_pause_experimental: sleep,
        auto_free_after_sync: reclaim,
        ota_reserve_enabled: ota_reserve,
        recording_quality: quality,
    };
    let saved = unsafe { services_has(ctx, SVC_FS, 1) } && !c.fs.is_null()
        && cfg.save(&storage::CanopusFs::new(ctx, c.fs)).is_ok();
    if !saved { unsafe { log_info(ctx, b"daily_record: config save failed\0"); } }
    saved
}

pub fn is_sleep_pause_enabled() -> bool {
    SLEEP_PAUSE_EXPERIMENTAL.load(Ordering::Acquire)
}

pub fn set_sleep_pause_enabled(ctx: *const ContextV1, enabled: bool) {
    if !persist_watch_config(
        ctx,
        enabled,
        is_auto_free_enabled(),
        is_ota_reserve_enabled(),
        recording_quality(),
    ) {
        return;
    }
    SLEEP_PAUSE_EXPERIMENTAL.store(enabled, Ordering::Release);
    if !enabled {
        unsafe {
            (*core::ptr::addr_of_mut!(SLEEP_CTRL)).reset();
            if PAUSED_FOR_SLEEP.load(Ordering::Acquire) {
                let _ = resume_from_sleep_pause(ctx);
            } else {
                ui::set_sleep_paused(false);
            }
        }
    }
}

pub fn is_auto_free_enabled() -> bool {
    AUTO_FREE_AFTER_SYNC.load(Ordering::Acquire)
}

pub fn set_auto_free_enabled(ctx: *const ContextV1, enabled: bool) {
    if !persist_watch_config(
        ctx,
        is_sleep_pause_enabled(),
        enabled,
        is_ota_reserve_enabled(),
        recording_quality(),
    ) {
        // A failed opt-out must also block the current export session.
        if !enabled { set_export_enabled(false); }
        return;
    }
    AUTO_FREE_AFTER_SYNC.store(enabled, Ordering::Release);
}

pub fn is_ota_reserve_enabled() -> bool {
    OTA_RESERVE_ENABLED.load(Ordering::Acquire)
}

pub fn set_ota_reserve_enabled(ctx: *const ContextV1, enabled: bool) {
    if !persist_watch_config(
        ctx,
        is_sleep_pause_enabled(),
        is_auto_free_enabled(),
        enabled,
        recording_quality(),
    ) {
        return;
    }
    OTA_RESERVE_ENABLED.store(enabled, Ordering::Release);
    let report = fs_space::SpaceQuery::query_data_space(&fs_space::Q66cn179SpaceQuery::new());
    let reserve = fs_space::effective_reserve_bytes(enabled, report);
    unsafe {
        (*core::ptr::addr_of_mut!(PIPELINE)).set_reserve_bytes(reserve);
    }
}

pub fn current_reserve_bytes(report: Option<fs_space::SpaceReport>) -> u64 {
    fs_space::effective_reserve_bytes(is_ota_reserve_enabled(), report)
}

pub fn recording_quality() -> config::RecordingQuality {
    config::RecordingQuality::from_u8(RECORDING_QUALITY.load(Ordering::Acquire))
}

pub fn set_recording_quality(ctx: *const ContextV1, quality: config::RecordingQuality) {
    if !persist_watch_config(
        ctx,
        is_sleep_pause_enabled(),
        is_auto_free_enabled(),
        is_ota_reserve_enabled(),
        quality,
    ) {
        return;
    }
    RECORDING_QUALITY.store(quality as u8, Ordering::Release);
    unsafe {
        let pipe = &mut *core::ptr::addr_of_mut!(PIPELINE);
        if !pipe.has_active_session() {
            pipe.set_sample_rate_hz(quality.sample_rate_hz());
            pipe.set_compressed_8k(quality.is_compressed());
        }
    }
}

pub fn active_sample_rate_hz() -> u16 {
    unsafe {
        let pipe = &*core::ptr::addr_of!(PIPELINE);
        if pipe.has_active_session() {
            pipe.sample_rate_hz()
        } else {
            recording_quality().sample_rate_hz()
        }
    }
}

/// Returns true when an all-day recording session is active, including while paused for sleep.
pub fn has_active_recording() -> bool {
    PAUSED_FOR_SLEEP.load(Ordering::Acquire)
        || unsafe { (*core::ptr::addr_of!(PIPELINE)).has_active_session() }
}

/// Reads wall-clock epoch milliseconds from firmware `clock_gettime(CLOCK_REALTIME)`
/// when available on device, falling back to Canopus `SVC_TIME::realtime_ms`.
pub fn current_epoch_ms(ctx: *const ContextV1) -> u64 {
    #[cfg(feature = "device")]
    {
        let mut ts = canopus_target_private::stock_timespec_t {
            tv_sec: -1,
            tv_nsec: 0,
        };
        if unsafe { canopus_target_private::canopus_fw_clock_gettime(0, &mut ts) } == 0
            && ts.tv_sec >= 1_577_836_800
        {
            let ms = (ts.tv_sec as u64).saturating_mul(1000);
            let sub = (ts.tv_nsec.max(0) as u64) / 1_000_000;
            return ms.saturating_add(sub);
        }
    }
    if ctx.is_null() {
        return 0;
    }
    if let Some(c) = context(ctx) {
        if unsafe { services_has(ctx, SVC_TIME, 1) } && !c.time.is_null() {
            return unsafe { ((*c.time).realtime_ms)(ctx) };
        }
    }
    0
}

fn current_monotonic_ms(ctx: *const ContextV1) -> u32 {
    if ctx.is_null() {
        return 0;
    }
    if let Some(c) = context(ctx) {
        if unsafe { services_has(ctx, SVC_TIME, 1) } && !c.time.is_null() {
            return unsafe { ((*c.time).monotonic_ms)(ctx) };
        }
    }
    0
}

pub(crate) fn build_session_id(epoch_ms: u64, mono_ms: u32, seq: u32) -> [u8; 16] {
    let mut id = [0u8; 16];
    id[0..8].copy_from_slice(&epoch_ms.to_le_bytes());
    id[8..12].copy_from_slice(&mono_ms.to_le_bytes());
    id[12..16].copy_from_slice(&seq.to_le_bytes());
    id
}

/// Counts sealed `.wav` segments pending sync on disk (0 if `SVC_FS` is unavailable).
pub fn pending_wav_count(ctx: *const ContextV1) -> u32 {
    if ctx.is_null() {
        return 0;
    }
    if let Some(c) = context(ctx) {
        if unsafe { services_has(ctx, SVC_FS, 1) } && !c.fs.is_null() {
            let cfs = storage::CanopusFs::new(ctx, c.fs);
            return storage::pending_wav_count(&cfs);
        }
    }
    0
}

/// Lists sealed `.wav` segments pending on disk into `out` (up to `out.len()`).
pub fn list_sealed_segments(ctx: *const ContextV1, out: &mut [storage::SegmentItem]) -> usize {
    if ctx.is_null() || out.is_empty() {
        return 0;
    }
    if let Some(c) = context(ctx) {
        if unsafe { services_has(ctx, SVC_FS, 1) } && !c.fs.is_null() {
            let cfs = storage::CanopusFs::new(ctx, c.fs);
            return storage::list_sealed_segments(&cfs, out);
        }
    }
    0
}

/// Deletes the specified sealed `.wav` segments safely (writes DRI2 reclaim receipt,
/// removes WAV, cleans empty archive slots, and invalidates cached transfer snapshots).
/// Returns the number of segments successfully deleted.
pub fn delete_sealed_segments(ctx: *const ContextV1, items: &[storage::SegmentItem]) -> usize {
    if ctx.is_null() || items.is_empty() {
        return 0;
    }
    let Some(c) = context(ctx) else {
        return 0;
    };
    if !unsafe { services_has(ctx, SVC_FS, 1) } || c.fs.is_null() {
        return 0;
    }
    let cfs = storage::CanopusFs::new(ctx, c.fs);
    let mut deleted = 0usize;
    for item in items {
        if storage::delete_sealed_segment(&cfs, item).is_ok() {
            deleted += 1;
        }
    }
    if deleted > 0 && CALLBACK_BUSY.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok() {
        unsafe {
            (*core::ptr::addr_of_mut!(SNAPSHOT_STORE)).clear();
        }
        CALLBACK_BUSY.store(false, Ordering::Release);
    }
    deleted
}

/// Generates a unique 16-byte session ID from `realtime_ms` (8B) + `monotonic_ms` (4B) + `SESSION_SEQ` (4B).
pub fn next_session_id(ctx: *const ContextV1) -> [u8; 16] {
    let epoch_ms = current_epoch_ms(ctx);
    let mono_ms = current_monotonic_ms(ctx);
    let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
    build_session_id(epoch_ms, mono_ms, seq)
}

const MAGIC: u32 = 0x4D4F4455; // "MODU"

/// The context with its service objects (`struct canopus_context_v1`).
fn context<'a>(ctx: *const ContextV1) -> Option<&'a CanopusContext> {
    unsafe { (ctx as *const CanopusContext).as_ref() }
}

#[no_mangle]
pub extern "C" fn canopus_mod_prepare(ctx: *const ContextV1) -> i32 {
    #[cfg(feature = "device")]
    ui::set_context(ctx);
    #[cfg(not(feature = "device"))]
    let _ = ctx;
    ACTIVE.store(false, Ordering::Release);
    RESIDENT.store(false, Ordering::Release);
    EXPORT_ENABLED.store(true, Ordering::Release);
    EXPORT_GEN.fetch_add(1, Ordering::AcqRel);
    SLEEP_PAUSE_EXPERIMENTAL.store(false, Ordering::Release);
    AUTO_FREE_AFTER_SYNC.store(true, Ordering::Release);
    OTA_RESERVE_ENABLED.store(true, Ordering::Release);
    RECORDING_QUALITY.store(config::RecordingQuality::High16k as u8, Ordering::Release);
    CONNECT_STATUS.store(-38, Ordering::Release);
    TIMER_ID.store(-1, Ordering::Release);
    CHECKPOINT_TICKS.store(0, Ordering::Release);
    STARTUP_RECOVERY.store(0, Ordering::Release);
    PAUSED_FOR_SLEEP.store(false, Ordering::Release);
    ui::set_sleep_paused(false);
    ui::set_export_state(ui::ExportUiState::AwaitingConsent);
    ui::set_ui_phase(0);
    unsafe {
        (*core::ptr::addr_of_mut!(SLEEP_CTRL)).reset();
        *core::ptr::addr_of_mut!(ACTIVE_SESSION_ID) = None;
    }
    if CALLBACK_BUSY.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok() {
        unsafe {
            let endpoint = &mut *core::ptr::addr_of_mut!(ENDPOINT);
            endpoint.disconnected(&mut UnverifiedBackend);
            endpoint.revoke_consent(&mut UnverifiedBackend);
            (*core::ptr::addr_of_mut!(SNAPSHOT_STORE)).clear();
        }
        CALLBACK_BUSY.store(false, Ordering::Release);
    }
    0
}

#[no_mangle]
pub extern "C" fn canopus_mod_stop(ctx: *const ContextV1) -> i32 {
    ACTIVE.store(false, Ordering::Release);
    EXPORT_ENABLED.store(false, Ordering::Release);
    EXPORT_GEN.fetch_add(1, Ordering::AcqRel);
    ui::set_export_state(ui::ExportUiState::Idle);
    let tid = TIMER_ID.swap(-1, Ordering::AcqRel);
    if tid >= 0 && !ctx.is_null() {
        if let Some(c) = context(ctx) {
            if unsafe { services_has(ctx, SVC_TIME, 2) } && !c.time.is_null() {
                unsafe {
                    ((*c.time).timer_stop)(ctx, tid);
                    ((*c.time).timer_destroy)(ctx, tid);
                }
            }
        }
    }
    PAUSED_FOR_SLEEP.store(false, Ordering::Release);
    ui::set_sleep_paused(false);
    ui::set_ui_phase(0);
    unsafe {
        (*core::ptr::addr_of_mut!(SLEEP_CTRL)).reset();
        *core::ptr::addr_of_mut!(ACTIVE_SESSION_ID) = None;
        let pipe = &mut *core::ptr::addr_of_mut!(PIPELINE);
        if pipe.has_active_session() {
            let _ = pipe.stop_and_finalize(REASON_NORMAL);
        }
    }
    if !ctx.is_null() {
        if let Some(c) = context(ctx) {
            if unsafe { services_has(ctx, SVC_CONNECT, 1) } && !c.connect.is_null() {
                unsafe { ((*c.connect).listen)(ctx, None, core::ptr::null_mut()) };
            }
        }
    }
    CONNECT_STATUS.store(-38, Ordering::Release);
    if CALLBACK_BUSY.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok() {
        unsafe {
            let endpoint = &mut *core::ptr::addr_of_mut!(ENDPOINT);
            endpoint.disconnected(&mut UnverifiedBackend);
            endpoint.revoke_consent(&mut UnverifiedBackend);
            (*core::ptr::addr_of_mut!(SNAPSHOT_STORE)).clear();
        }
        CALLBACK_BUSY.store(false, Ordering::Release);
    }
    deactivate(ctx)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SleepTickAction {
    None,
    PauseForSleep,
    ResumeFromSleep,
}

pub(crate) fn evaluate_sleep_tick<S: sleep::SleepSource>(
    sleep_pause_enabled: bool,
    paused_for_sleep: bool,
    pipeline_running: bool,
    ctrl: &mut sleep::SleepController<S>,
) -> SleepTickAction {
    if !sleep_pause_enabled {
        return if paused_for_sleep {
            SleepTickAction::ResumeFromSleep
        } else {
            SleepTickAction::None
        };
    }
    match ctrl.poll() {
        Ok(_) if pipeline_running && ctrl.is_sleeping() => {
            SleepTickAction::PauseForSleep
        }
        Ok(sleep::SleepTransition::WokeUp(_)) if paused_for_sleep => {
            SleepTickAction::ResumeFromSleep
        }
        Ok(_) if paused_for_sleep && ctrl.last_status() == sleep::SleepStatus::Awake => {
            SleepTickAction::ResumeFromSleep
        }
        _ => SleepTickAction::None,
    }
}

unsafe fn log_info(ctx: *const ContextV1, msg_nul: &[u8]) {
    if let Some(c) = context(ctx) {
        if services_has(ctx, SVC_LOG, 1) && !c.log.is_null() {
            ((*c.log).info)(ctx, msg_nul.as_ptr().cast());
        }
    }
}

unsafe fn resume_from_sleep_pause(ctx: *const ContextV1) -> Result<(), capture_pipeline::PipelineError> {
    if !PAUSED_FOR_SLEEP.swap(false, Ordering::AcqRel) {
        ui::set_sleep_paused(false);
        return Ok(());
    }
    ui::set_sleep_paused(false);
    let pipe = &mut *core::ptr::addr_of_mut!(PIPELINE);
    if pipe.has_active_session() {
        let now_epoch = current_epoch_ms(ctx);
        if now_epoch > 0 {
            pipe.set_current_epoch_ms(now_epoch);
        }
        match pipe.resume_from_sleep() {
            Ok(()) => {
                ui::set_ui_phase(0);
                Ok(())
            }
            Err(err) => {
                let _ = pipe.stop_and_finalize(daily_record_core::segment_index::REASON_CAPTURE_ERROR);
                *core::ptr::addr_of_mut!(ACTIVE_SESSION_ID) = None;
                ui::set_ui_phase(4);
                log_info(ctx, b"daily_record: resume from sleep failed; finalized session\0");
                Err(err)
            }
        }
    } else if let Some(sid) = (*core::ptr::addr_of_mut!(ACTIVE_SESSION_ID)).take() {
        match start_recording(ctx, sid) {
            Ok(()) => Ok(()),
            Err(err) => {
                *core::ptr::addr_of_mut!(ACTIVE_SESSION_ID) = None;
                ui::set_ui_phase(4);
                log_info(ctx, b"daily_record: deferred start after sleep failed\0");
                Err(err)
            }
        }
    } else {
        Ok(())
    }
}

unsafe fn handle_sleep_tick(ctx: *const ContextV1) {
    let ctrl = &mut *core::ptr::addr_of_mut!(SLEEP_CTRL);
    let pipe = &mut *core::ptr::addr_of_mut!(PIPELINE);
    let action = evaluate_sleep_tick(
        is_sleep_pause_enabled(),
        PAUSED_FOR_SLEEP.load(Ordering::Acquire),
        pipe.is_running(),
        ctrl,
    );
    match action {
        SleepTickAction::PauseForSleep => {
            if pipe.pause_for_sleep().is_ok() {
                PAUSED_FOR_SLEEP.store(true, Ordering::Release);
                ui::set_sleep_paused(true);
                log_info(ctx, b"daily_record: paused capture (sleep detected)\0");
            } else {
                let _ = pipe.stop_and_finalize(daily_record_core::segment_index::REASON_WRITE_ERROR);
                PAUSED_FOR_SLEEP.store(false, Ordering::Release);
                ui::set_sleep_paused(false);
                ui::set_ui_phase(4);
                *core::ptr::addr_of_mut!(ACTIVE_SESSION_ID) = None;
            }
        }
        SleepTickAction::ResumeFromSleep => {
            if resume_from_sleep_pause(ctx).is_ok() {
                log_info(ctx, b"daily_record: resumed capture (awake)\0");
            }
        }
        SleepTickAction::None => {}
    }
}

// Checkpoint open segment every 10s (200 * 50ms) to minimize NOR Flash fsync/erase stalls and wear.
const CHECKPOINT_INTERVAL_TICKS: u32 = 200;

unsafe extern "C" fn on_timer(ctx: *const ContextV1, id: i32, _user: *mut c_void) {
    if !ACTIVE.load(Ordering::Acquire) || TIMER_ID.load(Ordering::Acquire) != id {
        return;
    }
    if !has_active_recording() {
        // The owner may have stopped from the UI between ticks.
        if let Some(c) = context(ctx) {
            ((*c.time).timer_stop)(ctx, id);
        }
        return;
    }
    handle_sleep_tick(ctx);
    let pipe = &mut *core::ptr::addr_of_mut!(PIPELINE);
    if !pipe.is_running() {
        return;
    }
    let drained = pipe.poll_drain_at(current_monotonic_ms(ctx)).and_then(|_| {
        let ticks = CHECKPOINT_TICKS.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        if ticks % CHECKPOINT_INTERVAL_TICKS == 0 { pipe.checkpoint_open()?; }
        Ok(())
    });
    if let Err(err) = drained {
        let reason = match err {
            capture_pipeline::PipelineError::OutOfSpace => {
                daily_record_core::segment_index::REASON_NO_SPACE
            }
            capture_pipeline::PipelineError::Mic(_) | capture_pipeline::PipelineError::CaptureDiscontinuity => {
                daily_record_core::segment_index::REASON_CAPTURE_ERROR
            }
            _ => daily_record_core::segment_index::REASON_WRITE_ERROR,
        };
        let _ = pipe.stop_and_finalize(reason);
        PAUSED_FOR_SLEEP.store(false, Ordering::Release);
        ui::set_sleep_paused(false);
        ui::set_ui_phase(if matches!(err, capture_pipeline::PipelineError::OutOfSpace) {
            5
        } else {
            4
        });
        *core::ptr::addr_of_mut!(ACTIVE_SESSION_ID) = None;
        if let Some(c) = context(ctx) {
            if services_has(ctx, SVC_LOG, 1) && !c.log.is_null() {
                let msg: &[u8] = match err {
                    capture_pipeline::PipelineError::OutOfSpace => {
                        b"daily_record: capture stopped (out of space)\0"
                    }
                    capture_pipeline::PipelineError::CaptureDiscontinuity
                    | capture_pipeline::PipelineError::Mic(_) => {
                        b"daily_record: capture stopped (mic stall/error)\0"
                    }
                    _ => b"daily_record: capture stopped (storage io error)\0",
                };
                ((*c.log).info)(ctx, msg.as_ptr().cast());
            }
        }
    }
}

fn start_drain_timer(ctx: *const ContextV1, c: &CanopusContext) -> bool {
    if !unsafe { services_has(ctx, SVC_TIME, 2) } || c.time.is_null() {
        return false;
    }
    unsafe {
        let time = &*c.time;
        let mut id = TIMER_ID.load(Ordering::Acquire);
        if id < 0 {
            id = (time.timer_create)(ctx, 50, 1, on_timer, null_mut());
            if id < 0 { return false; }
            if (time.timer_set_background)(ctx, id, 1) != 0 {
                (time.timer_destroy)(ctx, id);
                return false;
            }
            TIMER_ID.store(id, Ordering::Release);
        }
        if (time.timer_start)(ctx, id) != 0 {
            TIMER_ID.store(-1, Ordering::Release);
            (time.timer_destroy)(ctx, id);
            return false;
        }
    }
    true
}

/// Starts a recording session on the owner task (ready for UI/control entrypoint).
pub fn start_recording(ctx: *const ContextV1, session_id: [u8; 16]) -> Result<(), capture_pipeline::PipelineError> {
    if mic::release_unconfirmed() {
        return Err(capture_pipeline::PipelineError::Mic(mic::MicError::ReleaseUnconfirmed));
    }
    if has_active_recording() {
        return Err(capture_pipeline::PipelineError::AlreadyRunning);
    }
    let Some(c) = context(ctx) else {
        return Err(capture_pipeline::PipelineError::SinkIo);
    };
    if !unsafe { services_has(ctx, SVC_FS, 1) } || c.fs.is_null() {
        return Err(capture_pipeline::PipelineError::SinkIo);
    }
    if !ACTIVE.load(Ordering::Acquire) || !start_drain_timer(ctx, c) {
        return Err(capture_pipeline::PipelineError::NotRunning);
    }
    let cfs = storage::CanopusFs::new(ctx, c.fs);
    if startup_recovery_code() == 3 || cfs.exists(storage::OPEN_TMP) || cfs.exists(storage::SESSION_FILE)
        || cfs.exists(storage::SESSION_TMP) {
        // A corrupt marker may already have been quarantined. Retry on explicit
        // Record, but never rotate over a still-failing recovery.
        let recovered = storage::recover_pending_session(&cfs).map_err(|_| {
            STARTUP_RECOVERY.store(3, Ordering::Release);
            capture_pipeline::PipelineError::SinkIo
        })?;
        STARTUP_RECOVERY.store(recovery_code(recovered), Ordering::Release);
    }
    unsafe {
        *core::ptr::addr_of_mut!(ACTIVE_SESSION_ID) = Some(session_id);
        if is_sleep_pause_enabled() {
            let ctrl = &mut *core::ptr::addr_of_mut!(SLEEP_CTRL);
            if ctrl.poll().is_ok() && ctrl.is_sleeping() {
                PAUSED_FOR_SLEEP.store(true, Ordering::Release);
                ui::set_sleep_paused(true);
                ui::set_ui_phase(0);
                return Ok(());
            }
        }
    }
    PAUSED_FOR_SLEEP.store(false, Ordering::Release);
    ui::set_sleep_paused(false);
    let start_epoch_ms = current_epoch_ms(ctx);
    CHECKPOINT_TICKS.store(0, Ordering::Release);
    let space_q = fs_space::Q66cn179SpaceQuery::new();
    let reserve = current_reserve_bytes(fs_space::SpaceQuery::query_data_space(&space_q));
    let quality = recording_quality();
    let sample_rate = quality.sample_rate_hz();
    let compressed_8k = quality.is_compressed();
    let res = unsafe {
        let pipe = &mut *core::ptr::addr_of_mut!(PIPELINE);
        pipe.set_reserve_bytes(reserve);
        pipe.set_sample_rate_hz(sample_rate);
        pipe.set_compressed_8k(compressed_8k);
        pipe.start_session(ctx, c.fs, space_q, session_id, start_epoch_ms)
    };
    if res.is_ok() {
        ui::set_ui_phase(0);
    } else {
        unsafe { *core::ptr::addr_of_mut!(ACTIVE_SESSION_ID) = None; }
    }
    res
}

/// Cleanly stops an active recording session and seals its final partial segment.
pub fn stop_recording() -> Result<(), capture_pipeline::PipelineError> {
    PAUSED_FOR_SLEEP.store(false, Ordering::Release);
    ui::set_sleep_paused(false);
    unsafe {
        *core::ptr::addr_of_mut!(ACTIVE_SESSION_ID) = None;
        let pipe = &mut *core::ptr::addr_of_mut!(PIPELINE);
        let res = if pipe.has_active_session() {
            pipe.stop_and_finalize(REASON_NORMAL)
        } else {
            Ok(())
        };
        if res.is_ok() {
            ui::set_ui_phase(0);
        }
        res
    }
}

/// Returns the current capture pipeline status snapshot.
pub fn pipeline_status() -> capture_pipeline::PipelineStatus {
    unsafe { (*core::ptr::addr_of!(PIPELINE)).status() }
}

/// Returns the startup recovery code recorded during `activate`.
pub fn startup_recovery_code() -> u32 {
    STARTUP_RECOVERY.load(Ordering::Acquire)
}

fn recovery_code(outcome: storage::StartupRecovery) -> u32 {
    match outcome {
        storage::StartupRecovery::Clean => 0,
        storage::StartupRecovery::Recovered { .. } => 1,
        storage::StartupRecovery::ClosedWithoutOpenTail => 2,
    }
}

extern "C" fn activate(ctx: *const ContextV1) -> i32 {
    if ctx.is_null() { return -22; }
    #[cfg(feature = "device")]
    ui::set_context(ctx);
    if ACTIVE.swap(true, Ordering::AcqRel) { return 0; }
    if let Some(c) = context(ctx) {
        if unsafe { services_has(ctx, SVC_FS, 1) } && !c.fs.is_null() {
            let cfs = storage::CanopusFs::new(ctx, c.fs);
            if let Ok(fd) = cfs.open(b".init\0", FS_CREATE | FS_WRITE) {
                let _ = cfs.close(fd);
                let _ = cfs.remove(b".init\0");
            }
            let cfg = config::WatchConfig::load(&cfs);
            SLEEP_PAUSE_EXPERIMENTAL.store(cfg.sleep_pause_experimental, Ordering::Release);
            AUTO_FREE_AFTER_SYNC.store(cfg.auto_free_after_sync, Ordering::Release);
            OTA_RESERVE_ENABLED.store(cfg.ota_reserve_enabled, Ordering::Release);
            RECORDING_QUALITY.store(cfg.recording_quality as u8, Ordering::Release);
            let space_report = fs_space::SpaceQuery::query_data_space(&fs_space::Q66cn179SpaceQuery::new());
            unsafe {
                let pipe = &mut *core::ptr::addr_of_mut!(PIPELINE);
                pipe.set_reserve_bytes(fs_space::effective_reserve_bytes(
                    cfg.ota_reserve_enabled,
                    space_report,
                ));
                pipe.set_sample_rate_hz(cfg.recording_quality.sample_rate_hz());
                pipe.set_compressed_8k(cfg.recording_quality.is_compressed());
            }
            let rec_code = storage::recover_pending_session(&cfs).map(recovery_code).unwrap_or(3);
            STARTUP_RECOVERY.store(rec_code, Ordering::Release);
            capture_pipeline::restore_time_warning(&cfs);
        }
        let status = if unsafe { services_has(ctx, SVC_CONNECT, 1) } && !c.connect.is_null() {
            unsafe { ((*c.connect).listen)(ctx, Some(on_message), core::ptr::null_mut()) }
        } else { -38 };
        CONNECT_STATUS.store(status, Ordering::Release);
        EXPORT_ENABLED.store(true, Ordering::Release);
        EXPORT_GEN.fetch_add(1, Ordering::AcqRel);
        ui::set_export_state(ui::ExportUiState::AwaitingConsent);
        if unsafe { services_has(ctx, SVC_LOG, 1) } && !c.log.is_null() {
            let message: &[u8] = if status == 0 {
                b"daily_record: connect listener ready\0"
            } else {
                b"E_CONNECT_UNAVAILABLE: plugin transfer unavailable\0"
            };
            unsafe { ((*c.log).info)(ctx, message.as_ptr() as *const c_char) };
        }
    }
    RESIDENT.store(true, Ordering::Release);
    0
}

extern "C" fn deactivate(_ctx: *const ContextV1) -> i32 {
    if RESIDENT.load(Ordering::Acquire) { RESULT_REBOOT_REQUIRED as i32 } else { 0 }
}

unsafe extern "C" fn on_message(ctx: *const ContextV1, kind: u32, data: *const c_void, len: u32, _user: *mut c_void) {
    if !ACTIVE.load(Ordering::Acquire) || kind != 2 || data.is_null() || len > 480 { return; }
    let Some(c) = context(ctx) else { return };
    if !services_has(ctx, SVC_CONNECT, 1) || c.connect.is_null() { return; }
    if CALLBACK_BUSY.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() { return; }
    struct CallbackGuard;
    impl Drop for CallbackGuard { fn drop(&mut self) { CALLBACK_BUSY.store(false, Ordering::Release); } }
    let _guard = CallbackGuard;
    let input = core::slice::from_raw_parts(data.cast::<u8>(), len as usize);
    // SAFETY: Canopus serializes module callbacks on its owner task; this is
    // the only access to ENDPOINT and SNAPSHOT_STORE after activation.
    if EXPORT_ENABLED.load(Ordering::Acquire)
        && services_has(ctx, SVC_FS, 1) && !c.fs.is_null()
        && services_has(ctx, SVC_TIME, 1) && !c.time.is_null() {
        let cfs = storage::CanopusFs::new(ctx, c.fs);
        let now_ms = ((*c.time).monotonic_ms)(ctx) as u64;
        let gen = EXPORT_GEN.load(Ordering::Acquire) as u64;
        let peer = consent::Identity {
            device: [0x44; 16],
            plugin: [0x41; 16],
            pairing_generation: gen,
        };
        let store = &mut *core::ptr::addr_of_mut!(SNAPSHOT_STORE);
        let usage = (*core::ptr::addr_of!(PIPELINE)).buffer_usage();
        let mut backend = sender::FsBackend::new(store, &cfs, true, gen, now_ms, Some(peer), usage)
            .with_auto_reclaim(is_auto_free_enabled());
        let mut transport = DeviceTransport {
            ctx,
            connect: c.connect,
            generation: Some(gen),
            remote_not_listening: false,
            last_response_op: None,
            last_send_rc: 0,
        };
        (*core::ptr::addr_of_mut!(ENDPOINT)).on_message(&mut backend, &mut transport, Some(gen), kind, input);
        let next_state = next_export_ui_state(
            ui::export_state(),
            EXPORT_ENABLED.load(Ordering::Acquire),
            transport.remote_not_listening,
            transport.last_response_op,
            transport.last_send_rc,
        );
        ui::set_export_state(next_state);
    } else {
        let mut transport = DeviceTransport {
            ctx,
            connect: c.connect,
            generation: None,
            remote_not_listening: false,
            last_response_op: None,
            last_send_rc: 0,
        };
        (*core::ptr::addr_of_mut!(ENDPOINT)).on_message(&mut UnverifiedBackend, &mut transport, None, kind, input);
        if ui::export_state() != ui::ExportUiState::Denied {
            ui::set_export_state(ui::ExportUiState::Idle);
        }
    }
}

extern "C" fn query(w: *mut StatusWriterV1) -> i32 {
    let Some(w) = (unsafe { w.as_mut() }) else {
        return -1;
    };
    let st = unsafe { (*core::ptr::addr_of!(PIPELINE)).status() };
    if !unsafe { status_put_u32(w, MAGIC) }
        || !unsafe { status_put_u32(w, ACTIVE.load(Ordering::Acquire) as u32) }
        || !unsafe { status_put_u32(w, RESIDENT.load(Ordering::Acquire) as u32) }
        || !unsafe { status_put_u32(w, CONNECT_STATUS.load(Ordering::Acquire) as u32) }
        || !unsafe { status_put_u32(w, (ACTIVE.load(Ordering::Acquire)
            && TIMER_ID.load(Ordering::Acquire) >= 0 && startup_recovery_code() != 3) as u32) }
        || !unsafe { status_put_u32(w, st.running as u32) }
        || !unsafe { status_put_u32(w, STARTUP_RECOVERY.load(Ordering::Acquire)) }
        || !unsafe { status_put_u32(w, st.persisted_frames as u32) } {
        return -1;
    }
    status_writer_publish(w);
    0
}

const fn pack<const N: usize>(s: &[u8]) -> [u8; N] {
    let mut out = [0u8; N];
    let mut i = 0;
    while i < s.len() && i < N {
        out[i] = s[i];
        i += 1;
    }
    out
}

#[cfg(feature = "device")]
extern "C" fn publish_native_app_stage(ctx: *const ContextV1, stage: u32) -> i32 {
    unsafe { ui::install_stage(ctx, stage) }
        .map(|()| 0)
        .unwrap_or_else(|e| e)
}

#[no_mangle]
pub static canopus_module_descriptor: ModuleDescriptorV1 = ModuleDescriptorV1 {
    struct_size: core::mem::size_of::<ModuleDescriptorV1>() as u32,
    abi_major: ABI_MAJOR,
    abi_minor: ABI_MINOR,
    #[cfg(feature = "device")]
    flags: FLAG_HAS_NATIVE_APP
        | FLAG_NATIVE_APP_STANDALONE
        | FLAG_REGISTERS_LAUNCHER_ENTRY
        | FLAG_REQUIRES_UI_DISPATCHER
        | FLAG_APP_UNREGISTER_REBOOT_REQUIRED,
    #[cfg(not(feature = "device"))]
    flags: 0,
    module_id: pack(b"daily_record"),
    module_version: pack(b"0.1.0"),
    build_id: pack(b"daily_record-0.1.0"),
    // An exact target id, or "portable-thumbv8m"; set by `canopus build`.
    target_id: pack(match option_env!("CANOPUS_TARGET_ID") { Some(id) => id.as_bytes(), None => b"host-test" }),
    prepare: Some(canopus_mod_prepare),
    activate: Some(activate),
    deactivate: Some(deactivate),
    stop: Some(canopus_mod_stop),
    query: Some(query),
    publish_native_app: None,
    #[cfg(feature = "device")]
    publish_native_app_stage: Some(publish_native_app_stage),
    #[cfg(not(feature = "device"))]
    publish_native_app_stage: None,
};

#[cfg(not(test))]
#[global_allocator]
static HEAP: heap::StaticPool = heap::StaticPool::new();

#[cfg(not(test))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {}
}

#[cfg(test)]
pub(crate) static GLOBAL_STATE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) fn set_paused_for_sleep_for_test(paused: bool) {
    PAUSED_FOR_SLEEP.store(paused, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;
    use std::rc::Rc;

    struct MockSleepSource {
        next: Rc<Cell<Result<sleep::SleepStatus, sleep::SleepError>>>,
    }

    impl MockSleepSource {
        fn new(initial: sleep::SleepStatus) -> (Self, Rc<Cell<Result<sleep::SleepStatus, sleep::SleepError>>>) {
            let cell = Rc::new(Cell::new(Ok(initial)));
            (Self { next: Rc::clone(&cell) }, cell)
        }
    }

    impl sleep::SleepSource for MockSleepSource {
        fn probe(&self) -> Result<sleep::SleepStatus, sleep::SleepError> {
            self.next.get()
        }
    }

    #[test]
    fn sleep_pause_gating_blocks_pause_when_disabled_and_resumes_when_turned_off() {
        let (src, state) = MockSleepSource::new(sleep::SleepStatus::Awake);
        let mut ctrl = sleep::SleepController::new(src);

        // Toggle OFF: entering sleep does NOT trigger pause.
        state.set(Ok(sleep::SleepStatus::Sleeping));
        assert_eq!(
            evaluate_sleep_tick(false, false, true, &mut ctrl),
            SleepTickAction::None
        );

        // Toggle ON while pipeline is idle: entering sleep does NOT trigger pause.
        assert_eq!(
            evaluate_sleep_tick(true, false, false, &mut ctrl),
            SleepTickAction::None
        );

        // Reset and enter sleep with toggle ON and pipeline running -> PauseForSleep.
        ctrl.reset();
        state.set(Ok(sleep::SleepStatus::SleepingReal));
        assert_eq!(
            evaluate_sleep_tick(true, false, true, &mut ctrl),
            SleepTickAction::PauseForSleep
        );

        // While paused for sleep, turning the experimental toggle OFF immediately triggers resume!
        assert_eq!(
            evaluate_sleep_tick(false, true, false, &mut ctrl),
            SleepTickAction::ResumeFromSleep
        );

        // With toggle ON, waking up triggers ResumeFromSleep.
        state.set(Ok(sleep::SleepStatus::Awake));
        assert_eq!(
            evaluate_sleep_tick(true, true, false, &mut ctrl),
            SleepTickAction::ResumeFromSleep
        );

        // Waking up when not paused is a no-op.
        ctrl.reset();
        state.set(Ok(sleep::SleepStatus::Sleeping));
        let _ = ctrl.poll();
        state.set(Ok(sleep::SleepStatus::Awake));
        assert_eq!(
            evaluate_sleep_tick(true, false, true, &mut ctrl),
            SleepTickAction::None
        );
    }

    #[test]
    fn runtime_config_toggles_and_stop_reset_state_cleanly() {
        let _guard = GLOBAL_STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(canopus_mod_prepare(core::ptr::null()), 0);

        // Defaults after prepare
        assert!(!is_sleep_pause_enabled());
        assert!(is_auto_free_enabled());
        assert!(is_export_enabled());
        assert!(!has_active_recording());
        assert!(!ui::sleep_paused());
        assert_eq!(ui::export_state(), ui::ExportUiState::AwaitingConsent);

        // Export toggle updates UI export state
        set_export_enabled(false);
        assert!(!is_export_enabled());
        assert_eq!(ui::export_state(), ui::ExportUiState::Idle);
        set_export_enabled(true);
        assert!(is_export_enabled());
        assert_eq!(ui::export_state(), ui::ExportUiState::AwaitingConsent);

        // A missing filesystem must never change persisted auto-free state.
        set_auto_free_enabled(core::ptr::null(), false);
        assert!(is_auto_free_enabled());
        set_auto_free_enabled(core::ptr::null(), true);
        assert!(is_auto_free_enabled());

        // Turning OFF sleep pause while PAUSED_FOR_SLEEP clears pause & UI hook immediately
        let (services, mut ctx) = make_mock_context();
        ctx.services = core::ptr::from_ref(&services).cast();
        let ptr = core::ptr::from_ref(&ctx).cast();
        set_sleep_pause_enabled(ptr, true);
        assert!(is_sleep_pause_enabled());
        PAUSED_FOR_SLEEP.store(true, Ordering::Release);
        ui::set_sleep_paused(true);
        assert!(has_active_recording());

        set_sleep_pause_enabled(ptr, false);
        assert!(!is_sleep_pause_enabled());
        assert!(!PAUSED_FOR_SLEEP.load(Ordering::Acquire));
        assert!(!ui::sleep_paused());
        assert!(!has_active_recording());

        // canopus_mod_stop resets all UI & sleep state cleanly
        set_export_enabled(true);
        ui::set_export_state(ui::ExportUiState::Transferring);
        PAUSED_FOR_SLEEP.store(true, Ordering::Release);
        ui::set_sleep_paused(true);
        assert_eq!(canopus_mod_stop(core::ptr::null()), 0);
        assert!(!is_export_enabled());
        assert!(!has_active_recording());
        assert!(!ui::sleep_paused());
        assert_eq!(ui::export_state(), ui::ExportUiState::Idle);
    }

    #[test]
    fn next_session_id_uses_realtime_monotonic_and_seq_without_collision() {
        let id_a = build_session_id(1_700_000_000_000, 12_345, 1);
        let id_b = build_session_id(1_700_000_060_000, 12_345, 1);
        assert_ne!(id_a, id_b);
        assert_eq!(&id_a[0..8], &1_700_000_000_000u64.to_le_bytes());
        assert_eq!(&id_a[8..12], &12_345u32.to_le_bytes());
        assert_eq!(&id_a[12..16], &1u32.to_le_bytes());

        // Null context safely returns 0 epoch, 0 pending wavs, and strictly monotonic unique IDs
        assert_eq!(current_epoch_ms(core::ptr::null()), 0);
        assert_eq!(pending_wav_count(core::ptr::null()), 0);
        let s1 = next_session_id(core::ptr::null());
        let s2 = next_session_id(core::ptr::null());
        assert_ne!(s1, s2);

        // Real fake CanopusContext with SVC_TIME v1
        unsafe extern "C" fn fake_monotonic(_ctx: *const ContextV1) -> u32 { 0x1122_3344 }
        unsafe extern "C" fn fake_realtime(_ctx: *const ContextV1) -> u64 { 0x0190_AABB_CCDD_EEFF }
        unsafe extern "C" fn fake_sleep(_ctx: *const ContextV1, _ms: u32) {}
        unsafe extern "C" fn fake_tcreate(_ctx: *const ContextV1, _: u32, _: i32, _: CbTimer, _: *mut c_void) -> i32 { -1 }
        unsafe extern "C" fn fake_tctl(_ctx: *const ContextV1, _: i32) -> i32 { -1 }
        unsafe extern "C" fn fake_tbg(_ctx: *const ContextV1, _: i32, _: i32) -> i32 { -1 }

        let time_obj = CanopusTimeObj {
            monotonic_ms: fake_monotonic,
            realtime_ms: fake_realtime,
            sleep_ms: fake_sleep,
            timer_create: fake_tcreate,
            timer_start: fake_tctl,
            timer_stop: fake_tctl,
            timer_destroy: fake_tctl,
            timer_set_background: fake_tbg,
        };
        let mut group_version = [0u8; SVC_GROUP_COUNT as usize];
        group_version[SVC_TIME as usize] = 1;
        let services = ServicesV1Head {
            struct_size: core::mem::size_of::<ServicesV1Head>() as u32,
            group_version,
        };
        let ctx = CanopusContext {
            struct_size: core::mem::size_of::<CanopusContext>() as u32,
            abi: ABI_MAJOR as u32,
            services: core::ptr::from_ref(&services).cast(),
            slot: 0,
            target_id: core::ptr::null(),
            module_id: core::ptr::null(),
            fs: core::ptr::null(),
            kv: core::ptr::null(),
            mem: core::ptr::null(),
            time: core::ptr::from_ref(&time_obj),
            hook: core::ptr::null(),
            log: core::ptr::null(),
            notify: core::ptr::null(),
            system: core::ptr::null(),
            bt: core::ptr::null(),
            haptics: core::ptr::null(),
            display: core::ptr::null(),
            bus: core::ptr::null(),
            ui: core::ptr::null(),
            connect: core::ptr::null(),
            launcher: core::ptr::null(),
            quickapp: core::ptr::null(),
        };
        let ctx_ptr = core::ptr::from_ref(&ctx).cast::<ContextV1>();
        assert_eq!(current_epoch_ms(ctx_ptr), 0x0190_AABB_CCDD_EEFF);
        let sid = next_session_id(ctx_ptr);
        assert_eq!(&sid[0..8], &0x0190_AABB_CCDD_EEFFu64.to_le_bytes());
        assert_eq!(&sid[8..12], &0x1122_3344u32.to_le_bytes());
    }

    #[test]
    fn export_ui_state_transitions_cover_full_sync_lifecycle() {
        use ui::ExportUiState::*;

        // Export disabled always resolves to Idle
        assert_eq!(next_export_ui_state(Transferring, false, false, Some(132), 0), Idle);

        // HELLO transitions Idle -> AwaitingConsent, keeps Verified
        assert_eq!(next_export_ui_state(Idle, true, false, Some(129), 0), AwaitingConsent);
        assert_eq!(next_export_ui_state(Verified, true, false, Some(129), 0), Verified);

        // LIST / SELECT / READ -> Transferring
        assert_eq!(next_export_ui_state(AwaitingConsent, true, false, Some(130), 0), Transferring);
        assert_eq!(next_export_ui_state(AwaitingConsent, true, false, Some(131), 0), Transferring);
        assert_eq!(next_export_ui_state(Transferring, true, false, Some(132), 0), Transferring);

        // COMMIT -> Verified, and subsequent CLOSE preserves Verified
        assert_eq!(next_export_ui_state(Transferring, true, false, Some(133), 0), Verified);
        assert_eq!(next_export_ui_state(Verified, true, false, Some(134), 0), Verified);

        // CLOSE without commit returns to AwaitingConsent
        assert_eq!(next_export_ui_state(Transferring, true, false, Some(134), 0), AwaitingConsent);

        // Disconnect via CONNECT_NOT_LISTENING returns Transferring -> AwaitingConsent, keeps Verified
        assert_eq!(
            next_export_ui_state(Transferring, true, false, Some(132), CONNECT_NOT_LISTENING),
            AwaitingConsent
        );
        assert_eq!(
            next_export_ui_state(Verified, true, false, Some(133), CONNECT_NOT_LISTENING),
            Verified
        );

        // Disconnect detected by remote_listening() == 0 before send() resets Transferring -> AwaitingConsent
        assert_eq!(
            next_export_ui_state(Transferring, true, true, None, 0),
            AwaitingConsent
        );
        assert_eq!(
            next_export_ui_state(Verified, true, true, None, 0),
            Verified
        );

        // Failed send (negative error code) must NOT falsely transition COMMIT to Verified
        assert_eq!(
            next_export_ui_state(Transferring, true, false, Some(133), -11),
            Transferring
        );
    }

    #[test]
    fn evaluate_sleep_tick_self_heals_if_awake_while_paused_without_edge() {
        let (src, state) = MockSleepSource::new(sleep::SleepStatus::Awake);
        let mut ctrl = sleep::SleepController::new(src);
        // ctrl.is_sleeping() is false, paused_for_sleep is true, firmware says Awake -> must resume!
        state.set(Ok(sleep::SleepStatus::Awake));
        assert_eq!(
            evaluate_sleep_tick(true, true, false, &mut ctrl),
            SleepTickAction::ResumeFromSleep
        );
        // Transient error while paused does NOT spuriously resume
        state.set(Err(sleep::SleepError::InvalidState(99)));
        assert_eq!(
            evaluate_sleep_tick(true, true, false, &mut ctrl),
            SleepTickAction::None
        );
    }

    #[test]
    fn start_recording_rejects_reentry_while_paused_without_corrupting_session() {
        let _guard = GLOBAL_STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(canopus_mod_prepare(core::ptr::null()), 0);
        let sid_orig = [0xAA; 16];
        let sid_dup = [0xBB; 16];
        unsafe { *core::ptr::addr_of_mut!(ACTIVE_SESSION_ID) = Some(sid_orig); }
        PAUSED_FOR_SLEEP.store(true, Ordering::Release);
        ui::set_sleep_paused(true);

        assert_eq!(
            start_recording(core::ptr::null(), sid_dup),
            Err(capture_pipeline::PipelineError::AlreadyRunning)
        );
        // Original session ID and sleep-paused state must remain intact
        assert_eq!(unsafe { *core::ptr::addr_of!(ACTIVE_SESSION_ID) }, Some(sid_orig));
        assert!(PAUSED_FOR_SLEEP.load(Ordering::Acquire));
        assert!(ui::sleep_paused());

        assert_eq!(stop_recording(), Ok(()));
    }

    #[test]
    fn sleep_resume_failure_clears_pause_and_surfaces_ui_error_phase() {
        let _guard = GLOBAL_STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(canopus_mod_prepare(core::ptr::null()), 0);

        // Simulate recording started while sleeping (PAUSED_FOR_SLEEP = true, ACTIVE_SESSION_ID = Some)
        unsafe { *core::ptr::addr_of_mut!(ACTIVE_SESSION_ID) = Some([0x77; 16]); }
        PAUSED_FOR_SLEEP.store(true, Ordering::Release);
        ui::set_sleep_paused(true);
        assert!(has_active_recording());

        // Resuming with null ctx causes deferred start_recording to fail:
        // must clear pause, clear ACTIVE_SESSION_ID, and surface RecordingUiState::Error (no zombie Recording).
        assert!(unsafe { resume_from_sleep_pause(core::ptr::null()) }.is_err());
        assert!(!PAUSED_FOR_SLEEP.load(Ordering::Acquire));
        assert!(!ui::sleep_paused());
        assert!(!has_active_recording());
        assert_eq!(unsafe { *core::ptr::addr_of!(ACTIVE_SESSION_ID) }, None);
        assert_eq!(ui::snapshot().recording, ui::RecordingUiState::Error);

        // Stopping clears Error phase cleanly back to Idle
        assert_eq!(stop_recording(), Ok(()));
        assert_eq!(ui::snapshot().recording, ui::RecordingUiState::Idle);
    }

    // ---- Real CanopusContext C-vtable harness for end-to-end tests ----
    struct MockVfsState {
        files: std::collections::BTreeMap<std::string::String, std::vec::Vec<u8>>,
        fds: std::collections::BTreeMap<i32, (std::string::String, usize)>,
        next_fd: i32,
        dirs: std::collections::BTreeMap<usize, (std::vec::Vec<std::string::String>, usize)>,
        next_dir: usize,
        remote_listening: i32,
        send_rc: i32,
        sent_frames: std::vec::Vec<std::vec::Vec<u8>>,
        realtime_ms: u64,
        monotonic_ms: u32,
    }

    impl MockVfsState {
        fn new() -> Self {
            Self {
                files: std::collections::BTreeMap::new(),
                fds: std::collections::BTreeMap::new(),
                next_fd: 3,
                dirs: std::collections::BTreeMap::new(),
                next_dir: 1,
                remote_listening: 1,
                send_rc: 0,
                sent_frames: std::vec::Vec::new(),
                realtime_ms: 1_750_000_000_000,
                monotonic_ms: 1000,
            }
        }
    }

    std::thread_local! {
        static MOCK_VFS: core::cell::RefCell<MockVfsState> = core::cell::RefCell::new(MockVfsState::new());
    }

    unsafe fn cstr_to_string(p: *const c_char) -> std::string::String {
        if p.is_null() {
            return std::string::String::new();
        }
        let mut len = 0usize;
        while *p.add(len) != 0 {
            len += 1;
        }
        let slice = core::slice::from_raw_parts(p.cast::<u8>(), len);
        std::string::String::from_utf8_lossy(slice).into_owned()
    }

    unsafe extern "C" fn vfs_open(_ctx: *const ContextV1, path: *const c_char, flags: u32) -> i32 {
        let k = cstr_to_string(path);
        MOCK_VFS.with(|cell| {
            let mut s = cell.borrow_mut();
            if !s.files.contains_key(&k) {
                if flags & FS_CREATE == 0 {
                    return -2;
                }
                s.files.insert(k.clone(), std::vec::Vec::new());
            } else if flags & FS_TRUNC != 0 {
                s.files.get_mut(&k).unwrap().clear();
            }
            let fd = s.next_fd;
            s.next_fd += 1;
            let pos = if flags & FS_APPEND != 0 {
                s.files.get(&k).map(|v| v.len()).unwrap_or(0)
            } else {
                0
            };
            s.fds.insert(fd, (k, pos));
            fd
        })
    }

    unsafe extern "C" fn vfs_read(_ctx: *const ContextV1, fd: i32, buf: *mut c_void, size: u32) -> i32 {
        let out = core::slice::from_raw_parts_mut(buf.cast::<u8>(), size as usize);
        MOCK_VFS.with(|cell| {
            let mut s = cell.borrow_mut();
            let Some((path, pos)) = s.fds.get(&fd).cloned() else { return -9; };
            let Some(data) = s.files.get(&path) else { return -9; };
            if pos >= data.len() {
                return 0;
            }
            let n = out.len().min(data.len() - pos);
            out[..n].copy_from_slice(&data[pos..pos + n]);
            s.fds.get_mut(&fd).unwrap().1 = pos + n;
            n as i32
        })
    }

    unsafe extern "C" fn vfs_write(_ctx: *const ContextV1, fd: i32, buf: *const c_void, size: u32) -> i32 {
        let inp = core::slice::from_raw_parts(buf.cast::<u8>(), size as usize);
        MOCK_VFS.with(|cell| {
            let mut s = cell.borrow_mut();
            let Some((path, pos)) = s.fds.get(&fd).cloned() else { return -9; };
            let Some(file) = s.files.get_mut(&path) else { return -9; };
            if pos + inp.len() > file.len() {
                file.resize(pos + inp.len(), 0);
            }
            file[pos..pos + inp.len()].copy_from_slice(inp);
            s.fds.get_mut(&fd).unwrap().1 = pos + inp.len();
            inp.len() as i32
        })
    }

    unsafe extern "C" fn vfs_seek(_ctx: *const ContextV1, fd: i32, offset: i64, whence: i32) -> i64 {
        MOCK_VFS.with(|cell| {
            let mut s = cell.borrow_mut();
            let Some((path, pos)) = s.fds.get(&fd).cloned() else { return -9; };
            let len = s.files.get(&path).map(|v| v.len() as i64).unwrap_or(0);
            let new_pos = match whence {
                FS_SEEK_SET => offset,
                FS_SEEK_CUR => pos as i64 + offset,
                FS_SEEK_END => len + offset,
                _ => return -22,
            };
            if new_pos < 0 { return -22; }
            s.fds.get_mut(&fd).unwrap().1 = new_pos as usize;
            new_pos
        })
    }

    unsafe extern "C" fn vfs_tell(_ctx: *const ContextV1, fd: i32) -> i64 {
        MOCK_VFS.with(|cell| cell.borrow().fds.get(&fd).map(|(_, p)| *p as i64).unwrap_or(-9))
    }

    unsafe extern "C" fn vfs_size(_ctx: *const ContextV1, fd: i32) -> i64 {
        MOCK_VFS.with(|cell| {
            let s = cell.borrow();
            let Some((path, _)) = s.fds.get(&fd) else { return -9; };
            s.files.get(path).map(|v| v.len() as i64).unwrap_or(-9)
        })
    }

    unsafe extern "C" fn vfs_sync(_ctx: *const ContextV1, _fd: i32) -> i32 { 0 }

    unsafe extern "C" fn vfs_close(_ctx: *const ContextV1, fd: i32) -> i32 {
        MOCK_VFS.with(|cell| if cell.borrow_mut().fds.remove(&fd).is_some() { 0 } else { -9 })
    }

    unsafe extern "C" fn vfs_remove(_ctx: *const ContextV1, path: *const c_char) -> i32 {
        let k = cstr_to_string(path);
        MOCK_VFS.with(|cell| if cell.borrow_mut().files.remove(&k).is_some() { 0 } else { -2 })
    }

    unsafe extern "C" fn vfs_rename(_ctx: *const ContextV1, old: *const c_char, new: *const c_char) -> i32 {
        let ko = cstr_to_string(old);
        let kn = cstr_to_string(new);
        MOCK_VFS.with(|cell| {
            let mut s = cell.borrow_mut();
            let Some(data) = s.files.remove(&ko) else { return -2; };
            s.files.insert(kn, data);
            0
        })
    }

    unsafe extern "C" fn vfs_stat(_ctx: *const ContextV1, _path: *const c_char, _out: *mut CanopusFsStat) -> i32 { -38 }

    unsafe extern "C" fn vfs_exists(_ctx: *const ContextV1, path: *const c_char) -> i32 {
        let k = cstr_to_string(path);
        MOCK_VFS.with(|cell| i32::from(cell.borrow().files.contains_key(&k)))
    }

    unsafe extern "C" fn vfs_mkdir(_ctx: *const ContextV1, _path: *const c_char) -> i32 { 0 }

    unsafe extern "C" fn vfs_opendir(_ctx: *const ContextV1, _path: *const c_char) -> *mut c_void {
        MOCK_VFS.with(|cell| {
            let mut s = cell.borrow_mut();
            let names: std::vec::Vec<std::string::String> = s.files.keys().cloned().collect();
            let id = s.next_dir;
            s.next_dir += 1;
            s.dirs.insert(id, (names, 0));
            id as *mut c_void
        })
    }

    unsafe extern "C" fn vfs_readdir(_ctx: *const ContextV1, dir: *mut c_void, out: *mut CanopusFsDirent) -> i32 {
        let id = dir as usize;
        MOCK_VFS.with(|cell| {
            let mut s = cell.borrow_mut();
            let Some((names, idx)) = s.dirs.get_mut(&id) else { return -9; };
            if *idx >= names.len() {
                return 1; // Canopus FS v1: >0 = EOF
            }
            let name = names[*idx].as_bytes();
            *idx += 1;
            let ent = &mut *out;
            ent.name = [0u8; 64];
            let n = name.len().min(63);
            ent.name[..n].copy_from_slice(&name[..n]);
            ent.is_dir = 0;
            0 // Canopus FS v1: 0 = entry read
        })
    }

    unsafe extern "C" fn vfs_closedir(_ctx: *const ContextV1, dir: *mut c_void) -> i32 {
        let id = dir as usize;
        MOCK_VFS.with(|cell| if cell.borrow_mut().dirs.remove(&id).is_some() { 0 } else { -9 })
    }

    unsafe extern "C" fn vfs_read_all(_ctx: *const ContextV1, _p: *const c_char, _b: *mut c_void, _m: u32) -> i32 { -38 }
    unsafe extern "C" fn vfs_write_all(_ctx: *const ContextV1, _p: *const c_char, _b: *const c_void, _s: u32) -> i32 { -38 }
    unsafe extern "C" fn vfs_get_data_path(_ctx: *const ContextV1, _b: *mut c_char, _m: u32) -> i32 { -38 }
    unsafe extern "C" fn vfs_rmdir(_ctx: *const ContextV1, _p: *const c_char) -> i32 { -38 }

    unsafe extern "C" fn vfs_connect_send(_ctx: *const ContextV1, _kind: u32, data: *const c_void, len: u32) -> i32 {
        let frame = core::slice::from_raw_parts(data.cast::<u8>(), len as usize).to_vec();
        MOCK_VFS.with(|cell| {
            let mut s = cell.borrow_mut();
            s.sent_frames.push(frame);
            s.send_rc
        })
    }

    unsafe extern "C" fn vfs_connect_listen(_ctx: *const ContextV1, _cb: Option<CbConnect>, _user: *mut c_void) -> i32 { 0 }

    unsafe extern "C" fn vfs_connect_remote_listening(_ctx: *const ContextV1) -> i32 {
        MOCK_VFS.with(|cell| cell.borrow().remote_listening)
    }

    unsafe extern "C" fn vfs_monotonic_ms(_ctx: *const ContextV1) -> u32 {
        MOCK_VFS.with(|cell| cell.borrow().monotonic_ms)
    }

    unsafe extern "C" fn vfs_realtime_ms(_ctx: *const ContextV1) -> u64 {
        MOCK_VFS.with(|cell| cell.borrow().realtime_ms)
    }

    unsafe extern "C" fn vfs_sleep_ms(_ctx: *const ContextV1, _ms: u32) {}
    unsafe extern "C" fn vfs_timer_create(_ctx: *const ContextV1, _: u32, _: i32, _: CbTimer, _: *mut c_void) -> i32 { -1 }
    unsafe extern "C" fn vfs_timer_ctl(_ctx: *const ContextV1, _: i32) -> i32 { 0 }
    unsafe extern "C" fn vfs_timer_bg(_ctx: *const ContextV1, _: i32, _: i32) -> i32 { 0 }

    static MOCK_FS_OBJ: CanopusFsObj = CanopusFsObj {
        open: vfs_open,
        read: vfs_read,
        write: vfs_write,
        seek: vfs_seek,
        tell: vfs_tell,
        size: vfs_size,
        sync: vfs_sync,
        close: vfs_close,
        remove: vfs_remove,
        rename: vfs_rename,
        stat: vfs_stat,
        exists: vfs_exists,
        mkdir: vfs_mkdir,
        opendir: vfs_opendir,
        readdir: vfs_readdir,
        closedir: vfs_closedir,
        read_all: vfs_read_all,
        write_all: vfs_write_all,
        get_data_path: vfs_get_data_path,
        rmdir: vfs_rmdir,
    };

    static MOCK_CONNECT_OBJ: CanopusConnectObj = CanopusConnectObj {
        send: vfs_connect_send,
        listen: vfs_connect_listen,
        remote_listening: vfs_connect_remote_listening,
    };

    static MOCK_TIME_OBJ: CanopusTimeObj = CanopusTimeObj {
        monotonic_ms: vfs_monotonic_ms,
        realtime_ms: vfs_realtime_ms,
        sleep_ms: vfs_sleep_ms,
        timer_create: vfs_timer_create,
        timer_start: vfs_timer_ctl,
        timer_stop: vfs_timer_ctl,
        timer_destroy: vfs_timer_ctl,
        timer_set_background: vfs_timer_bg,
    };

    fn make_mock_context() -> (ServicesV1Head, CanopusContext) {
        let mut group_version = [0u8; SVC_GROUP_COUNT as usize];
        group_version[SVC_FS as usize] = 1;
        group_version[SVC_TIME as usize] = 1;
        group_version[SVC_CONNECT as usize] = 1;
        let services = ServicesV1Head {
            struct_size: core::mem::size_of::<ServicesV1Head>() as u32,
            group_version,
        };
        let ctx = CanopusContext {
            struct_size: core::mem::size_of::<CanopusContext>() as u32,
            abi: ABI_MAJOR as u32,
            services: core::ptr::null(),
            slot: 0,
            target_id: core::ptr::null(),
            module_id: core::ptr::null(),
            fs: &MOCK_FS_OBJ,
            kv: core::ptr::null(),
            mem: core::ptr::null(),
            time: &MOCK_TIME_OBJ,
            hook: core::ptr::null(),
            log: core::ptr::null(),
            notify: core::ptr::null(),
            system: core::ptr::null(),
            bt: core::ptr::null(),
            haptics: core::ptr::null(),
            display: core::ptr::null(),
            bus: core::ptr::null(),
            ui: core::ptr::null(),
            connect: &MOCK_CONNECT_OBJ,
            launcher: core::ptr::null(),
            quickapp: core::ptr::null(),
        };
        (services, ctx)
    }

    #[test]
    fn explicit_start_retries_a_failed_save_without_reboot() {
        let _guard = GLOBAL_STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        MOCK_VFS.with(|c| *c.borrow_mut() = MockVfsState::new());
        let (mut services, mut ctx) = make_mock_context();
        services.group_version[SVC_TIME as usize] = 2;
        ctx.services = core::ptr::from_ref(&services).cast();
        let ptr = core::ptr::from_ref(&ctx).cast();
        assert_eq!(canopus_mod_prepare(ptr), 0);
        assert_eq!(activate(ptr), 0);
        TIMER_ID.store(7, Ordering::Release);
        MOCK_VFS.with(|c| {
            c.borrow_mut().files.insert("open.tmp".into(), std::vec![42; 80]);
            c.borrow_mut().files.insert("session.bin".into(), std::vec![0; 4]);
        });
        let result = start_recording(ptr, [7; 16]);
        let _ = canopus_mod_stop(ptr);
        assert_eq!(result, Err(capture_pipeline::PipelineError::SinkIo));
        assert!(MOCK_VFS.with(|c| c.borrow().files.get("1.pcm") == Some(&std::vec![42; 80])));
    }

    #[test]
    fn missing_drain_timer_rejects_start_before_touching_storage() {
        let _guard = GLOBAL_STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        MOCK_VFS.with(|c| *c.borrow_mut() = MockVfsState::new());
        let (mut services, mut ctx) = make_mock_context();
        services.group_version[SVC_TIME as usize] = 2;
        ctx.services = core::ptr::from_ref(&services).cast();
        let ptr = core::ptr::from_ref(&ctx).cast();
        assert_eq!(canopus_mod_prepare(ptr), 0);
        assert_eq!(activate(ptr), 0);
        let result = start_recording(ptr, [7; 16]);
        let _ = canopus_mod_stop(ptr);
        assert_eq!(result, Err(capture_pipeline::PipelineError::NotRunning));
        assert!(MOCK_VFS.with(|c| c.borrow().files.is_empty()));
    }

    #[test]
    fn activate_loads_config_and_toggles_persist_via_canopus_fs_vtable() {
        let _guard = GLOBAL_STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        MOCK_VFS.with(|c| *c.borrow_mut() = MockVfsState::new());
        let (services, mut ctx) = make_mock_context();
        ctx.services = core::ptr::from_ref(&services).cast();
        let ctx_ptr = core::ptr::from_ref(&ctx).cast::<ContextV1>();

        assert_eq!(canopus_mod_prepare(ctx_ptr), 0);
        assert_eq!(activate(ctx_ptr), 0);
        // Missing config.bin -> defaults
        assert!(!is_sleep_pause_enabled());
        assert!(is_auto_free_enabled());
        assert!(is_export_enabled());

        // Toggle both settings -> persists config.bin through CanopusFsObj
        set_sleep_pause_enabled(ctx_ptr, true);
        set_auto_free_enabled(ctx_ptr, false);
        assert!(MOCK_VFS.with(|c| c.borrow().files.contains_key("config.bin")));
        assert!(!MOCK_VFS.with(|c| c.borrow().files.contains_key("config.tmp")));

        // Full module restart cycle: stop -> prepare (resets atomics) -> activate (reloads config.bin)
        let _ = canopus_mod_stop(ctx_ptr);
        assert_eq!(canopus_mod_prepare(ctx_ptr), 0);
        assert!(!is_sleep_pause_enabled());
        assert!(is_auto_free_enabled());
        assert_eq!(activate(ctx_ptr), 0);
        assert!(is_sleep_pause_enabled());
        assert!(!is_auto_free_enabled());

        // Corrupt config.bin -> activate safely falls back to defaults without panicking
        MOCK_VFS.with(|c| {
            c.borrow_mut().files.insert("config.bin".into(), std::vec![0xFF; 16]);
        });
        let _ = canopus_mod_stop(ctx_ptr);
        assert_eq!(canopus_mod_prepare(ctx_ptr), 0);
        assert_eq!(activate(ctx_ptr), 0);
        assert!(!is_sleep_pause_enabled());
        assert!(is_auto_free_enabled());

        let _ = canopus_mod_stop(ctx_ptr);
    }

    #[test]
    fn on_message_end_to_end_updates_export_ui_and_auto_reclaims_wav() {
        let _guard = GLOBAL_STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _mic_guard = crate::mic::MIC_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        MOCK_VFS.with(|c| *c.borrow_mut() = MockVfsState::new());
        let (services, mut ctx) = make_mock_context();
        ctx.services = core::ptr::from_ref(&services).cast();
        let ctx_ptr = core::ptr::from_ref(&ctx).cast::<ContextV1>();

        assert_eq!(canopus_mod_prepare(ctx_ptr), 0);
        assert_eq!(activate(ctx_ptr), 0);

        // Produce a real sealed WAV segment + DRI2 index via CanopusFsSink + CapturePipeline
        struct PlentySpace;
        impl fs_space::SpaceQuery for PlentySpace {
            fn query_data_space(&self) -> Option<fs_space::SpaceReport> {
                Some(fs_space::SpaceReport {
                    block_size: 4096,
                    total_bytes: 32 * 1024 * 1024,
                    free_bytes: 32 * 1024 * 1024,
                    avail_bytes: 32 * 1024 * 1024,
                })
            }
        }
        struct FakeMicOps;
        impl mic::FirmwareMicOps for FakeMicOps {
            fn verify_firmware(&self) -> Result<(), mic::MicError> { Ok(()) }
            unsafe fn open(&self, _: &mic::NuttxAudioCfg) -> *mut c_void { 0x1 as *mut c_void }
            unsafe fn start(&self, _: *mut c_void) -> u32 { 0 }
            unsafe fn stop(&self, _: *mut c_void) -> u32 { 0 }
            unsafe fn close(&self, _: *mut c_void) -> u32 { 0 }
        }

        let sid = next_session_id(ctx_ptr);
        let sink = capture_pipeline::CanopusFsSink::new_with_epoch(
            ctx_ptr,
            &MOCK_FS_OBJ,
            PlentySpace,
            sid,
            1_750_000_000_000,
        )
        .unwrap();
        let mut pipe = capture_pipeline::CapturePipeline::new(
            mic::MicCapture::with_ops(FakeMicOps),
            fs_space::DEFAULT_RESERVE_BYTES,
        );
        pipe.start(sink).unwrap();
        let mut raw = [0u8; 640];
        for i in 0..320 {
            let s = (i as u16).to_le_bytes();
            raw[2 * i] = s[0];
            raw[2 * i + 1] = s[1];
        }
        unsafe { mic::af_capture_callback(raw.as_mut_ptr(), 640); }
        pipe.poll_drain().unwrap();
        pipe.stop_and_finalize(REASON_NORMAL).unwrap();

        assert_eq!(pending_wav_count(ctx_ptr), 1);

        // Export and destructive reclamation require distinct decisions.
        set_auto_free_enabled(ctx_ptr, true);
        set_export_enabled(true);
        let send_req = |op: u8, req: u32, seg: u32, off: u32, payload: &[u8]| -> std::vec::Vec<u8> {
            let mut frame = [0u8; 480];
            let n = protocol::encode(op, 7, req, seg, off, payload, &mut frame).unwrap();
            MOCK_VFS.with(|c| c.borrow_mut().sent_frames.clear());
            unsafe {
                on_message(ctx_ptr, 2, frame.as_ptr().cast(), n as u32, core::ptr::null_mut());
            }
            MOCK_VFS.with(|c| c.borrow().sent_frames.last().cloned().unwrap_or_default())
        };

        // 1. HELLO
        let r1 = send_req(1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
        assert_eq!(r1[3], 129);
        assert_eq!(ui::export_state(), ui::ExportUiState::AwaitingConsent);

        // 2. LIST -> Transferring
        let r2 = send_req(2, 2, 0, 0, &[0x81, 0]);
        assert_eq!(r2[3], 130);
        assert_eq!(ui::export_state(), ui::ExportUiState::Transferring);
        // Extract 16-byte object ID from LIST response payload: [0x82, next=0, 0x81, 0x87, 0x50, <16B id>, ...]
        let id_start = 32 + 5;
        let obj_id: [u8; 16] = r2[id_start..id_start + 16].try_into().unwrap();

        // Test disconnect detected via remote_listening() == 0 resets Transferring -> AwaitingConsent
        MOCK_VFS.with(|c| c.borrow_mut().remote_listening = 0);
        let mut dummy = [0u8; 480];
        let dn = protocol::encode(2, 7, 3, 0, 0, &[0x81, 0], &mut dummy).unwrap();
        unsafe { on_message(ctx_ptr, 2, dummy.as_ptr().cast(), dn as u32, core::ptr::null_mut()); }
        assert_eq!(ui::export_state(), ui::ExportUiState::AwaitingConsent);
        MOCK_VFS.with(|c| c.borrow_mut().remote_listening = 1);

        // Start a fresh transfer (transfer_id = 8) to completion: HELLO -> LIST -> SELECT -> READ -> COMMIT -> CLOSE
        let send_req2 = |op: u8, req: u32, seg: u32, off: u32, payload: &[u8]| -> std::vec::Vec<u8> {
            let mut frame = [0u8; 480];
            let n = protocol::encode(op, 8, req, seg, off, payload, &mut frame).unwrap();
            MOCK_VFS.with(|c| c.borrow_mut().sent_frames.clear());
            unsafe {
                on_message(ctx_ptr, 2, frame.as_ptr().cast(), n as u32, core::ptr::null_mut());
            }
            MOCK_VFS.with(|c| c.borrow().sent_frames.last().cloned().unwrap_or_default())
        };

        assert_eq!(send_req2(1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1])[3], 129);
        assert_eq!(send_req2(2, 2, 0, 0, &[0x81, 0])[3], 130);
        assert_eq!(ui::export_state(), ui::ExportUiState::Transferring);

        // 3. SELECT (null token) -> returns [0x84, 0x50 <16B token>, 0x58 0x20 <32B hash>, ...]
        let mut sel_payload = std::vec::Vec::new();
        sel_payload.extend_from_slice(&[0x82, 0x50]);
        sel_payload.extend_from_slice(&obj_id);
        sel_payload.push(0xf6);
        let r3 = send_req2(3, 3, 0, 0, &sel_payload);
        assert_eq!(r3[3], 131);
        assert_eq!(ui::export_state(), ui::ExportUiState::Transferring);
        let token: [u8; 16] = r3[32 + 2..32 + 18].try_into().unwrap();
        let hash: [u8; 32] = r3[32 + 20..32 + 52].try_into().unwrap();

        // 4. COMMIT with negative send_rc (-11) -> must NOT falsely claim Verified
        let mut commit_payload = std::vec::Vec::new();
        commit_payload.extend_from_slice(&[0x83, 0x50]);
        commit_payload.extend_from_slice(&token);
        commit_payload.push(0x50);
        commit_payload.extend_from_slice(&obj_id);
        commit_payload.extend_from_slice(&[0x58, 0x20]);
        commit_payload.extend_from_slice(&hash);

        MOCK_VFS.with(|c| c.borrow_mut().send_rc = -11);
        let r4_fail = send_req2(5, 4, 0, 0, &commit_payload);
        assert_eq!(r4_fail[3], 133);
        assert_eq!(ui::export_state(), ui::ExportUiState::Transferring);

        // Retry same COMMIT request (req=4 replay) with send_rc = 0 -> Verified + auto_reclaim deleted 1.wav!
        MOCK_VFS.with(|c| c.borrow_mut().send_rc = 0);
        let r4_ok = send_req2(5, 4, 0, 0, &commit_payload);
        assert_eq!(r4_ok[3], 133);
        assert_eq!(ui::export_state(), ui::ExportUiState::Verified);
        assert_eq!(pending_wav_count(ctx_ptr), 0);

        // 5. CLOSE -> preserves Verified
        let r5 = send_req2(6, 5, 0, 0, &[0x80]);
        assert_eq!(r5[3], 134);
        assert_eq!(ui::export_state(), ui::ExportUiState::Verified);

        let _ = canopus_mod_stop(ctx_ptr);
    }

    #[test]
    fn sleep_resume_latches_wall_clock_epoch_into_seg_times() {
        let _guard = GLOBAL_STATE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _mic_guard = crate::mic::MIC_GLOBAL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        MOCK_VFS.with(|c| *c.borrow_mut() = MockVfsState::new());
        let (services, mut ctx) = make_mock_context();
        ctx.services = core::ptr::from_ref(&services).cast();
        let ctx_ptr = core::ptr::from_ref(&ctx).cast::<ContextV1>();

        struct PlentySpace;
        impl fs_space::SpaceQuery for PlentySpace {
            fn query_data_space(&self) -> Option<fs_space::SpaceReport> {
                Some(fs_space::SpaceReport {
                    block_size: 4096,
                    total_bytes: 32 * 1024 * 1024,
                    free_bytes: 32 * 1024 * 1024,
                    avail_bytes: 32 * 1024 * 1024,
                })
            }
        }
        struct FakeMicOps;
        impl mic::FirmwareMicOps for FakeMicOps {
            fn verify_firmware(&self) -> Result<(), mic::MicError> { Ok(()) }
            unsafe fn open(&self, _: &mic::NuttxAudioCfg) -> *mut c_void { 0x1 as *mut c_void }
            unsafe fn start(&self, _: *mut c_void) -> u32 { 0 }
            unsafe fn stop(&self, _: *mut c_void) -> u32 { 0 }
            unsafe fn close(&self, _: *mut c_void) -> u32 { 0 }
        }

        let start_epoch = 1_750_000_000_000u64;
        let wake_epoch = 1_750_028_800_000u64; // +8 hours
        let sink = capture_pipeline::CanopusFsSink::new_with_epoch(
            ctx_ptr,
            &MOCK_FS_OBJ,
            PlentySpace,
            [0x55; 16],
            start_epoch,
        )
        .unwrap();
        let mut pipe = capture_pipeline::CapturePipeline::new(
            mic::MicCapture::with_ops(FakeMicOps),
            fs_space::DEFAULT_RESERVE_BYTES,
        );
        pipe.start(sink).unwrap();

        let mut raw = [0u8; 640];
        unsafe { mic::af_capture_callback(raw.as_mut_ptr(), 640); }
        pipe.poll_drain().unwrap();

        // Pause for sleep -> seals seg 1 at start_epoch
        pipe.pause_for_sleep().unwrap();
        assert!(!pipe.is_running());
        assert!(pipe.has_active_session());

        // Resume after 8h sleep with new wall-clock epoch
        pipe.set_current_epoch_ms(wake_epoch);
        pipe.resume_from_sleep().unwrap();
        unsafe { mic::af_capture_callback(raw.as_mut_ptr(), 640); }
        pipe.poll_drain().unwrap();

        pipe.stop_and_finalize(REASON_NORMAL).unwrap();

        let cfs = storage::CanopusFs::new(ctx_ptr, &MOCK_FS_OBJ);
        let mut times = [(1u64, 0u64), (2u64, 0u64)];
        storage::load_segment_times(&cfs, 0, &mut times).unwrap();
        assert_eq!(times[0], (1, start_epoch));
        assert_eq!(times[1], (2, wake_epoch));
    }
}
