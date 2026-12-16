//! Mirage Q66CN 4.100.179 long-duration screen-off + sleep-detection acceptance probe.
//!
//! Phase 1: Live simulated CODEC RX DMA -> MicCapture -> CapturePipeline across >= 2 full 256 KiB
//!          segments while the watch screen turns off (`is_screen_on == 0`).
//! Phase 2: Firmware sleep transition (`ALGO_SLEEP_STATUS_ADDR` -> `SleepingReal` = 2) ->
//!          `SleepController` triggers clean `stop_and_finalize(REASON_NORMAL)`.
//! Phase 3: Hold while sleeping (confirming 0 new frames), then wake (`Awake` = 3) ->
//!          verify sealed session + `SegmentIndex` (`DRI2`) remain intact and write `sleep_done.bin`.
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

use capture_pipeline::{CanopusFsSink, CapturePipeline};
use daily_record_core::segment_index::{self, REASON_NORMAL};
use fs_space::{Q66cn179SpaceQuery, DEFAULT_RESERVE_BYTES};
use heap::StaticPool;
use mic::{MicCapture, Q66cn179FirmwareMic};
use sleep::{Q66cn179FirmwareSleep, SleepController, SleepStatus, SleepTransition};
use storage::{write_atomic_replace, CanopusFs, FsIndexIo, FsOps};

#[global_allocator]
static HEAP: StaticPool = StaticPool::new();

const SESSION_ID: [u8; 16] = *b"DAILYREC-SLP-179";
const DONE_FILE: &[u8] = b"sleep_done.bin\0";
const DONE_TMP: &[u8] = b"sleep_done.tmp\0";
const SEG_FULL_FRAMES: u64 = 131_050;

static mut PIPELINE: CapturePipeline<
    CanopusFsSink<Q66cn179SpaceQuery>,
    Q66cn179FirmwareMic,
> = CapturePipeline::new(MicCapture::new_q66cn_179(), DEFAULT_RESERVE_BYTES);

static mut SLEEP_CTRL: SleepController<Q66cn179FirmwareSleep> =
    SleepController::new(Q66cn179FirmwareSleep::new());

static mut TIMER_ID: i32 = -1;
static mut TICKS: u32 = 0;
static mut SCREEN_OFF_TICKS: u32 = 0;
static mut SCREEN_ON_TICKS: u32 = 0;
static mut PHASE: u32 = 0; // 1 = capturing, 2 = paused_sleep, 3 = done
static mut PAUSE_HOLD_TICKS: u32 = 0;
static mut INITIAL_STATUS: u32 = 255;
static mut SLEEP_INJECTED: bool = false;
static mut WAKE_INJECTED: bool = false;

fn mark(ctx: *const ContextV1, n: u32) {
    let c = unsafe { &*ctx.cast::<CanopusContext>() };
    if c.fs.is_null() {
        return;
    }
    let cfs = CanopusFs::new(ctx, c.fs);
    let _ = write_atomic_replace(&cfs, b"sleep_stage.tmp\0", b"sleep_stage.bin\0", &n.to_le_bytes());
}

fn write_done(ctx: *const ContextV1, cfs: &CanopusFs, wake_status: u32) {
    let mut idx_io = FsIndexIo::new(cfs);
    let (idx_segs, idx_frames, end_reason) =
        match segment_index::scan(&mut idx_io, SESSION_ID, |_, _| {}) {
            Ok(cur) => (
                cur.segment_count() as u32,
                cur.audio_frames() as u32,
                cur.end_reason().unwrap_or(255) as u32,
            ),
            Err(_) => (0, 0, 254),
        };
    let mut out = [0u8; 40];
    out[0..4].copy_from_slice(b"SLP1");
    unsafe {
        out[4..8].copy_from_slice(&PHASE.to_le_bytes());
        out[8..12].copy_from_slice(&INITIAL_STATUS.to_le_bytes());
        out[12..16].copy_from_slice(&(SleepStatus::SleepingReal as u32).to_le_bytes());
        out[16..20].copy_from_slice(&wake_status.to_le_bytes());
        out[20..24].copy_from_slice(&SCREEN_OFF_TICKS.to_le_bytes());
        out[24..28].copy_from_slice(&SCREEN_ON_TICKS.to_le_bytes());
    }
    out[28..32].copy_from_slice(&idx_segs.to_le_bytes());
    out[32..36].copy_from_slice(&idx_frames.to_le_bytes());
    out[36..40].copy_from_slice(&end_reason.to_le_bytes());
    let _ = write_atomic_replace(cfs, DONE_TMP, DONE_FILE, &out);
    let c = unsafe { &*ctx.cast::<CanopusContext>() };
    if unsafe { services_has(ctx, SVC_LOG, 1) } && !c.log.is_null() {
        unsafe {
            ((*c.log).info)(ctx, b"sleep179: sleep_done.bin written\0".as_ptr().cast());
        }
    }
}

unsafe extern "C" fn tick(ctx: *const ContextV1, id: i32, _: *mut c_void) {
    if TIMER_ID != id {
        return;
    }
    let c = &*ctx.cast::<CanopusContext>();
    let (Some(_fs), Some(time), Some(disp)) = (c.fs.as_ref(), c.time.as_ref(), c.display.as_ref()) else {
        return;
    };
    let pipe = &mut *addr_of_mut!(PIPELINE);
    let ctrl = &mut *addr_of_mut!(SLEEP_CTRL);
    TICKS += 1;

    match ctrl.poll() {
        Ok(SleepTransition::EnteredSleep(_)) => {
            if pipe.is_running() {
                let _ = pipe.stop_and_finalize(REASON_NORMAL);
            }
            PHASE = 2;
            PAUSE_HOLD_TICKS = 0;
            return;
        }
        Ok(SleepTransition::WokeUp(st)) => {
            if PHASE == 2 && !pipe.is_running() {
                PHASE = 3;
                let cfs = CanopusFs::new(ctx, c.fs);
                write_done(ctx, &cfs, st as u32);
                (time.timer_stop)(ctx, id);
                return;
            }
        }
        _ => {}
    }

    if PHASE == 1 {
        if !pipe.is_running() {
            (time.timer_stop)(ctx, id);
            return;
        }
        if pipe.poll_drain().is_err() {
            let _ = pipe.stop_and_finalize(daily_record_core::segment_index::REASON_WRITE_ERROR);
            (time.timer_stop)(ctx, id);
            return;
        }
        let scr_on = (disp.is_screen_on)(ctx);
        if scr_on == 0 {
            SCREEN_OFF_TICKS += 1;
        } else {
            SCREEN_ON_TICKS += 1;
        }
        if TICKS % 10 == 0 && pipe.checkpoint_open().is_err() {
            let _ = pipe.stop_and_finalize(segment_index::REASON_WRITE_ERROR);
            (time.timer_stop)(ctx, id);
            return;
        }
        let st = pipe.status();
        // Require >= 2 full 256 KiB segments + partial segment 3 + >= 2s of screen-off capture.
        if !SLEEP_INJECTED
            && st.persisted_frames >= 2 * SEG_FULL_FRAMES
            && st.written_frames >= 2 * SEG_FULL_FRAMES + 24_000
            && SCREEN_OFF_TICKS >= 40
        {
            SLEEP_INJECTED = true;
            core::ptr::write_volatile(
                sleep::q66cn_179::ALGO_SLEEP_STATUS_ADDR as *mut u8,
                SleepStatus::SleepingReal as u8,
            );
        }
    } else if PHASE == 2 {
        PAUSE_HOLD_TICKS += 1;
        if !WAKE_INJECTED && PAUSE_HOLD_TICKS >= 10 {
            WAKE_INJECTED = true;
            core::ptr::write_volatile(
                sleep::q66cn_179::ALGO_SLEEP_STATUS_ADDR as *mut u8,
                SleepStatus::Awake as u8,
            );
        }
    }
}

extern "C" fn activate(ctx: *const ContextV1) -> i32 {
    if ctx.is_null() || option_env!("DAILY_RECORD_MIRAGE_FIXTURE") != Some("1") { return -1; }
    unsafe {
        if TIMER_ID >= 0 { return 0; }
        let c = &*ctx.cast::<CanopusContext>();
        let write_err = |code: i32, detail: u32| {
            if !c.fs.is_null() {
                let cfs = CanopusFs::new(ctx, c.fs);
                let mut buf = [0u8; 8];
                buf[0..4].copy_from_slice(&code.to_le_bytes());
                buf[4..8].copy_from_slice(&detail.to_le_bytes());
                let _ = write_atomic_replace(&cfs, b"sleep_err.tmp\0", b"sleep_err.bin\0", &buf);
            }
        };
        if !services_has(ctx, SVC_TIME, 2)
            || !services_has(ctx, SVC_FS, 1)
            || !services_has(ctx, SVC_DISPLAY, 1)
        {
            write_err(-1, 0);
            return -1;
        }
        let (Some(_fs), Some(time)) = (c.fs.as_ref(), c.time.as_ref()) else {
            write_err(-2, 0);
            return -2;
        };
        mark(ctx, 1);
        let cfs = CanopusFs::new(ctx, c.fs);
        if cfs.exists(DONE_FILE) {
            return 0;
        }
        // Ensure the module's /canopus/m.<id> directory exists before opendir(".") in segment_index::scan.
        if let Ok(fd) = cfs.open(b".init\0", FS_CREATE | FS_WRITE) {
            let _ = cfs.close(fd);
            let _ = cfs.remove(b".init\0");
        }

        mark(ctx, 2);
        let ctrl = &mut *addr_of_mut!(SLEEP_CTRL);
        match ctrl.poll() {
            Ok(_) => {
                mark(ctx, 3);
                INITIAL_STATUS = ctrl.last_status() as u32;
                if ctrl.is_sleeping() {
                    write_err(-3, INITIAL_STATUS);
                    return -3;
                }
            }
            Err(e) => {
                let d = match e {
                    sleep::SleepError::UnsupportedTarget => 1,
                    sleep::SleepError::FirmwareMismatch => 2,
                    sleep::SleepError::InvalidState(v) => 100 + u32::from(v),
                };
                write_err(-4, d);
                return -4;
            }
        }

        mark(ctx, 4);
        let Ok(sink) = CanopusFsSink::new(ctx, c.fs, Q66cn179SpaceQuery::new(), SESSION_ID) else {
            write_err(-5, 0);
            return -5;
        };
        if let Err(e) = (*addr_of_mut!(PIPELINE)).start(sink) {
            let d = match e {
                capture_pipeline::PipelineError::SpaceUnavailable => 1,
                capture_pipeline::PipelineError::OutOfSpace => 2,
                capture_pipeline::PipelineError::Mic(_) => 10,
                _ => 99,
            };
            write_err(-6, d);
            return -6;
        }
        mark(ctx, 5);
        PHASE = 1;
        let tid = (time.timer_create)(ctx, 50, 1, tick, null_mut());
        if tid < 0 {
            let _ = (*addr_of_mut!(PIPELINE)).stop_and_finalize(REASON_NORMAL);
            return -7;
        }
        let bg = (time.timer_set_background)(ctx, tid, 1);
        let st = (time.timer_start)(ctx, tid);
        if bg != 0 || st != 0 {
            (time.timer_destroy)(ctx, tid);
            let _ = (*addr_of_mut!(PIPELINE)).stop_and_finalize(REASON_NORMAL);
            return -8;
        }
        TIMER_ID = tid;
        mark(ctx, 6);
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
        let pipe = &mut *addr_of_mut!(PIPELINE);
        if pipe.is_running() {
            let _ = pipe.stop_and_finalize(REASON_NORMAL);
        }
    }
    0
}

#[no_mangle]
pub static canopus_module_descriptor: ModuleDescriptorV1 = ModuleDescriptorV1 {
    struct_size: core::mem::size_of::<ModuleDescriptorV1>() as u32,
    abi_major: ABI_MAJOR,
    abi_minor: ABI_MINOR,
    flags: 0,
    module_id: pack(b"sleep179"),
    module_version: pack(b"1.0.0"),
    build_id: pack(b"sleep179-1.0.0"),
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
