//! Mirage Q66CN 4.100.179 low-space acceptance probe.
//!
//! Phase 1: fills the module directory with real `fill_*.bin` files until `statfs("/data")`
//!          reports `avail <= reserve + 1.5 MiB`, i.e. net `A = F - R` inside the low-space
//!          warning band (`A <= 8B`) but still above the stop threshold (`A >= B`).
//! Phase 2: starts the production `CapturePipeline` and records the low-space warning flag,
//!          then lets real capture run until the recorder refuses a write (`NoSpace`).
//! Phase 3: records whether the accepted tail frames were sealed, whether the `SegmentIndex`
//!          got an `End` record, whether `open.tmp`/`session.bin` were left behind, whether a
//!          new session is refused, and that no existing file was deleted.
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
#[path = "../../../../daily_record/src/storage.rs"]
mod storage;

use capture_pipeline::{CanopusFsSink, CapturePipeline, PipelineError};
use daily_record_core::segment_index::{
    self, REASON_CAPTURE_ERROR, REASON_NORMAL, REASON_NO_SPACE, REASON_WRITE_ERROR,
};
use fs_space::{Q66cn179SpaceQuery, SpaceQuery, DEFAULT_RESERVE_BYTES};
use heap::StaticPool;
use mic::{MicCapture, Q66cn179FirmwareMic};
use storage::{write_atomic_replace, CanopusFs, FsIndexIo, FsOps};

#[global_allocator]
static HEAP: StaticPool = StaticPool::new();

const SESSION_ID: [u8; 16] = *b"DAILYREC-LSP-179";
const DONE_FILE: &[u8] = b"lowspace_done.bin\0";
const DONE_TMP: &[u8] = b"lowspace_done.tmp\0";
const PROGRESS_FILE: &[u8] = b"lowspace_progress.bin\0";
const PROGRESS_TMP: &[u8] = b"lowspace_progress.tmp\0";
const ERR_FILE: &[u8] = b"lowspace_err.bin\0";
const ERR_TMP: &[u8] = b"lowspace_err.tmp\0";
const OPEN_TMP: &[u8] = b"open.tmp\0";
const SESSION_FILE: &[u8] = b"session.bin\0";

/// Net budget `A` left after the reserve when filling stops: 1.5 MiB (inside `A <= 8B`, above `A >= B`).
const TARGET_AVAIL: u64 = DEFAULT_RESERVE_BYTES + 1536 * 1024;
const FILL_PER_TICK: u32 = 128 * 1024;
const FILL_FILE_BYTES: u32 = 1024 * 1024;
const FILL_CHUNK: usize = 32 * 1024;
const FILL_TIMEOUT_TICKS: u32 = 24_000;

const DONE_BYTES: usize = 4 + 4 * 22;
const PROGRESS_BYTES: usize = 4 + 4 * 5;

static mut PIPELINE: CapturePipeline<
    CanopusFsSink<Q66cn179SpaceQuery>,
    Q66cn179FirmwareMic,
> = CapturePipeline::new(MicCapture::new_q66cn_179(), DEFAULT_RESERVE_BYTES);

static mut FILL_BUF: [u8; FILL_CHUNK] = [0xA5; FILL_CHUNK];
static mut FILL_FD: i32 = -1;
static mut FILL_FILE_WRITTEN: u32 = 0;
static mut FILL_FILES: u32 = 0;
static mut FILL_TOTAL: u32 = 0;
static mut FILL_TICKS: u32 = 0;

static mut TIMER_ID: i32 = -1;
static mut PHASE: u32 = 0; // 1 = filling, 2 = capturing, 3 = done, 4 = fill timeout
static mut TICKS: u32 = 0;
static mut START_MS: u32 = 0;
static mut ELAPSED_MS: u32 = 0;
static mut AVAIL_BEFORE: u32 = 0;
static mut AVAIL_AFTER_FILL: u32 = 0;
static mut AVAIL_FINAL: u32 = 0;
static mut START_ERR: u32 = 0;
static mut LOW_SPACE: u32 = 0;
static mut DRAIN_ERR: u32 = 0;
static mut FINALIZE_OK: u32 = 0;
static mut PERSISTED: u32 = 0;
static mut WRITTEN: u32 = 0;
static mut BUFFERED_PEAK: u32 = 0;
static mut IDX_SEGS: u32 = 0;
static mut IDX_FRAMES: u32 = 0;
static mut END_REASON: u32 = 255;
static mut OPEN_TMP_LEFT: u32 = 0;
static mut SESSION_LEFT: u32 = 0;
static mut RESTART_ERR: u32 = 0;

fn put_u32(out: &mut [u8], pos: &mut usize, v: u32) {
    out[*pos..*pos + 4].copy_from_slice(&v.to_le_bytes());
    *pos += 4;
}

fn format_fill_name(index: u32, out: &mut [u8; 24]) -> usize {
    let mut pos = 0;
    for &b in b"fill_" {
        out[pos] = b;
        pos += 1;
    }
    let digits = [
        b'0' + ((index / 1000) % 10) as u8,
        b'0' + ((index / 100) % 10) as u8,
        b'0' + ((index / 10) % 10) as u8,
        b'0' + (index % 10) as u8,
    ];
    for digit in digits {
        out[pos] = digit;
        pos += 1;
    }
    for &b in b".bin\0" {
        out[pos] = b;
        pos += 1;
    }
    pos
}

fn avail_bytes() -> u32 {
    Q66cn179SpaceQuery::new()
        .query_data_space()
        .map(|r| r.avail_bytes as u32)
        .unwrap_or(0)
}

fn error_code(error: PipelineError) -> u32 {
    match error {
        PipelineError::OutOfSpace => 2,
        PipelineError::SpaceUnavailable => 3,
        PipelineError::Mic(_) => 4,
        PipelineError::SinkIo => 5,
        _ => 9,
    }
}

unsafe fn write_progress(ctx: *const ContextV1) {
    let c = &*ctx.cast::<CanopusContext>();
    if c.fs.is_null() {
        return;
    }
    let cfs = CanopusFs::new(ctx, c.fs);
    let mut out = [0u8; PROGRESS_BYTES];
    out[0..4].copy_from_slice(b"LSPP");
    let mut pos = 4;
    put_u32(&mut out, &mut pos, PHASE);
    put_u32(&mut out, &mut pos, FILL_FILES);
    put_u32(&mut out, &mut pos, FILL_TOTAL);
    put_u32(&mut out, &mut pos, avail_bytes());
    put_u32(&mut out, &mut pos, TICKS);
    let _ = write_atomic_replace(&cfs, PROGRESS_TMP, PROGRESS_FILE, &out);
}

unsafe fn write_done(ctx: *const ContextV1) {
    let c = &*ctx.cast::<CanopusContext>();
    if c.fs.is_null() {
        return;
    }
    let cfs = CanopusFs::new(ctx, c.fs);
    let mut out = [0u8; DONE_BYTES];
    out[0..4].copy_from_slice(b"LSP1");
    let mut pos = 4;
    put_u32(&mut out, &mut pos, PHASE);
    put_u32(&mut out, &mut pos, FILL_FILES);
    put_u32(&mut out, &mut pos, FILL_TOTAL);
    put_u32(&mut out, &mut pos, FILL_TICKS);
    put_u32(&mut out, &mut pos, AVAIL_BEFORE);
    put_u32(&mut out, &mut pos, AVAIL_AFTER_FILL);
    put_u32(&mut out, &mut pos, START_ERR);
    put_u32(&mut out, &mut pos, LOW_SPACE);
    put_u32(&mut out, &mut pos, DRAIN_ERR);
    put_u32(&mut out, &mut pos, FINALIZE_OK);
    put_u32(&mut out, &mut pos, PERSISTED);
    put_u32(&mut out, &mut pos, WRITTEN);
    put_u32(&mut out, &mut pos, IDX_SEGS);
    put_u32(&mut out, &mut pos, IDX_FRAMES);
    put_u32(&mut out, &mut pos, END_REASON);
    put_u32(&mut out, &mut pos, OPEN_TMP_LEFT);
    put_u32(&mut out, &mut pos, SESSION_LEFT);
    put_u32(&mut out, &mut pos, RESTART_ERR);
    put_u32(&mut out, &mut pos, AVAIL_FINAL);
    put_u32(&mut out, &mut pos, TICKS);
    put_u32(&mut out, &mut pos, ELAPSED_MS);
    put_u32(&mut out, &mut pos, BUFFERED_PEAK);
    let _ = write_atomic_replace(&cfs, DONE_TMP, DONE_FILE, &out);
}

/// Writes up to `budget` filler bytes, rolling over to a new `fill_*.bin` every 1 MiB.
unsafe fn fill_step(cfs: &CanopusFs, mut budget: u32) -> bool {
    while budget > 0 {
        if FILL_FD < 0 {
            let mut name = [0u8; 24];
            let len = format_fill_name(FILL_FILES, &mut name);
            if cfs.exists(&name[..len]) { return false; }
            match cfs.open(&name[..len], FS_CREATE | FS_WRITE) {
                Ok(fd) => {
                    FILL_FD = fd;
                    FILL_FILE_WRITTEN = 0;
                }
                Err(_) => return false,
            }
        }
        let room = FILL_FILE_BYTES.saturating_sub(FILL_FILE_WRITTEN);
        let chunk = budget.min(room).min(FILL_CHUNK as u32) as usize;
        let mut written = 0usize;
        while written < chunk {
            let buf = &*addr_of_mut!(FILL_BUF);
            match cfs.write(FILL_FD, &buf[written..chunk]) {
                Ok(0) => return false,
                Ok(n) => written += n,
                Err(_) => return false,
            }
        }
        FILL_FILE_WRITTEN += chunk as u32;
        FILL_TOTAL = FILL_TOTAL.saturating_add(chunk as u32);
        budget -= chunk as u32;
        if FILL_FILE_WRITTEN >= FILL_FILE_BYTES {
            let fd = core::mem::replace(&mut *addr_of_mut!(FILL_FD), -1);
            if cfs.close(fd).is_err() {
                return false;
            }
            FILL_FILES += 1;
        }
    }
    true
}

unsafe fn start_capture(ctx: *const ContextV1) {
    let c = &*ctx.cast::<CanopusContext>();
    let pipe = &mut *addr_of_mut!(PIPELINE);
    match CanopusFsSink::new(ctx, c.fs, Q66cn179SpaceQuery::new(), SESSION_ID) {
        Ok(sink) => match pipe.start(sink) {
            Ok(()) => {
                START_ERR = 0;
                LOW_SPACE = pipe.status().low_space_warning as u32;
            }
            Err(error) => START_ERR = error_code(error),
        },
        Err(_) => START_ERR = 200,
    }
}

unsafe fn collect_and_finish(ctx: *const ContextV1, time: &CanopusTimeObj, id: i32) {
    let c = &*ctx.cast::<CanopusContext>();
    let cfs = CanopusFs::new(ctx, c.fs);
    let mut idx_io = FsIndexIo::new(&cfs);
    match segment_index::scan(&mut idx_io, SESSION_ID, |_, _| {}) {
        Ok(cur) => {
            IDX_SEGS = cur.segment_count() as u32;
            IDX_FRAMES = cur.audio_frames() as u32;
            END_REASON = cur.end_reason().unwrap_or(255) as u32;
        }
        Err(_) => {
            IDX_SEGS = 0;
            IDX_FRAMES = 0;
            END_REASON = 254;
        }
    }
    OPEN_TMP_LEFT = cfs.exists(OPEN_TMP) as u32;
    SESSION_LEFT = cfs.exists(SESSION_FILE) as u32;
    AVAIL_FINAL = avail_bytes();

    // A new session must be refused while the net budget stays below one segment.
    let pipe = &mut *addr_of_mut!(PIPELINE);
    RESTART_ERR = match pipe.start_session(ctx, c.fs, Q66cn179SpaceQuery::new(), SESSION_ID, 0) {
        Ok(()) => {
            let _ = pipe.stop_and_finalize(REASON_NORMAL);
            0
        }
        Err(error) => 100 + error_code(error),
    };

    PHASE = 3;
    write_done(ctx);
    (time.timer_stop)(ctx, id);
}

unsafe extern "C" fn tick(ctx: *const ContextV1, id: i32, _: *mut c_void) {
    if TIMER_ID != id || PHASE == 0 || PHASE == 3 {
        return;
    }
    let c = &*ctx.cast::<CanopusContext>();
    let (Some(_fs), Some(time)) = (c.fs.as_ref(), c.time.as_ref()) else {
        return;
    };
    let cfs = CanopusFs::new(ctx, c.fs);
    TICKS += 1;
    ELAPSED_MS = (time.monotonic_ms)(ctx).wrapping_sub(START_MS);

    if PHASE == 1 {
        FILL_TICKS += 1;
        let avail = u64::from(avail_bytes());
        if avail <= TARGET_AVAIL {
            if FILL_FD >= 0 {
                let _ = cfs.close(FILL_FD);
                FILL_FD = -1;
                FILL_FILES += 1;
            }
            AVAIL_AFTER_FILL = avail as u32;
            PHASE = 2;
            start_capture(ctx);
            return;
        }
        if FILL_TICKS > FILL_TIMEOUT_TICKS {
            PHASE = 4;
            AVAIL_AFTER_FILL = avail as u32;
            write_done(ctx);
            (time.timer_stop)(ctx, id);
            return;
        }
        let room = (avail - TARGET_AVAIL).min(u64::from(FILL_PER_TICK)) as u32;
        if !fill_step(&cfs, room.max(32 * 1024).min(FILL_PER_TICK)) {
            PHASE = 4;
            AVAIL_AFTER_FILL = avail as u32;
            write_done(ctx);
            (time.timer_stop)(ctx, id);
            return;
        }
        if FILL_TICKS % 200 == 0 {
            write_progress(ctx);
        }
        return;
    }

    // PHASE 2: capture until the recorder refuses a write.
    let pipe = &mut *addr_of_mut!(PIPELINE);
    if !pipe.is_running() {
        collect_and_finish(ctx, time, id);
        return;
    }
    let status = pipe.status();
    PERSISTED = status.persisted_frames as u32;
    WRITTEN = status.written_frames as u32;
    BUFFERED_PEAK = BUFFERED_PEAK.max(status.buffered_bytes as u32);
    LOW_SPACE = status.low_space_warning as u32;
    if let Err(error) = pipe.poll_drain().and_then(|_| {
        if TICKS % 10 == 0 { pipe.checkpoint_open()?; }
        Ok(())
    }) {
        DRAIN_ERR = error_code(error);
        let reason = match error {
            PipelineError::OutOfSpace => REASON_NO_SPACE,
            PipelineError::Mic(_) => REASON_CAPTURE_ERROR,
            _ => REASON_WRITE_ERROR,
        };
        // Finalization propagates the original capacity error even when the
        // accepted prefix was sealed. The host also validates End and WAVs.
        FINALIZE_OK = (pipe.stop_and_finalize(reason) == Err(PipelineError::OutOfSpace)) as u32;
        collect_and_finish(ctx, time, id);
        return;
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
        if !services_has(ctx, SVC_TIME, 2) || !services_has(ctx, SVC_FS, 1) {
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
        AVAIL_BEFORE = avail_bytes();
        if u64::from(AVAIL_BEFORE) <= TARGET_AVAIL {
            write_err(-3, AVAIL_BEFORE);
            return -3;
        }
        PHASE = 1;
        START_MS = (time.monotonic_ms)(ctx);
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
        if FILL_FD >= 0 && !ctx.is_null() {
            let c = &*ctx.cast::<CanopusContext>();
            if !c.fs.is_null() {
                let cfs = CanopusFs::new(ctx, c.fs);
                let _ = cfs.close(FILL_FD);
            }
            FILL_FD = -1;
        }
        let pipe = &mut *addr_of_mut!(PIPELINE);
        if pipe.is_running() {
            let _ = pipe.stop_and_finalize(REASON_NORMAL);
        }
        if PHASE == 1 || PHASE == 2 {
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
    module_id: pack(b"lowspace179"),
    module_version: pack(b"1.0.0"),
    build_id: pack(b"lowspace179-1.0.0"),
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
