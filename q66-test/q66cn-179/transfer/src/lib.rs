//! Mirage Q66CN 4.100.179 live CanopusConnect transfer probe.
//! Links the production `daily_record` `FsBackend`, `Endpoint`, `Sender`, and `storage`,
//! seeds a valid `1.wav` + `idx_1.bin` (`DRI2`) on `/data`, and enables export.
#![no_std]
extern crate alloc;

use canopus_abi::*;
use core::ffi::{c_char, c_void};
use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use daily_record_core::segment_index::{append_segment, scan, SegmentRecord, REASON_NORMAL};
use sha2::{Digest, Sha256};

#[path = "../../../../daily_record/src/capture_pipeline.rs"]
pub mod capture_pipeline;
#[path = "../../../../daily_record/src/consent.rs"]
pub mod consent;
#[path = "../../../../daily_record/src/endpoint.rs"]
pub mod endpoint;
#[path = "../../../../daily_record/src/fs_space.rs"]
pub mod fs_space;
#[path = "../../../../daily_record/src/heap.rs"]
pub mod heap;
#[path = "../../../../daily_record/src/mic.rs"]
pub mod mic;
#[path = "../../../../daily_record/src/protocol.rs"]
pub mod protocol;
#[path = "../../../../daily_record/src/sender.rs"]
pub mod sender;
#[path = "../../../../daily_record/src/storage.rs"]
pub mod storage;

#[global_allocator]
static HEAP: heap::StaticPool = heap::StaticPool::new();

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    loop {}
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static RESIDENT: AtomicBool = AtomicBool::new(false);
static EXPORT_GEN: AtomicU32 = AtomicU32::new(1);
static CALLBACK_BUSY: AtomicBool = AtomicBool::new(false);
static mut ENDPOINT: endpoint::Endpoint = endpoint::Endpoint::new();
static mut SNAPSHOT_STORE: sender::SnapshotStore = sender::SnapshotStore::new();

struct DeviceTransport {
    ctx: *const ContextV1,
    connect: *const CanopusConnectObj,
    generation: Option<u64>,
}

impl endpoint::Transport for DeviceTransport {
    fn listening(&mut self) -> bool {
        unsafe { ((*self.connect).remote_listening)(self.ctx) == 1 }
    }
    fn generation(&self) -> Option<u64> {
        self.generation
    }
    fn send(&mut self, frame: &[u8]) -> i32 {
        unsafe { ((*self.connect).send)(self.ctx, 2, frame.as_ptr().cast(), frame.len() as u32) }
    }
}

fn context<'a>(ctx: *const ContextV1) -> Option<&'a CanopusContext> {
    unsafe { (ctx as *const CanopusContext).as_ref() }
}

fn seed_demo_recording(cfs: &storage::CanopusFs) {
    use storage::FsOps;
    if cfs.exists(b"idx_1.bin\0") || cfs.exists(b"1.wav\0") {
        return;
    }
    // 2048 frames = 4096 B PCM + 44 B WAV header = 4140 B (16 kHz mono PCM16, 128 ms)
    const FRAMES: u32 = 2048;
    const PCM_BYTES: u32 = FRAMES * 2;
    const TOTAL_BYTES: usize = 44 + PCM_BYTES as usize;
    let mut hdr = [0u8; 44];
    hdr[0..4].copy_from_slice(b"RIFF");
    hdr[4..8].copy_from_slice(&(36 + PCM_BYTES).to_le_bytes());
    hdr[8..12].copy_from_slice(b"WAVE");
    hdr[12..16].copy_from_slice(b"fmt ");
    hdr[16..20].copy_from_slice(&16u32.to_le_bytes());
    hdr[20..22].copy_from_slice(&1u16.to_le_bytes());
    hdr[22..24].copy_from_slice(&1u16.to_le_bytes());
    hdr[24..28].copy_from_slice(&16_000u32.to_le_bytes());
    hdr[28..32].copy_from_slice(&32_000u32.to_le_bytes());
    hdr[32..34].copy_from_slice(&2u16.to_le_bytes());
    hdr[34..36].copy_from_slice(&16u16.to_le_bytes());
    hdr[36..40].copy_from_slice(b"data");
    hdr[40..44].copy_from_slice(&PCM_BYTES.to_le_bytes());

    if cfs.exists(b"1.tmp\0") {
        let _ = cfs.remove(b"1.tmp\0");
    }
    let Ok(fd) = cfs.open(b"1.tmp\0", FS_CREATE | FS_WRITE | FS_TRUNC) else {
        return;
    };
    let mut hasher = Sha256::new();
    if storage::write_all_fd(cfs, fd, &hdr).is_err() {
        let _ = cfs.close(fd);
        return;
    }
    hasher.update(&hdr);

    let mut chunk = [0u8; 256]; // 128 frames per chunk
    let mut frame_idx = 0usize;
    while frame_idx < FRAMES as usize {
        let n_frames = core::cmp::min(128, FRAMES as usize - frame_idx);
        for j in 0..n_frames {
            let sample = (((frame_idx + j) * 37) & 0xffff) as u16;
            chunk[j * 2..j * 2 + 2].copy_from_slice(&sample.to_le_bytes());
        }
        let slice = &chunk[..n_frames * 2];
        if storage::write_all_fd(cfs, fd, slice).is_err() {
            let _ = cfs.close(fd);
            return;
        }
        hasher.update(slice);
        frame_idx += n_frames;
    }
    let synced = cfs.sync(fd);
    if cfs.close(fd).is_err() || synced.is_err() || cfs.rename(b"1.tmp\0", b"1.wav\0").is_err() {
        return;
    }
    let wav_hash: [u8; 32] = hasher.finalize().into();

    let session = *b"DAILYREC-XFER-01";
    let mut io = storage::FsIndexIo::new(cfs);
    let Ok(mut cursor) = scan(&mut io, session, |_, _| {}) else {
        return;
    };
    let _ = append_segment(
        &mut io,
        &mut cursor,
        &SegmentRecord {
            first_frame: 0,
            frames: u64::from(FRAMES),
            sample_rate: 16_000,
            channels: 1,
            bytes: TOTAL_BYTES as u64,
            sha256: wav_hash,
            reason: REASON_NORMAL,
        },
    );
}

#[no_mangle]
pub extern "C" fn canopus_mod_prepare(_ctx: *const ContextV1) -> i32 {
    ACTIVE.store(false, Ordering::Release);
    RESIDENT.store(false, Ordering::Release);
    EXPORT_GEN.fetch_add(1, Ordering::AcqRel);
    0
}

#[no_mangle]
pub extern "C" fn canopus_mod_stop(ctx: *const ContextV1) -> i32 {
    ACTIVE.store(false, Ordering::Release);
    if let Some(c) = context(ctx) {
        if unsafe { services_has(ctx, SVC_CONNECT, 1) } && !c.connect.is_null() {
            unsafe { ((*c.connect).listen)(ctx, None, core::ptr::null_mut()) };
        }
    }
    if RESIDENT.load(Ordering::Acquire) {
        RESULT_REBOOT_REQUIRED as i32
    } else {
        0
    }
}

extern "C" fn activate(ctx: *const ContextV1) -> i32 {
    if option_env!("DAILY_RECORD_MIRAGE_FIXTURE") != Some("1") { return -1; }
    if ctx.is_null() {
        return -22;
    }
    if ACTIVE.swap(true, Ordering::AcqRel) {
        return 0;
    }
    if let Some(c) = context(ctx) {
        if unsafe { services_has(ctx, SVC_FS, 1) } && !c.fs.is_null() {
            let cfs = storage::CanopusFs::new(ctx, c.fs);
            seed_demo_recording(&cfs);
        }
        let status = if unsafe { services_has(ctx, SVC_CONNECT, 1) } && !c.connect.is_null() {
            unsafe { ((*c.connect).listen)(ctx, Some(on_message), core::ptr::null_mut()) }
        } else {
            -38
        };
        if unsafe { services_has(ctx, SVC_LOG, 1) } && !c.log.is_null() {
            let msg: &[u8] = if status == 0 {
                b"daily_record transfer probe: listening\0"
            } else {
                b"daily_record transfer probe: listen failed\0"
            };
            unsafe { ((*c.log).info)(ctx, msg.as_ptr() as *const c_char) };
        }
        if status != 0 {
            ACTIVE.store(false, Ordering::Release);
            return status;
        }
    }
    RESIDENT.store(true, Ordering::Release);
    0
}

extern "C" fn deactivate(_ctx: *const ContextV1) -> i32 {
    if RESIDENT.load(Ordering::Acquire) {
        RESULT_REBOOT_REQUIRED as i32
    } else {
        0
    }
}

unsafe extern "C" fn on_message(
    ctx: *const ContextV1,
    kind: u32,
    data: *const c_void,
    len: u32,
    _user: *mut c_void,
) {
    if !ACTIVE.load(Ordering::Acquire) || kind != 2 || data.is_null() || len > 480 {
        return;
    }
    let Some(c) = context(ctx) else { return };
    if !services_has(ctx, SVC_CONNECT, 1) || c.connect.is_null() {
        return;
    }
    if !services_has(ctx, SVC_FS, 1) || c.fs.is_null() {
        return;
    }
    if CALLBACK_BUSY
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    struct CallbackGuard;
    impl Drop for CallbackGuard {
        fn drop(&mut self) {
            CALLBACK_BUSY.store(false, Ordering::Release);
        }
    }
    let _guard = CallbackGuard;
    let input = core::slice::from_raw_parts(data.cast::<u8>(), len as usize);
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
    let store = &mut *addr_of_mut!(SNAPSHOT_STORE);
    let mut backend = sender::FsBackend::new(store, &cfs, true, gen, now_ms, Some(peer), (0, 0));
    let mut transport = DeviceTransport {
        ctx,
        connect: c.connect,
        generation: Some(gen),
    };
    (*addr_of_mut!(ENDPOINT)).on_message(&mut backend, &mut transport, Some(gen), kind, input);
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
    target_id: pack(match option_env!("CANOPUS_TARGET_ID") {
        Some(id) => id.as_bytes(),
        None => b"host-test",
    }),
    prepare: Some(canopus_mod_prepare),
    activate: Some(activate),
    deactivate: Some(deactivate),
    stop: Some(canopus_mod_stop),
    query: None,
    publish_native_app: None,
    publish_native_app_stage: None,
};
