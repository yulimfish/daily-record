//! daily_record - Canopus no_std Rust module. The C shim `canopus build` links in
//! registers `canopus_module_descriptor` with the Supervisor
//! (sdk/c/canopus_module_entry.h) and calls `canopus_mod_stop` on unload.
#![no_std]
#[cfg(test)] extern crate std;

use canopus_abi::*;
use canopus_runtime::*;
use core::ffi::c_char;
use core::ffi::c_void;
use core::sync::atomic::{AtomicBool, AtomicI32, Ordering};

pub mod capture_pipeline;
pub mod consent;
pub mod fs_space;
pub mod mic;
mod protocol;
mod endpoint;
pub mod sender;
#[cfg(test)] mod sender_tests;
#[cfg(test)] mod protocol_tests;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static RESIDENT: AtomicBool = AtomicBool::new(false);
// 0 available, -38 unavailable; failures from listen are retained verbatim.
static CONNECT_STATUS: AtomicI32 = AtomicI32::new(-38);
static CALLBACK_BUSY: AtomicBool = AtomicBool::new(false);
// Canopus delivers Connect callbacks on the serialized module/UI owner.
static mut ENDPOINT: endpoint::Endpoint = endpoint::Endpoint::new();
static mut MIC: mic::MicCapture = mic::MicCapture::new_q66cn_179();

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

struct DeviceTransport { ctx: *const ContextV1, connect: *const CanopusConnectObj }
impl endpoint::Transport for DeviceTransport {
    fn listening(&mut self) -> bool { unsafe { ((*self.connect).remote_listening)(self.ctx) == 1 } }
    // The current API does not attest an identity or connection generation.
    fn generation(&self) -> Option<u64> { None }
    fn send(&mut self, frame: &[u8]) -> i32 { unsafe { ((*self.connect).send)(self.ctx, 2, frame.as_ptr().cast(), frame.len() as u32) } }
}

const MAGIC: u32 = 0x4D4F4455; // "MODU"

/// The context with its service objects (`struct canopus_context_v1`).
fn context<'a>(ctx: *const ContextV1) -> Option<&'a CanopusContext> {
    unsafe { (ctx as *const CanopusContext).as_ref() }
}

#[no_mangle]
pub extern "C" fn canopus_mod_prepare(_ctx: *const ContextV1) -> i32 {
    ACTIVE.store(false, Ordering::Release);
    RESIDENT.store(false, Ordering::Release);
    CONNECT_STATUS.store(-38, Ordering::Release);
    if CALLBACK_BUSY.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok() {
        unsafe {
            let endpoint = &mut *core::ptr::addr_of_mut!(ENDPOINT);
            endpoint.disconnected(&mut UnverifiedBackend);
            endpoint.revoke_consent(&mut UnverifiedBackend);
        }
        CALLBACK_BUSY.store(false, Ordering::Release);
    }
    0
}

#[no_mangle]
pub extern "C" fn canopus_mod_stop(ctx: *const ContextV1) -> i32 {
    ACTIVE.store(false, Ordering::Release);
    unsafe {
        let mic_ctl = &mut *core::ptr::addr_of_mut!(MIC);
        if mic_ctl.is_running() {
            let _ = mic_ctl.stop();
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
        }
        CALLBACK_BUSY.store(false, Ordering::Release);
    }
    deactivate(ctx)
}

extern "C" fn activate(ctx: *const ContextV1) -> i32 {
    if ctx.is_null() { return -22; }
    if ACTIVE.swap(true, Ordering::AcqRel) { return 0; }
    if let Some(c) = context(ctx) {
        if unsafe { services_has(ctx, SVC_LOG, 1) } && !c.log.is_null() {
            unsafe { ((*c.log).info)(ctx, b"E_CAPTURE_UNAVAILABLE: capture interface unavailable\0".as_ptr() as *const c_char) };
            unsafe { ((*c.log).info)(ctx, b"E_BACKGROUND_UNAVAILABLE: background capture unverified\0".as_ptr() as *const c_char) };
        }
        let status = if unsafe { services_has(ctx, SVC_CONNECT, 1) } && !c.connect.is_null() {
            unsafe { ((*c.connect).listen)(ctx, Some(on_message), core::ptr::null_mut()) }
        } else { -38 };
        CONNECT_STATUS.store(status, Ordering::Release);
        if unsafe { services_has(ctx, SVC_LOG, 1) } && !c.log.is_null() {
            let message: &[u8] = if status == 0 { b"E_PEER_UNVERIFIED: sensitive transfer disabled\0" } else { b"E_CONNECT_UNAVAILABLE: plugin transfer unavailable\0" };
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
    let mut transport = DeviceTransport { ctx, connect: c.connect };
    // SAFETY: Canopus serializes module callbacks on its owner task; this is
    // the only access to ENDPOINT after activation.
    (*core::ptr::addr_of_mut!(ENDPOINT)).on_message(&mut UnverifiedBackend, &mut transport, None, kind, input);
}

extern "C" fn query(w: *mut StatusWriterV1) -> i32 {
    let Some(w) = (unsafe { w.as_mut() }) else {
        return -1;
    };
    if !unsafe { status_put_u32(w, MAGIC) }
        || !unsafe { status_put_u32(w, ACTIVE.load(Ordering::Acquire) as u32) }
        || !unsafe { status_put_u32(w, RESIDENT.load(Ordering::Acquire) as u32) }
        || !unsafe { status_put_u32(w, CONNECT_STATUS.load(Ordering::Acquire) as u32) }
        || !unsafe { status_put_u32(w, 0) } { // capture and background unsupported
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

#[no_mangle]
pub static canopus_module_descriptor: ModuleDescriptorV1 = ModuleDescriptorV1 {
    struct_size: core::mem::size_of::<ModuleDescriptorV1>() as u32,
    abi_major: ABI_MAJOR,
    abi_minor: ABI_MINOR,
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
    publish_native_app_stage: None,
};

#[cfg(not(test))]
struct NoHeap;
#[cfg(not(test))]
unsafe impl core::alloc::GlobalAlloc for NoHeap {
    unsafe fn alloc(&self, _: core::alloc::Layout) -> *mut u8 { core::ptr::null_mut() }
    unsafe fn dealloc(&self, _: *mut u8, _: core::alloc::Layout) {}
}
#[cfg(not(test))]
#[global_allocator]
static HEAP: NoHeap = NoHeap;

#[cfg(not(test))]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {}
}
