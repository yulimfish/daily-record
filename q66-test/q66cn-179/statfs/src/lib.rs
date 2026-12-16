//! Isolated Mirage Q66CN 4.100.179 probe for direct NuttX statfs("/data") free-space query.
#![no_std]

use canopus_abi::*;
use core::ffi::{c_char, c_void};
use core::ptr::{addr_of_mut, null_mut};

const STATFS_ENTRY: usize = 0x0C33_DB00;
const FLASH_DATA_DELTA: usize = 0x2000_0000;
const STATFS_PROLOGUE: u32 = 0x41F0_E92D;

#[repr(C, align(8))]
struct StatBuffer([u8; 64]);
type StatfsFn = unsafe extern "C" fn(path: *const c_char, buf: *mut StatBuffer) -> i32;

const DATA_PATH: &[u8] = b"/data\0";
const FILL_FILE: &[u8] = b"fill.bin\0";
const RESULT_FILE: &[u8] = b"statfs_result.bin\0";

struct Probe {
    timer: i32,
    done: bool,
}

static mut PROBE: Option<Probe> = None;

unsafe extern "C" fn tick(ctx: *const ContextV1, id: i32, _: *mut c_void) {
    let slot = &mut *addr_of_mut!(PROBE);
    let Some(st) = slot.as_mut() else { return };
    if st.timer != id || st.done { return; }
    st.done = true;

    let c = &*ctx.cast::<CanopusContext>();
    let (Some(fs), Some(time)) = (c.fs.as_ref(), c.time.as_ref()) else { return };

    let prologue = core::ptr::read_volatile((STATFS_ENTRY + FLASH_DATA_DELTA) as *const u32);
    let mut before = StatBuffer([0; 64]);
    let mut after = StatBuffer([0; 64]);
    let mut ret_before: i32 = -999;
    let mut ret_after: i32 = -999;

    if prologue == STATFS_PROLOGUE {
        let statfs_fn: StatfsFn = core::mem::transmute(STATFS_ENTRY | 1);
        ret_before = statfs_fn(DATA_PATH.as_ptr().cast(), &mut before);

        // Write 64 KiB to private dir and sync to observe free-block change.
        let fd = (fs.open)(ctx, FILL_FILE.as_ptr().cast(), FS_CREATE | FS_WRITE | FS_TRUNC);
        if fd >= 0 {
            let chunk = [0x5Au8; 1024];
            for _ in 0..64 {
                let _ = (fs.write)(ctx, fd, chunk.as_ptr().cast(), chunk.len() as u32);
            }
            let _ = (fs.sync)(ctx, fd);
            let _ = (fs.close)(ctx, fd);
        }
        ret_after = statfs_fn(DATA_PATH.as_ptr().cast(), &mut after);
    }

    // Output: 4B magic + 4B prologue + 4B ret_before + 4B ret_after + 64B before + 64B after = 144B
    let mut out = [0u8; 144];
    out[0..4].copy_from_slice(b"SFS1");
    out[4..8].copy_from_slice(&prologue.to_le_bytes());
    out[8..12].copy_from_slice(&ret_before.to_le_bytes());
    out[12..16].copy_from_slice(&ret_after.to_le_bytes());
    out[16..80].copy_from_slice(&before.0);
    out[80..144].copy_from_slice(&after.0);

    let fd = (fs.open)(ctx, RESULT_FILE.as_ptr().cast(), FS_CREATE | FS_WRITE | FS_TRUNC);
    if fd >= 0 {
        let _ = (fs.write)(ctx, fd, out.as_ptr().cast(), out.len() as u32);
        let _ = (fs.sync)(ctx, fd);
        let _ = (fs.close)(ctx, fd);
    }
    (time.timer_stop)(ctx, id);
}

extern "C" fn activate(ctx: *const ContextV1) -> i32 {
    if ctx.is_null() || option_env!("DAILY_RECORD_MIRAGE_FIXTURE") != Some("1") { return -1; }
    unsafe {
        let slot = &mut *addr_of_mut!(PROBE);
        if slot.is_some() || !services_has(ctx, SVC_TIME, 2) || !services_has(ctx, SVC_FS, 1) { return -1; }
        let c = &*ctx.cast::<CanopusContext>();
        let Some(time) = c.time.as_ref() else { return -2 };
        let timer = (time.timer_create)(ctx, 100, 1, tick, null_mut());
        if timer < 0 { return -3; }
        *slot = Some(Probe { timer, done: false });
        if (time.timer_set_background)(ctx, timer, 1) != 0 || (time.timer_start)(ctx, timer) != 0 {
            (time.timer_destroy)(ctx, timer);
            *slot = None;
            return -4;
        }
    }
    0
}

#[no_mangle]
pub extern "C" fn canopus_mod_stop(ctx: *const ContextV1) -> i32 {
    unsafe {
        if let Some(st) = (*addr_of_mut!(PROBE)).take() {
            let time = &*(*ctx.cast::<CanopusContext>()).time;
            (time.timer_stop)(ctx, st.timer);
            (time.timer_destroy)(ctx, st.timer);
        }
    }
    0
}

#[no_mangle]
pub extern "C" fn canopus_mod_prepare(_: *const ContextV1) -> i32 { 0 }
extern "C" fn query(_: *mut StatusWriterV1) -> i32 { 0 }
const fn pack<const N: usize>(s: &[u8]) -> [u8; N] {
    let mut buf = [0; N];
    let mut i = 0;
    while i < s.len() { buf[i] = s[i]; i += 1; }
    buf
}
#[no_mangle]
pub static canopus_module_descriptor: ModuleDescriptorV1 = ModuleDescriptorV1 {
    struct_size: core::mem::size_of::<ModuleDescriptorV1>() as u32,
    abi_major: ABI_MAJOR, abi_minor: ABI_MINOR, flags: 0,
    module_id: pack(b"statfs179"), module_version: pack(b"1.0.0"),
    build_id: pack(b"statfs179-1.0.0"), target_id: pack(env!("CANOPUS_TARGET_ID").as_bytes()),
    prepare: Some(canopus_mod_prepare), activate: Some(activate),
    deactivate: Some(canopus_mod_stop), stop: Some(canopus_mod_stop), query: Some(query),
    publish_native_app: None, publish_native_app_stage: None,
};
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! { loop {} }
