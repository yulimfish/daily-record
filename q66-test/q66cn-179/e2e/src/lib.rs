//! End-to-end Mirage Q66CN 4.100.179 probe exercising production `daily_record` crates:
//! Boot 1: live simulated CODEC RX DMA -> MicCapture -> CapturePipeline -> 1.wav + idx_1.bin + open.tmp + session.bin (killed via SIGKILL mid-segment 2).
//! Boot 2: post-SIGKILL reboot -> recover_pending_session() -> 2.wav + idx_2.bin + idx_3.bin + e2e_done.bin.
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

use capture_pipeline::{CanopusFsSink, CapturePipeline};
use fs_space::{Q66cn179SpaceQuery, SpaceQuery, DEFAULT_RESERVE_BYTES};
use heap::StaticPool;
use mic::{MicCapture, Q66cn179FirmwareMic};
use storage::{
    recover_pending_session, write_atomic_replace, CanopusFs, FsIndexIo, FsOps, StartupRecovery,
    SESSION_FILE,
};
use daily_record_core::segment_index::{self, REASON_INTERRUPTED};

#[global_allocator]
static HEAP: StaticPool = StaticPool::new();

const SESSION_ID: [u8; 16] = *b"DAILYREC-E2E-179";
const DONE_FILE: &[u8] = b"e2e_done.bin\0";
const DONE_TMP: &[u8] = b"e2e_done.tmp\0";
const BOOT1_MARK: &[u8] = b"boot1_armed.bin\0";
const ARMED_FOR_CRASH: &[u8] = b"armed_for_crash.bin\0";

static mut PIPELINE: CapturePipeline<
    CanopusFsSink<Q66cn179SpaceQuery>,
    Q66cn179FirmwareMic,
> = CapturePipeline::new(MicCapture::new_q66cn_179(), DEFAULT_RESERVE_BYTES);

static mut TIMER_ID: i32 = -1;
static mut TICKS: u32 = 0;

unsafe extern "C" fn tick(ctx: *const ContextV1, id: i32, _: *mut c_void) {
    if TIMER_ID != id {
        return;
    }
    let c = &*ctx.cast::<CanopusContext>();
    let (Some(_fs), Some(time)) = (c.fs.as_ref(), c.time.as_ref()) else {
        return;
    };
    let pipe = &mut *addr_of_mut!(PIPELINE);
    if !pipe.is_running() {
        (time.timer_stop)(ctx, id);
        return;
    }
    if pipe.poll_drain().is_err() {
        let _ = pipe.stop_and_finalize(segment_index::REASON_WRITE_ERROR);
        (time.timer_stop)(ctx, id);
        return;
    }
    TICKS += 1;
    // Checkpoint every 500 ms (10 ticks at 50 ms) so open.tmp + session.bin stay fresh before SIGKILL.
    if TICKS % 10 == 0 {
        if pipe.checkpoint_open().is_err() {
            let _ = pipe.stop_and_finalize(segment_index::REASON_WRITE_ERROR);
            (time.timer_stop)(ctx, id);
            return;
        }
        let st = pipe.status();
        // Once 1.wav is sealed (>= 131,050 persisted frames) and segment 2 has >= 16,000 frames written,
        // write boot1_armed.bin so the host runner knows it can SIGKILL QEMU mid-recording!
        if st.persisted_frames >= 131_050 && st.written_frames >= 131_050 + 16_000 {
            let cfs = CanopusFs::new(ctx, c.fs);
            if !cfs.exists(BOOT1_MARK) {
                let _ = write_atomic_replace(&cfs, b"boot1_armed.tmp\0", BOOT1_MARK, b"ARMED");
            }
        }
    }
}

extern "C" fn activate(ctx: *const ContextV1) -> i32 {
    if ctx.is_null() || option_env!("DAILY_RECORD_MIRAGE_FIXTURE") != Some("1") { return -1; }
    unsafe {
        if TIMER_ID >= 0 { return 0; }
        if !services_has(ctx, SVC_TIME, 2) || !services_has(ctx, SVC_FS, 1) {
            return -1;
        }
        let c = &*ctx.cast::<CanopusContext>();
        let (Some(_fs), Some(time)) = (c.fs.as_ref(), c.time.as_ref()) else {
            return -2;
        };
        let cfs = CanopusFs::new(ctx, c.fs);

        if cfs.exists(DONE_FILE) {
            return 0;
        }

        if !cfs.exists(ARMED_FOR_CRASH) && !cfs.exists(SESSION_FILE) {
            // Boot 1 (--activate): mark armed and exit cleanly so Boot 2 runs live capture -> SIGKILL.
            let _ = write_atomic_replace(&cfs, b"armed.tmp\0", ARMED_FOR_CRASH, b"1");
            return 0;
        }

        if cfs.exists(SESSION_FILE) {
            // Boot 2: post-SIGKILL automatic recovery + SegmentIndex verification!
            let rec_res = recover_pending_session(&cfs);
            let (kind, seg, frames, disc) = match rec_res {
                Ok(StartupRecovery::Recovered { segment, frames, discarded_tail_bytes }) => {
                    (1u32, segment, frames as u32, discarded_tail_bytes as u32)
                }
                Ok(StartupRecovery::Clean) => (0, 0, 0, 0),
                Ok(StartupRecovery::ClosedWithoutOpenTail) => (2, 0, 0, 0),
                Err(_) => (3, 0, 0, 0),
            };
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
            let avail_kb = Q66cn179SpaceQuery::new()
                .query_data_space()
                .map(|r| (r.avail_bytes / 1024) as u32)
                .unwrap_or(0);

            let mut summary = [0u8; 36];
            summary[0..4].copy_from_slice(b"E2E1");
            summary[4..8].copy_from_slice(&kind.to_le_bytes());
            summary[8..12].copy_from_slice(&seg.to_le_bytes());
            summary[12..16].copy_from_slice(&frames.to_le_bytes());
            summary[16..20].copy_from_slice(&disc.to_le_bytes());
            summary[20..24].copy_from_slice(&idx_segs.to_le_bytes());
            summary[24..28].copy_from_slice(&idx_frames.to_le_bytes());
            summary[28..32].copy_from_slice(&end_reason.to_le_bytes());
            summary[32..36].copy_from_slice(&avail_kb.to_le_bytes());
            let _ = write_atomic_replace(&cfs, DONE_TMP, DONE_FILE, &summary);
            let _ = REASON_INTERRUPTED;
            return 0;
        }

        // Boot 1: start live mic capture via CapturePipeline -> CanopusFsSink
        let Ok(sink) = CanopusFsSink::new(ctx, c.fs, Q66cn179SpaceQuery::new(), SESSION_ID) else {
            return -3;
        };
        let pipe = &mut *addr_of_mut!(PIPELINE);
        if pipe.start(sink).is_err() {
            return -4;
        }
        let tid = (time.timer_create)(ctx, 50, 1, tick, null_mut());
        if tid < 0 {
            let _ = pipe.stop_and_finalize(segment_index::REASON_CAPTURE_ERROR);
            return -5;
        }
        TIMER_ID = tid;
        TICKS = 0;
        if (time.timer_set_background)(ctx, tid, 1) != 0 || (time.timer_start)(ctx, tid) != 0 {
            (time.timer_destroy)(ctx, tid);
            TIMER_ID = -1;
            let _ = pipe.stop_and_finalize(segment_index::REASON_CAPTURE_ERROR);
            return -6;
        }
    }
    0
}

#[no_mangle]
pub extern "C" fn canopus_mod_stop(ctx: *const ContextV1) -> i32 {
    unsafe {
        let tid = core::mem::replace(&mut *addr_of_mut!(TIMER_ID), -1);
        if tid >= 0 && !ctx.is_null() {
            let time = &*(*ctx.cast::<CanopusContext>()).time;
            (time.timer_stop)(ctx, tid);
            (time.timer_destroy)(ctx, tid);
        }
        let pipe = &mut *addr_of_mut!(PIPELINE);
        if pipe.is_running() {
            let _ = pipe.stop_and_finalize(daily_record_core::segment_index::REASON_NORMAL);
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
    module_id: pack(b"e2e179"), module_version: pack(b"1.0.0"),
    build_id: pack(b"e2e179-1.0.0"), target_id: pack(env!("CANOPUS_TARGET_ID").as_bytes()),
    prepare: Some(canopus_mod_prepare), activate: Some(activate),
    deactivate: Some(canopus_mod_stop), stop: Some(canopus_mod_stop), query: Some(query),
    publish_native_app: None, publish_native_app_stage: None,
};
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! { loop {} }
