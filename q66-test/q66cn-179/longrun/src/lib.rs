//! Mirage Q66CN 4.100.179 16-minute screen-off long-run capture probe.
//!
//! Runs the production `MicCapture` -> `CapturePipeline` -> `CanopusFsSink` chain on the
//! simulated CODEC RX DMA for 16 minutes, polling the real firmware sleep status without
//! injecting it, and records screen on/off ticks, continuity counters and the final
//! `SegmentIndex` state into `longrun_done.bin`.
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

use capture_pipeline::{CanopusFsSink, CapturePipeline, PipelineError};
use daily_record_core::segment_index::{self, REASON_NORMAL, REASON_WRITE_ERROR};
use fs_space::{Q66cn179SpaceQuery, SpaceQuery, DEFAULT_RESERVE_BYTES};
use heap::StaticPool;
use mic::{MicCapture, Q66cn179FirmwareMic};
use sleep::{Q66cn179FirmwareSleep, SleepController, SleepTransition};
use storage::{write_atomic_replace, CanopusFs, FsIndexIo, FsOps};

#[global_allocator]
static HEAP: StaticPool = StaticPool::new();

const SESSION_ID: [u8; 16] = *b"DAILYREC-LRN-179";
const DONE_FILE: &[u8] = b"longrun_done.bin\0";
const DONE_TMP: &[u8] = b"longrun_done.tmp\0";
const PROGRESS_FILE: &[u8] = b"longrun_progress.bin\0";
const PROGRESS_TMP: &[u8] = b"longrun_progress.tmp\0";
const ERR_FILE: &[u8] = b"longrun_err.bin\0";
const ERR_TMP: &[u8] = b"longrun_err.tmp\0";
const STAGE_FILE: &[u8] = b"longrun_stage.bin\0";
const STAGE_TMP: &[u8] = b"longrun_stage.tmp\0";

const LONGRUN_MS: u32 = 16 * 60 * 1000;
/// Activation happens while the runner is still finishing the reload watchface switch;
/// wait 60s so Boot 1 shuts down before capture and Boot 2 returns to idle first.
const WARMUP_MS: u32 = 60 * 1000;
const DONE_BYTES: usize = 4 + 4 * 18;
const PROGRESS_BYTES: usize = 4 + 4 * 7;

static mut PIPELINE: CapturePipeline<
    CanopusFsSink<Q66cn179SpaceQuery>,
    Q66cn179FirmwareMic,
> = CapturePipeline::new(MicCapture::new_q66cn_179(), DEFAULT_RESERVE_BYTES);

static mut SLEEP_CTRL: SleepController<Q66cn179FirmwareSleep> =
    SleepController::new(Q66cn179FirmwareSleep::new());

static mut TIMER_ID: i32 = -1;
static mut PHASE: u32 = 0; // 1 = warmup, 2 = capturing, 3 = done
static mut TICKS: u32 = 0;
static mut START_MS: u32 = 0;
static mut WARMUP_START_MS: u32 = 0;
static mut WARMUP_TICKS: u32 = 0;
static mut ELAPSED_MS: u32 = 0;
static mut SCREEN_OFF: u32 = 0;
static mut SCREEN_ON: u32 = 0;
static mut DRAIN_ERR: u32 = 0;
static mut SLEEP_SEEN: u32 = 0;
static mut SLEEP_PROBE_ERR: u32 = 0;
static mut LAST_SLEEP_STATUS: u32 = 255;
static mut LOW_SPACE: u32 = 0;
static mut DROPPED: u32 = 0;
static mut BUFFERED_PEAK: u32 = 0;
static mut PERSISTED: u32 = 0;
static mut WRITTEN: u32 = 0;

fn put_u32(out: &mut [u8], pos: &mut usize, v: u32) {
    out[*pos..*pos + 4].copy_from_slice(&v.to_le_bytes());
    *pos += 4;
}

unsafe fn write_stage(ctx: *const ContextV1, stage: u32) {
    let c = &*ctx.cast::<CanopusContext>();
    if c.fs.is_null() {
        return;
    }
    let cfs = CanopusFs::new(ctx, c.fs);
    let _ = write_atomic_replace(&cfs, STAGE_TMP, STAGE_FILE, &stage.to_le_bytes());
}

unsafe fn write_progress(ctx: *const ContextV1) {
    let c = &*ctx.cast::<CanopusContext>();
    if c.fs.is_null() {
        return;
    }
    let cfs = CanopusFs::new(ctx, c.fs);
    let mut out = [0u8; PROGRESS_BYTES];
    out[0..4].copy_from_slice(b"LRP1");
    let mut pos = 4;
    put_u32(&mut out, &mut pos, TICKS);
    put_u32(&mut out, &mut pos, ELAPSED_MS);
    put_u32(&mut out, &mut pos, PERSISTED);
    put_u32(&mut out, &mut pos, WRITTEN);
    put_u32(&mut out, &mut pos, DROPPED);
    put_u32(&mut out, &mut pos, SCREEN_OFF);
    put_u32(&mut out, &mut pos, SCREEN_ON);
    let _ = write_atomic_replace(&cfs, PROGRESS_TMP, PROGRESS_FILE, &out);
}

unsafe fn write_done(ctx: *const ContextV1) {
    let c = &*ctx.cast::<CanopusContext>();
    if c.fs.is_null() {
        return;
    }
    let cfs = CanopusFs::new(ctx, c.fs);
    let mut idx_io = FsIndexIo::new(&cfs);
    let (idx_segs, idx_frames, end_reason) =
        match segment_index::scan(&mut idx_io, SESSION_ID, |_, _| {}) {
            Ok(cur) => (
                cur.segment_count() as u32,
                cur.audio_frames() as u32,
                cur.end_reason().unwrap_or(255) as u32,
            ),
            Err(_) => (0, 0, 254),
        };
    let avail = Q66cn179SpaceQuery::new()
        .query_data_space()
        .map(|r| r.avail_bytes as u32)
        .unwrap_or(0);

    let mut out = [0u8; DONE_BYTES];
    out[0..4].copy_from_slice(b"LRN1");
    let mut pos = 4;
    put_u32(&mut out, &mut pos, PHASE);
    put_u32(&mut out, &mut pos, ELAPSED_MS);
    put_u32(&mut out, &mut pos, TICKS);
    put_u32(&mut out, &mut pos, SCREEN_OFF);
    put_u32(&mut out, &mut pos, SCREEN_ON);
    put_u32(&mut out, &mut pos, DRAIN_ERR);
    put_u32(&mut out, &mut pos, SLEEP_SEEN);
    put_u32(&mut out, &mut pos, SLEEP_PROBE_ERR);
    put_u32(&mut out, &mut pos, LAST_SLEEP_STATUS);
    put_u32(&mut out, &mut pos, LOW_SPACE);
    put_u32(&mut out, &mut pos, DROPPED);
    put_u32(&mut out, &mut pos, BUFFERED_PEAK);
    put_u32(&mut out, &mut pos, idx_segs);
    put_u32(&mut out, &mut pos, idx_frames);
    put_u32(&mut out, &mut pos, end_reason);
    put_u32(&mut out, &mut pos, avail);
    put_u32(&mut out, &mut pos, PERSISTED);
    put_u32(&mut out, &mut pos, WRITTEN);
    let _ = write_atomic_replace(&cfs, DONE_TMP, DONE_FILE, &out);
}

fn drain_error_code(error: PipelineError) -> u32 {
    match error {
        PipelineError::OutOfSpace => 2,
        PipelineError::SpaceUnavailable => 3,
        PipelineError::Mic(_) => 4,
        PipelineError::SinkIo => 5,
        _ => 9,
    }
}

unsafe fn finish(ctx: *const ContextV1, time: &CanopusTimeObj, id: i32) {
    PHASE = 3;
    write_stage(ctx, 5);
    write_done(ctx);
    (time.timer_stop)(ctx, id);
}

unsafe extern "C" fn tick(ctx: *const ContextV1, id: i32, _: *mut c_void) {
    if TIMER_ID != id || PHASE == 0 || PHASE == 3 {
        return;
    }
    let c = &*ctx.cast::<CanopusContext>();
    let (Some(_fs), Some(time), Some(disp)) = (c.fs.as_ref(), c.time.as_ref(), c.display.as_ref()) else {
        return;
    };
    let pipe = &mut *addr_of_mut!(PIPELINE);
    let ctrl = &mut *addr_of_mut!(SLEEP_CTRL);

    if PHASE == 1 {
        if WARMUP_TICKS == 0 {
            write_stage(ctx, 2);
        }
        WARMUP_TICKS += 1;
        if (time.monotonic_ms)(ctx).wrapping_sub(WARMUP_START_MS) < WARMUP_MS {
            return;
        }
        write_stage(ctx, 3);
        match CanopusFsSink::new(ctx, c.fs, Q66cn179SpaceQuery::new(), SESSION_ID) {
            Ok(sink) => {
                if let Err(error) = pipe.start(sink) {
                    DRAIN_ERR = 100 + drain_error_code(error);
                    finish(ctx, time, id);
                    return;
                }
            }
            Err(_) => {
                DRAIN_ERR = 200;
                finish(ctx, time, id);
                return;
            }
        }
        PHASE = 2;
        START_MS = (time.monotonic_ms)(ctx);
        TICKS = 0;
        write_stage(ctx, 4);
        write_progress(ctx);
        return;
    }

    TICKS += 1;
    ELAPSED_MS = (time.monotonic_ms)(ctx).wrapping_sub(START_MS);

    match ctrl.poll() {
        Ok(SleepTransition::EnteredSleep(_)) => {
            SLEEP_SEEN = 1;
            if pipe.is_running() {
                let _ = pipe.stop_and_finalize(REASON_NORMAL);
            }
            finish(ctx, time, id);
            return;
        }
        Ok(SleepTransition::WokeUp(_)) | Ok(SleepTransition::None) => {}
        Err(_) => SLEEP_PROBE_ERR = 1,
    }
    LAST_SLEEP_STATUS = ctrl.last_status() as u32;

    if !pipe.is_running() {
        finish(ctx, time, id);
        return;
    }

    if (disp.is_screen_on)(ctx) == 0 {
        SCREEN_OFF += 1;
    } else {
        SCREEN_ON += 1;
    }

    let status = pipe.status();
    PERSISTED = status.persisted_frames as u32;
    WRITTEN = status.written_frames as u32;
    DROPPED = status.dropped_bytes;
    BUFFERED_PEAK = BUFFERED_PEAK.max(status.buffered_bytes as u32);
    LOW_SPACE = status.low_space_warning as u32;

    if let Err(error) = pipe.poll_drain_at((time.monotonic_ms)(ctx)).and_then(|_| {
        if TICKS % 10 == 0 { pipe.checkpoint_open()?; }
        Ok(())
    }) {
        DRAIN_ERR = drain_error_code(error);
        let _ = pipe.stop_and_finalize(REASON_WRITE_ERROR);
        finish(ctx, time, id);
        return;
    }

    if ELAPSED_MS >= LONGRUN_MS {
        if let Err(error) = pipe.stop_and_finalize(REASON_NORMAL) {
            DRAIN_ERR = drain_error_code(error);
        }
        DROPPED = pipe.status().dropped_bytes;
        finish(ctx, time, id);
        return;
    }
    if TICKS % 200 == 0 {
        write_progress(ctx);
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
                let _ = write_atomic_replace(&cfs, ERR_TMP, ERR_FILE, &buf);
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
        let cfs = CanopusFs::new(ctx, c.fs);
        if cfs.exists(DONE_FILE) {
            return 0;
        }
        if let Ok(fd) = cfs.open(b".init\0", FS_CREATE | FS_WRITE) {
            let _ = cfs.close(fd);
            let _ = cfs.remove(b".init\0");
        }
        if storage::recover_pending_session(&cfs).is_err() {
            write_err(-3, 0);
            return -3;
        }

        PHASE = 1;
        WARMUP_START_MS = (time.monotonic_ms)(ctx);
        let tid = (time.timer_create)(ctx, 50, 1, tick, null_mut());
        if tid < 0 {
            write_err(-7, 0);
            return -7;
        }
        if (time.timer_set_background)(ctx, tid, 1) != 0 || (time.timer_start)(ctx, tid) != 0 {
            (time.timer_destroy)(ctx, tid);
            write_err(-8, 0);
            return -8;
        }
        TIMER_ID = tid;
        write_stage(ctx, 1);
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
        if PHASE == 1 || PHASE == 2 {
            PHASE = 3;
            write_done(ctx);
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
    module_id: pack(b"longrun179"),
    module_version: pack(b"1.0.0"),
    build_id: pack(b"longrun179-1.0.0"),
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
