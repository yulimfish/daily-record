//! Mirage Q66CN 4.100.179 real `algo_sleep` uORB injection probe.
//!
//! Exercises the real firmware uORB sleep-trigger chain on Q66CN 4.100.179:
//!   `orb_advertise_multi_queue(ORB_ID(algo_sleep), ...)` / `orb_publish(...)`
//!     -> firmware `topic_algo_sleep_cb` (`0x0C6D_3C22`)
//!     -> `ALGO_SLEEP_STATUS_ADDR` (`0x200C_1C24`)
//!     -> `SleepController<Q66cn179FirmwareSleep>`
//!     -> `CapturePipeline` pause on `EnteredSleep(Sleeping)` and wake on `WokeUp(Awake)`.
//!
//! Never writes to `ALGO_SLEEP_STATUS_ADDR` directly.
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
use daily_record_core::recording::Sink;
use daily_record_core::segment_index::{self, REASON_NORMAL, REASON_WRITE_ERROR};
use fs_space::{Q66cn179SpaceQuery, SpaceQuery, DEFAULT_RESERVE_BYTES};
use heap::StaticPool;
use mic::{MicCapture, Q66cn179FirmwareMic};
use sleep::{Q66cn179FirmwareSleep, SleepController, SleepTransition};
use storage::{write_atomic_replace, CanopusFs, FsIndexIo, FsOps};

#[global_allocator]
static HEAP: StaticPool = StaticPool::new();

// Q66CN 4.100.179 verified uORB firmware addresses.
const FLASH_DATA_DELTA: usize = 0x2000_0000;
const ORB_ADV_ENTRY: usize = 0x0C46_6420;
const ORB_ADV_PROLOGUE: u32 = 0x0C00_F04F;
const ORB_PUB_ENTRY: usize = 0x0C3F_1140;
const ORB_PUB_PROLOGUE: u32 = 0x4604_B598;
const ORB_UNADV_ENTRY: usize = 0x0C90_6A7C;
const ORB_UNADV_PROLOGUE: u32 = 0xAF00_B580;
const ALGO_SLEEP_META_ADDR: usize = 0x2CA2_FFD0;
const ALGO_SLEEP_O_SIZE: u16 = 168;

// Raw values observed by `topic_algo_sleep_cb` (`0x0C6D_3C22`) at `data[0]`:
// 4 -> Sleeping (1), 6 -> SleepingReal (2), 5 -> Awake (3).
const RAW_ALGO_SLEEPING: u8 = 4;
const RAW_ALGO_AWAKE: u8 = 5;

type OrbAdvFn = unsafe extern "C" fn(*const c_void, *const u8, *mut i32, u32) -> i32;
type OrbPubFn = unsafe extern "C" fn(*const c_void, i32, *const u8) -> i32;
type OrbUnadvFn = unsafe extern "C" fn(i32) -> i32;

const SESSION_ID: [u8; 16] = *b"DAILYREC-SIJ-179";
const DONE_FILE: &[u8] = b"sleepinj_done.bin\0";
const DONE_TMP: &[u8] = b"sleepinj_done.tmp\0";
const ERR_FILE: &[u8] = b"sleepinj_err.bin\0";
const ERR_TMP: &[u8] = b"sleepinj_err.tmp\0";
const STAGE_FILE: &[u8] = b"sleepinj_stage.bin\0";
const STAGE_TMP: &[u8] = b"sleepinj_stage.tmp\0";

const WARMUP_MS: u32 = 15 * 1000;
const CAPTURE_S1_TICKS: u32 = 120; // ~6 s
const PAUSE_TICKS: u32 = 80; // ~4 s
const CAPTURE_S2_TICKS: u32 = 100; // ~5 s
const DONE_BYTES: usize = 4 + 4 * 17;

static mut PIPELINE: CapturePipeline<
    CanopusFsSink<Q66cn179SpaceQuery>,
    Q66cn179FirmwareMic,
> = CapturePipeline::new(MicCapture::new_q66cn_179(), DEFAULT_RESERVE_BYTES);

struct ResumeMemSink;
impl Sink for ResumeMemSink {
    type Error = ();
    fn available(&mut self) -> Result<Option<u64>, ()> {
        Ok(Some(DEFAULT_RESERVE_BYTES + 16 * 1024 * 1024))
    }
    fn begin(&mut self, _seg: u32, _first: u64) -> Result<(), ()> { Ok(()) }
    fn append(&mut self, bytes: &[u8]) -> Result<usize, ()> { Ok(bytes.len()) }
    fn seal(&mut self, _seg: u32, _first: u64, _frames: u64) -> Result<(), ()> { Ok(()) }
}

static mut RESUME_PIPELINE: CapturePipeline<ResumeMemSink, Q66cn179FirmwareMic> =
    CapturePipeline::new(MicCapture::new_q66cn_179(), DEFAULT_RESERVE_BYTES);

static mut SLEEP_CTRL: SleepController<Q66cn179FirmwareSleep> =
    SleepController::new(Q66cn179FirmwareSleep::new());

static mut TIMER_ID: i32 = -1;
static mut ORB_FD: i32 = -1;
// 1 = warmup, 2 = capturing s1, 3 = wait sleep transition, 4 = paused while sleeping,
// 5 = wait wake transition, 6 = capturing s2 (resumed), 7 = done
static mut PHASE: u32 = 0;
static mut PHASE_TICKS: u32 = 0;
static mut START_MS: u32 = 0;
static mut ELAPSED_MS: u32 = 0;
static mut PROLOGUE_OK: u32 = 0;
static mut ORB_ADV_OK: u32 = 0;
static mut ORB_PUB_SLEEP_OK: u32 = 0;
static mut ORB_PUB_AWAKE_OK: u32 = 0;
static mut ENTERED_SLEEP: u32 = 0;
static mut SLEEP_STATUS_ON_PAUSE: u32 = 255;
static mut WOKE_UP: u32 = 0;
static mut AWAKE_STATUS_ON_RESUME: u32 = 255;
static mut PAUSED_TICKS_COUNT: u32 = 0;
static mut S1_SEGS: u32 = 0;
static mut S1_FRAMES: u32 = 0;
static mut S1_END_REASON: u32 = 255;
static mut S2_FRAMES: u32 = 0;
static mut DRAIN_ERR: u32 = 0;

fn put_u32(out: &mut [u8], pos: &mut usize, v: u32) {
    out[*pos..*pos + 4].copy_from_slice(&v.to_le_bytes());
    *pos += 4;
}

unsafe fn verify_uorb_firmware() -> bool {
    let adv_p = core::ptr::read_volatile((ORB_ADV_ENTRY + FLASH_DATA_DELTA) as *const u32);
    let pub_p = core::ptr::read_volatile((ORB_PUB_ENTRY + FLASH_DATA_DELTA) as *const u32);
    let unadv_p = core::ptr::read_volatile((ORB_UNADV_ENTRY + FLASH_DATA_DELTA) as *const u32);
    let o_size = core::ptr::read_volatile((ALGO_SLEEP_META_ADDR + 4) as *const u16);
    adv_p == ORB_ADV_PROLOGUE
        && pub_p == ORB_PUB_PROLOGUE
        && unadv_p == ORB_UNADV_PROLOGUE
        && o_size == ALGO_SLEEP_O_SIZE
}

unsafe fn inject_sleep_raw(raw_state: u8) -> bool {
    let mut msg = [0u8; ALGO_SLEEP_O_SIZE as usize];
    msg[0] = raw_state;
    let meta = ALGO_SLEEP_META_ADDR as *const c_void;
    if ORB_FD < 0 {
        let adv: OrbAdvFn = core::mem::transmute(ORB_ADV_ENTRY | 1);
        let mut inst: i32 = 0;
        let fd = adv(meta, msg.as_ptr(), &mut inst, 1);
        if fd < 0 {
            return false;
        }
        ORB_FD = fd;
        ORB_ADV_OK = 1;
    }
    let pub_fn: OrbPubFn = core::mem::transmute(ORB_PUB_ENTRY | 1);
    pub_fn(meta, ORB_FD, msg.as_ptr()) == 0
}

unsafe fn write_stage(ctx: *const ContextV1, stage: u32) {
    let c = &*ctx.cast::<CanopusContext>();
    if c.fs.is_null() {
        return;
    }
    let cfs = CanopusFs::new(ctx, c.fs);
    let _ = write_atomic_replace(&cfs, STAGE_TMP, STAGE_FILE, &stage.to_le_bytes());
}

unsafe fn write_done(ctx: *const ContextV1) {
    let c = &*ctx.cast::<CanopusContext>();
    if c.fs.is_null() {
        return;
    }
    let cfs = CanopusFs::new(ctx, c.fs);
    let mut out = [0u8; DONE_BYTES];
    out[0..4].copy_from_slice(b"SIJ1");
    let mut pos = 4;
    put_u32(&mut out, &mut pos, PHASE);
    put_u32(&mut out, &mut pos, ELAPSED_MS);
    put_u32(&mut out, &mut pos, PROLOGUE_OK);
    put_u32(&mut out, &mut pos, ORB_ADV_OK);
    put_u32(&mut out, &mut pos, ORB_PUB_SLEEP_OK);
    put_u32(&mut out, &mut pos, ORB_PUB_AWAKE_OK);
    put_u32(&mut out, &mut pos, ENTERED_SLEEP);
    put_u32(&mut out, &mut pos, SLEEP_STATUS_ON_PAUSE);
    put_u32(&mut out, &mut pos, WOKE_UP);
    put_u32(&mut out, &mut pos, AWAKE_STATUS_ON_RESUME);
    put_u32(&mut out, &mut pos, PAUSED_TICKS_COUNT);
    put_u32(&mut out, &mut pos, S1_SEGS);
    put_u32(&mut out, &mut pos, S1_FRAMES);
    put_u32(&mut out, &mut pos, S1_END_REASON);
    put_u32(&mut out, &mut pos, S2_FRAMES);
    put_u32(&mut out, &mut pos, DRAIN_ERR);
    put_u32(&mut out, &mut pos, SLEEP_CTRL.last_status() as u32);
    let _ = write_atomic_replace(&cfs, DONE_TMP, DONE_FILE, &out);
}

unsafe fn finish(ctx: *const ContextV1, time: &CanopusTimeObj, id: i32) {
    if ORB_FD >= 0 {
        let unadv: OrbUnadvFn = core::mem::transmute(ORB_UNADV_ENTRY | 1);
        let _ = unadv(ORB_FD);
        ORB_FD = -1;
    }
    PHASE = 7;
    write_done(ctx);
    (time.timer_stop)(ctx, id);
}

unsafe extern "C" fn tick(ctx: *const ContextV1, id: i32, _: *mut c_void) {
    if TIMER_ID != id || PHASE == 0 || PHASE == 7 {
        return;
    }
    let c = &*ctx.cast::<CanopusContext>();
    let (Some(_fs), Some(time)) = (c.fs.as_ref(), c.time.as_ref()) else {
        return;
    };
    let pipe = &mut *addr_of_mut!(PIPELINE);
    let rpipe = &mut *addr_of_mut!(RESUME_PIPELINE);
    let ctrl = &mut *addr_of_mut!(SLEEP_CTRL);
    ELAPSED_MS = (time.monotonic_ms)(ctx).wrapping_sub(START_MS);
    PHASE_TICKS += 1;

    match PHASE {
        1 => {
            if ELAPSED_MS < WARMUP_MS {
                return;
            }
            if !verify_uorb_firmware() {
                DRAIN_ERR = 1;
                finish(ctx, time, id);
                return;
            }
            PROLOGUE_OK = 1;
            write_stage(ctx, 2);
            let _ = ctrl.poll();
            match CanopusFsSink::new(ctx, c.fs, Q66cn179SpaceQuery::new(), SESSION_ID) {
                Ok(sink) => {
                    if let Err(e) = pipe.start(sink) {
                        DRAIN_ERR = match e {
                            PipelineError::OutOfSpace => 2,
                            PipelineError::Mic(_) => 4,
                            _ => 5,
                        };
                        finish(ctx, time, id);
                        return;
                    }
                }
                Err(_) => {
                    DRAIN_ERR = 6;
                    finish(ctx, time, id);
                    return;
                }
            }
            PHASE = 2;
            PHASE_TICKS = 0;
            write_stage(ctx, 3);
        }
        2 => {
            if pipe.poll_drain().is_err() {
                let _ = pipe.stop_and_finalize(REASON_WRITE_ERROR);
                DRAIN_ERR = 10;
                finish(ctx, time, id);
                return;
            }
            if PHASE_TICKS >= CAPTURE_S1_TICKS {
                write_stage(ctx, 4);
                if inject_sleep_raw(RAW_ALGO_SLEEPING) {
                    ORB_PUB_SLEEP_OK = 1;
                }
                write_stage(ctx, 5);
                PHASE = 3;
                PHASE_TICKS = 0;
            }
        }
        3 => {
            if pipe.is_running() {
                let _ = pipe.poll_drain();
            }
            if let Ok(SleepTransition::EnteredSleep(st)) = ctrl.poll() {
                ENTERED_SLEEP = 1;
                SLEEP_STATUS_ON_PAUSE = st as u32;
                if pipe.is_running() {
                    let _ = pipe.stop_and_finalize(REASON_NORMAL);
                }
                let cfs = CanopusFs::new(ctx, c.fs);
                let mut idx_io = FsIndexIo::new(&cfs);
                if let Ok(cur) = segment_index::scan(&mut idx_io, SESSION_ID, |_, _| {}) {
                    S1_SEGS = cur.segment_count() as u32;
                    S1_FRAMES = cur.audio_frames() as u32;
                    S1_END_REASON = cur.end_reason().unwrap_or(255) as u32;
                }
                PHASE = 4;
                PHASE_TICKS = 0;
            } else if PHASE_TICKS >= 60 {
                DRAIN_ERR = 20;
                if pipe.is_running() {
                    let _ = pipe.stop_and_finalize(REASON_NORMAL);
                }
                finish(ctx, time, id);
            }
        }
        4 => {
            if !pipe.is_running() {
                PAUSED_TICKS_COUNT += 1;
            }
            if PHASE_TICKS >= PAUSE_TICKS {
                if inject_sleep_raw(RAW_ALGO_AWAKE) {
                    ORB_PUB_AWAKE_OK = 1;
                }
                PHASE = 5;
                PHASE_TICKS = 0;
            }
        }
        5 => {
            if let Ok(SleepTransition::WokeUp(st)) = ctrl.poll() {
                WOKE_UP = 1;
                AWAKE_STATUS_ON_RESUME = st as u32;
                if rpipe.start(ResumeMemSink).is_err() {
                    DRAIN_ERR = 30;
                    finish(ctx, time, id);
                    return;
                }
                PHASE = 6;
                PHASE_TICKS = 0;
            } else if PHASE_TICKS >= 60 {
                DRAIN_ERR = 21;
                finish(ctx, time, id);
            }
        }
        6 => {
            if rpipe.poll_drain().is_err() {
                DRAIN_ERR = 31;
                let _ = rpipe.stop();
                finish(ctx, time, id);
                return;
            }
            if PHASE_TICKS >= CAPTURE_S2_TICKS {
                if let Ok(Some(rec)) = rpipe.stop() {
                    S2_FRAMES = rec.persisted_frames() as u32;
                }
                finish(ctx, time, id);
            }
        }
        _ => {}
    }
}

extern "C" fn activate(ctx: *const ContextV1) -> i32 {
    unsafe {
        let c = &*ctx.cast::<CanopusContext>();
        let write_err = |code: i32| {
            if !c.fs.is_null() {
                let cfs = CanopusFs::new(ctx, c.fs);
                let _ = write_atomic_replace(&cfs, ERR_TMP, ERR_FILE, &code.to_le_bytes());
            }
        };
        if !services_has(ctx, SVC_TIME, 2) || !services_has(ctx, SVC_FS, 1) {
            write_err(-1);
            return -1;
        }
        let (Some(_fs), Some(time)) = (c.fs.as_ref(), c.time.as_ref()) else {
            write_err(-2);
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
        PHASE = 1;
        PHASE_TICKS = 0;
        START_MS = (time.monotonic_ms)(ctx);
        let tid = (time.timer_create)(ctx, 50, 1, tick, null_mut());
        if tid < 0 {
            write_err(-7);
            return -7;
        }
        if (time.timer_set_background)(ctx, tid, 1) != 0 || (time.timer_start)(ctx, tid) != 0 {
            (time.timer_destroy)(ctx, tid);
            write_err(-8);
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
        let rpipe = &mut *addr_of_mut!(RESUME_PIPELINE);
        if rpipe.is_running() {
            let _ = rpipe.stop();
        }
        if ORB_FD >= 0 {
            let unadv: OrbUnadvFn = core::mem::transmute(ORB_UNADV_ENTRY | 1);
            let _ = unadv(ORB_FD);
            ORB_FD = -1;
        }
        if PHASE >= 1 && PHASE < 7 {
            PHASE = 7;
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
    module_id: pack(b"sleepinj179"),
    module_version: pack(b"1.0.0"),
    build_id: pack(b"sleepinj179-1.0.0"),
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
