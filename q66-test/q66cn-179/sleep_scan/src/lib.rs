//! Mirage Q66CN 4.100.179 real `algo_sleep` observation probe (no injection).
//!
//! Polls the production `Q66cn179FirmwareSleep` reader — which verifies the firmware
//! prologues before reading `ALGO_SLEEP_STATUS_ADDR` — on a 50 ms background timer for
//! 16 minutes and records every observed status value, transition and screen state into
//! `scan.bin`. This probe never writes to the firmware sleep status address.
#![no_std]

use canopus_abi::*;
use core::ffi::c_void;
use core::ptr::{addr_of_mut, null_mut};

#[path = "../../../../daily_record/src/capture_pipeline.rs"]
mod capture_pipeline;
#[path = "../../../../daily_record/src/fs_space.rs"]
mod fs_space;
#[path = "../../../../daily_record/src/heap.rs"]
mod heap;
#[path = "../../../../daily_record/src/mic.rs"]
mod mic;
#[path = "../../../../daily_record/src/sleep.rs"]
mod sleep;
#[path = "../../../../daily_record/src/storage.rs"]
mod storage;

use heap::StaticPool;
use sleep::{Q66cn179FirmwareSleep, SleepError, SleepSource};
use storage::{write_atomic_replace, CanopusFs, FsOps};

#[global_allocator]
static HEAP: StaticPool = StaticPool::new();

const SCAN_MS: u32 = 16 * 60 * 1000;
const TRANSITION_LOG: usize = 8;
const HEADER_BYTES: usize = 4;
const SCALAR_FIELDS: usize = 15;
const REPORT_BYTES: usize = HEADER_BYTES + 4 * (SCALAR_FIELDS + TRANSITION_LOG * 3);

const REPORT_FILE: &[u8] = b"scan.bin\0";
const REPORT_TMP: &[u8] = b"scan.tmp\0";

static mut TIMER_ID: i32 = -1;
static mut TICKS: u32 = 0;
static mut START_MS: u32 = 0;
static mut ELAPSED_MS: u32 = 0;
static mut INITIAL: u32 = 255;
static mut LAST: u32 = 255;
static mut PROBE_ERR: u32 = 0;
static mut PROBE_ERRORS: u32 = 0;
static mut INVALID_LAST: u32 = 0;
static mut COUNTS: [u32; 4] = [0; 4];
static mut TRANSITIONS: u32 = 0;
static mut LOG: [(u32, u32, u32); TRANSITION_LOG] = [(0, 0, 0); TRANSITION_LOG];
static mut SCREEN_OFF: u32 = 0;
static mut SCREEN_ON: u32 = 0;
static mut FINISHED: u32 = 0;

fn put_u32(out: &mut [u8], pos: &mut usize, v: u32) {
    out[*pos..*pos + 4].copy_from_slice(&v.to_le_bytes());
    *pos += 4;
}

unsafe fn write_report(ctx: *const ContextV1) {
    let c = &*ctx.cast::<CanopusContext>();
    if c.fs.is_null() {
        return;
    }
    let cfs = CanopusFs::new(ctx, c.fs);
    let mut out = [0u8; REPORT_BYTES];
    out[0..4].copy_from_slice(b"SCN1");
    let mut pos = 4;
    put_u32(&mut out, &mut pos, TICKS);
    put_u32(&mut out, &mut pos, ELAPSED_MS);
    put_u32(&mut out, &mut pos, INITIAL);
    put_u32(&mut out, &mut pos, LAST);
    put_u32(&mut out, &mut pos, PROBE_ERR);
    put_u32(&mut out, &mut pos, PROBE_ERRORS);
    put_u32(&mut out, &mut pos, INVALID_LAST);
    for count in COUNTS {
        put_u32(&mut out, &mut pos, count);
    }
    put_u32(&mut out, &mut pos, TRANSITIONS);
    put_u32(&mut out, &mut pos, SCREEN_OFF);
    put_u32(&mut out, &mut pos, SCREEN_ON);
    put_u32(&mut out, &mut pos, FINISHED);
    for (tick, from, to) in LOG {
        put_u32(&mut out, &mut pos, tick);
        put_u32(&mut out, &mut pos, from);
        put_u32(&mut out, &mut pos, to);
    }
    let _ = write_atomic_replace(&cfs, REPORT_TMP, REPORT_FILE, &out);
}

unsafe extern "C" fn tick(ctx: *const ContextV1, id: i32, _: *mut c_void) {
    if TIMER_ID != id {
        return;
    }
    let c = &*ctx.cast::<CanopusContext>();
    let (Some(_fs), Some(time), Some(disp)) = (c.fs.as_ref(), c.time.as_ref(), c.display.as_ref()) else {
        return;
    };
    TICKS += 1;
    ELAPSED_MS = (time.monotonic_ms)(ctx).wrapping_sub(START_MS);
    if (disp.is_screen_on)(ctx) == 0 {
        SCREEN_OFF += 1;
    } else {
        SCREEN_ON += 1;
    }

    match Q66cn179FirmwareSleep::new().probe() {
        Ok(status) => {
            let raw = status as u32;
            COUNTS[raw as usize] += 1;
            if INITIAL == 255 {
                INITIAL = raw;
            }
            if LAST != 255 && LAST != raw {
                TRANSITIONS += 1;
                if (TRANSITIONS as usize) <= TRANSITION_LOG {
                    LOG[TRANSITIONS as usize - 1] = (TICKS, LAST, raw);
                }
            }
            LAST = raw;
            PROBE_ERR = 0;
        }
        Err(error) => {
            PROBE_ERRORS += 1;
            PROBE_ERR = match error {
                SleepError::UnsupportedTarget => 1,
                SleepError::FirmwareMismatch => 2,
                SleepError::InvalidState(v) => {
                    INVALID_LAST = u32::from(v);
                    3
                }
            };
        }
    }

    if FINISHED == 0 && ELAPSED_MS >= SCAN_MS {
        FINISHED = 1;
        write_report(ctx);
        (time.timer_stop)(ctx, id);
        return;
    }
    if TICKS % 200 == 0 {
        write_report(ctx);
    }
}

extern "C" fn activate(ctx: *const ContextV1) -> i32 {
    unsafe {
        let c = &*ctx.cast::<CanopusContext>();
        if !services_has(ctx, SVC_TIME, 2)
            || !services_has(ctx, SVC_FS, 1)
            || !services_has(ctx, SVC_DISPLAY, 1)
        {
            return -1;
        }
        let (Some(_fs), Some(time)) = (c.fs.as_ref(), c.time.as_ref()) else {
            return -2;
        };
        let cfs = CanopusFs::new(ctx, c.fs);
        if let Ok(fd) = cfs.open(b".init\0", FS_CREATE | FS_WRITE) {
            let _ = cfs.close(fd);
            let _ = cfs.remove(b".init\0");
        }
        START_MS = (time.monotonic_ms)(ctx);
        write_report(ctx);
        let tid = (time.timer_create)(ctx, 50, 1, tick, null_mut());
        if tid < 0 {
            return -3;
        }
        if (time.timer_set_background)(ctx, tid, 1) != 0 || (time.timer_start)(ctx, tid) != 0 {
            (time.timer_destroy)(ctx, tid);
            return -4;
        }
        TIMER_ID = tid;
        0
    }
}

#[no_mangle]
pub extern "C" fn canopus_mod_prepare(_: *const ContextV1) -> i32 { 0 }

extern "C" fn query(_: *mut StatusWriterV1) -> i32 { 0 }

const fn pack<const N: usize>(s: &[u8]) -> [u8; N] {
    let mut buf = [0; N];
    let mut i = 0;
    while i < s.len() {
        buf[i] = s[i];
        i += 1;
    }
    buf
}

#[no_mangle]
pub extern "C" fn canopus_mod_stop(ctx: *const ContextV1) -> i32 {
    unsafe {
        if TIMER_ID >= 0 && !ctx.is_null() {
            let c = &*ctx.cast::<CanopusContext>();
            if services_has(ctx, SVC_TIME, 2) && !c.time.is_null() {
                ((*c.time).timer_stop)(ctx, TIMER_ID);
                ((*c.time).timer_destroy)(ctx, TIMER_ID);
            }
            TIMER_ID = -1;
        }
        write_report(ctx);
    }
    0
}

#[no_mangle]
pub static canopus_module_descriptor: ModuleDescriptorV1 = ModuleDescriptorV1 {
    struct_size: core::mem::size_of::<ModuleDescriptorV1>() as u32,
    abi_major: ABI_MAJOR,
    abi_minor: ABI_MINOR,
    flags: 0,
    module_id: pack(b"sleepscan179"),
    module_version: pack(b"1.0.0"),
    build_id: pack(b"sleepscan179-1.0.0"),
    target_id: pack(env!("CANOPUS_TARGET_ID").as_bytes()),
    prepare: Some(canopus_mod_prepare),
    activate: Some(activate),
    deactivate: Some(canopus_mod_stop),
    stop: Some(canopus_mod_stop),
    query: Some(query),
    publish_native_app: None,
    publish_native_app_stage: None,
};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
