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
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use daily_record_core::segment_index::REASON_NORMAL;
use crate::storage::FsOps;

pub mod capture_pipeline;
pub mod consent;
pub mod fs_space;
pub mod heap;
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
static EXPORT_ENABLED: AtomicBool = AtomicBool::new(false);
static EXPORT_GEN: AtomicU32 = AtomicU32::new(1);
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

struct DeviceTransport { ctx: *const ContextV1, connect: *const CanopusConnectObj, generation: Option<u64> }
impl endpoint::Transport for DeviceTransport {
    fn listening(&mut self) -> bool { unsafe { ((*self.connect).remote_listening)(self.ctx) == 1 } }
    fn generation(&self) -> Option<u64> { self.generation }
    fn send(&mut self, frame: &[u8]) -> i32 { unsafe { ((*self.connect).send)(self.ctx, 2, frame.as_ptr().cast(), frame.len() as u32) } }
}

/// Gate watch-side CanopusConnect export on explicit local user consent/toggle.
pub fn set_export_enabled(enabled: bool) {
    EXPORT_GEN.fetch_add(1, Ordering::AcqRel);
    EXPORT_ENABLED.store(enabled, Ordering::Release);
    if !enabled {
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
    EXPORT_ENABLED.store(false, Ordering::Release);
    EXPORT_GEN.fetch_add(1, Ordering::AcqRel);
    CONNECT_STATUS.store(-38, Ordering::Release);
    PAUSED_FOR_SLEEP.store(false, Ordering::Release);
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

unsafe fn handle_sleep_tick(ctx: *const ContextV1) {
    let ctrl = &mut *core::ptr::addr_of_mut!(SLEEP_CTRL);
    let pipe = &mut *core::ptr::addr_of_mut!(PIPELINE);
    match ctrl.poll() {
        Ok(sleep::SleepTransition::EnteredSleep(_)) => {
            if pipe.is_running() {
                if pipe.pause_for_sleep().is_ok() {
                    PAUSED_FOR_SLEEP.store(true, Ordering::Release);
                    if let Some(c) = context(ctx) {
                        if services_has(ctx, SVC_LOG, 1) && !c.log.is_null() {
                            ((*c.log).info)(
                                ctx,
                                b"daily_record: paused capture (sleep detected)\0".as_ptr().cast(),
                            );
                        }
                    }
                } else {
                    let _ = pipe.stop_and_finalize(daily_record_core::segment_index::REASON_WRITE_ERROR);
                    PAUSED_FOR_SLEEP.store(false, Ordering::Release);
                    *core::ptr::addr_of_mut!(ACTIVE_SESSION_ID) = None;
                }
            }
        }
        Ok(sleep::SleepTransition::WokeUp(_)) => {
            if PAUSED_FOR_SLEEP.swap(false, Ordering::AcqRel) {
                let resumed = if pipe.has_active_session() {
                    pipe.resume_from_sleep()
                } else if let Some(sid) = *core::ptr::addr_of!(ACTIVE_SESSION_ID) {
                    start_recording(ctx, sid)
                } else {
                    Ok(())
                };
                if resumed.is_ok() {
                    if let Some(c) = context(ctx) {
                        if services_has(ctx, SVC_LOG, 1) && !c.log.is_null() {
                            ((*c.log).info)(
                                ctx,
                                b"daily_record: resumed capture (awake)\0".as_ptr().cast(),
                            );
                        }
                    }
                }
            }
        }
        Ok(sleep::SleepTransition::None) | Err(_) => {}
    }
}

unsafe extern "C" fn on_timer(ctx: *const ContextV1, id: i32, _user: *mut c_void) {
    if !ACTIVE.load(Ordering::Acquire) || TIMER_ID.load(Ordering::Acquire) != id {
        return;
    }
    handle_sleep_tick(ctx);
    let pipe = &mut *core::ptr::addr_of_mut!(PIPELINE);
    if !pipe.is_running() {
        return;
    }
    if let Err(err) = pipe.poll_drain() {
        let reason = match err {
            capture_pipeline::PipelineError::OutOfSpace => {
                daily_record_core::segment_index::REASON_NO_SPACE
            }
            capture_pipeline::PipelineError::Mic(_) => {
                daily_record_core::segment_index::REASON_CAPTURE_ERROR
            }
            _ => daily_record_core::segment_index::REASON_WRITE_ERROR,
        };
        let _ = pipe.stop_and_finalize(reason);
        PAUSED_FOR_SLEEP.store(false, Ordering::Release);
        *core::ptr::addr_of_mut!(ACTIVE_SESSION_ID) = None;
        if let Some(c) = context(ctx) {
            if services_has(ctx, SVC_LOG, 1) && !c.log.is_null() {
                ((*c.log).info)(ctx, b"daily_record: capture stopped on drain/space error\0".as_ptr().cast());
            }
        }
        return;
    }
    let ticks = CHECKPOINT_TICKS.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    if ticks % 20 == 0 {
        let _ = pipe.checkpoint_open();
    }
}

/// Starts a recording session on the owner task (ready for UI/control entrypoint).
pub fn start_recording(ctx: *const ContextV1, session_id: [u8; 16]) -> Result<(), capture_pipeline::PipelineError> {
    let Some(c) = context(ctx) else {
        return Err(capture_pipeline::PipelineError::SinkIo);
    };
    if !unsafe { services_has(ctx, SVC_FS, 1) } || c.fs.is_null() {
        return Err(capture_pipeline::PipelineError::SinkIo);
    }
    unsafe {
        *core::ptr::addr_of_mut!(ACTIVE_SESSION_ID) = Some(session_id);
        let ctrl = &mut *core::ptr::addr_of_mut!(SLEEP_CTRL);
        if let Ok(_) = ctrl.poll() {
            if ctrl.is_sleeping() {
                PAUSED_FOR_SLEEP.store(true, Ordering::Release);
                return Ok(());
            }
        }
    }
    PAUSED_FOR_SLEEP.store(false, Ordering::Release);
    let sink = capture_pipeline::CanopusFsSink::new(
        ctx,
        c.fs,
        fs_space::Q66cn179SpaceQuery::new(),
        session_id,
    )
    .map_err(|_| capture_pipeline::PipelineError::SinkIo)?;
    CHECKPOINT_TICKS.store(0, Ordering::Release);
    unsafe { (*core::ptr::addr_of_mut!(PIPELINE)).start(sink) }
}

/// Cleanly stops an active recording session and seals its final partial segment.
pub fn stop_recording() -> Result<(), capture_pipeline::PipelineError> {
    PAUSED_FOR_SLEEP.store(false, Ordering::Release);
    unsafe {
        *core::ptr::addr_of_mut!(ACTIVE_SESSION_ID) = None;
        let pipe = &mut *core::ptr::addr_of_mut!(PIPELINE);
        if pipe.has_active_session() {
            pipe.stop_and_finalize(REASON_NORMAL)
        } else {
            Ok(())
        }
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
            let rec_code = match storage::recover_pending_session(&cfs) {
                Ok(storage::StartupRecovery::Clean) => 0,
                Ok(storage::StartupRecovery::Recovered { .. }) => 1,
                Ok(storage::StartupRecovery::ClosedWithoutOpenTail) => 2,
                Err(_) => 3,
            };
            STARTUP_RECOVERY.store(rec_code, Ordering::Release);
        }
        if unsafe { services_has(ctx, SVC_TIME, 2) } && !c.time.is_null() {
            let tid = unsafe { ((*c.time).timer_create)(ctx, 50, 1, on_timer, null_mut()) };
            if tid >= 0 {
                let bg = unsafe { ((*c.time).timer_set_background)(ctx, tid, 1) };
                let st = unsafe { ((*c.time).timer_start)(ctx, tid) };
                if bg == 0 && st == 0 {
                    TIMER_ID.store(tid, Ordering::Release);
                } else {
                    unsafe { ((*c.time).timer_destroy)(ctx, tid) };
                }
            }
        }
        let status = if unsafe { services_has(ctx, SVC_CONNECT, 1) } && !c.connect.is_null() {
            unsafe { ((*c.connect).listen)(ctx, Some(on_message), core::ptr::null_mut()) }
        } else { -38 };
        CONNECT_STATUS.store(status, Ordering::Release);
        if unsafe { services_has(ctx, SVC_LOG, 1) } && !c.log.is_null() {
            let message: &[u8] = if status == 0 {
                b"E_PEER_UNVERIFIED: sensitive transfer disabled\0"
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
    if EXPORT_ENABLED.load(Ordering::Acquire) && services_has(ctx, SVC_FS, 1) && !c.fs.is_null() {
        let cfs = storage::CanopusFs::new(ctx, c.fs);
        let now_ms = if services_has(ctx, SVC_TIME, 1) && !c.time.is_null() {
            ((*c.time).monotonic_ms)(ctx) as u64
        } else {
            0
        };
        let gen = EXPORT_GEN.load(Ordering::Acquire) as u64;
        let peer = consent::Identity {
            device: [0x44; 16],
            plugin: [0x41; 16],
            pairing_generation: gen,
        };
        let store = &mut *core::ptr::addr_of_mut!(SNAPSHOT_STORE);
        let mut backend = sender::FsBackend::new(store, &cfs, true, gen, now_ms, Some(peer), (0, 0));
        let mut transport = DeviceTransport { ctx, connect: c.connect, generation: Some(gen) };
        (*core::ptr::addr_of_mut!(ENDPOINT)).on_message(&mut backend, &mut transport, Some(gen), kind, input);
    } else {
        let mut transport = DeviceTransport { ctx, connect: c.connect, generation: None };
        (*core::ptr::addr_of_mut!(ENDPOINT)).on_message(&mut UnverifiedBackend, &mut transport, None, kind, input);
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
        || !unsafe { status_put_u32(w, 1) } // direct mic + statfs pipeline ready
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
