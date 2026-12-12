//! Isolated Mirage Q66CN 4.100.179 probe for direct firmware mic capture via nuttx_audio_* -> af_stream_*.
//! Target firmware: vela_ap.bin SHA-256 307adabe0ff61c77be73d045a8260e279cddd131c7a535a2678eb34199278a2b.
#![no_std]

use canopus_abi::*;
use core::ffi::c_void;
use core::ptr::{addr_of_mut, null_mut};
use core::sync::atomic::{AtomicU32, Ordering};

// Q66CN 4.100.179 (user-4.100.179-cn-202609302100) Thumb-2 firmware addresses
const AF_THREAD_HANDLE_ADDR: usize = 0x200F_3948;
const NUTTX_AUDIO_OPEN_ADDR: usize = 0x0C91_8A75;
const NUTTX_AUDIO_CLOSE_ADDR: usize = 0x0C91_8C0D;
const NUTTX_AUDIO_START_ADDR: usize = 0x0C91_8C61;
const NUTTX_AUDIO_STOP_ADDR: usize = 0x0C91_8CA9;

type AfStreamHandler = unsafe extern "C" fn(buf: *mut u8, len: u32) -> u32;
type NuttxAudioOpenFn = unsafe extern "C" fn(cfg: *const NuttxAudioCfg) -> *mut c_void;
type NuttxAudioCtrlFn = unsafe extern "C" fn(handle: *mut c_void) -> u32;

#[repr(C)]
struct NuttxAudioCfg {
    sample_rate: u16,
    frame_ms: u16,
    vol: u16,
    channel_num: u16,
    channel_map: u32,
    sample_bits: u8,
    device_type: u8,
    opttype: u8,
    _pad: u8,
    handler: AfStreamHandler,
}

static CB_COUNT: AtomicU32 = AtomicU32::new(0);
static CB_BYTES: AtomicU32 = AtomicU32::new(0);
static CB_LAST_LEN: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" fn mic_callback(_buf: *mut u8, len: u32) -> u32 {
    CB_COUNT.fetch_add(1, Ordering::Relaxed);
    CB_BYTES.fetch_add(len, Ordering::Relaxed);
    CB_LAST_LEN.store(len, Ordering::Relaxed);
    0
}

const RESULT_FILE: &[u8] = b"mic_result.bin\0";

struct ProbeState {
    timer: i32,
    ticks: u32,
    af_thread_before: u32,
    handle: *mut c_void,
    open_ok: u32,
    start_ret: u32,
    stop_ret: u32,
    close_ret: u32,
    done: bool,
}

static mut STATE: Option<ProbeState> = None;

fn write_result(ctx: *const ContextV1, fs: &CanopusFsObj, st: &ProbeState) {
    let mut buf = [0u8; 40];
    buf[0..4].copy_from_slice(b"MIC1");
    buf[4..8].copy_from_slice(&st.af_thread_before.to_le_bytes());
    buf[8..12].copy_from_slice(&(st.handle as u32).to_le_bytes());
    buf[12..16].copy_from_slice(&st.open_ok.to_le_bytes());
    buf[16..20].copy_from_slice(&st.start_ret.to_le_bytes());
    buf[20..24].copy_from_slice(&st.stop_ret.to_le_bytes());
    buf[24..28].copy_from_slice(&st.close_ret.to_le_bytes());
    buf[28..32].copy_from_slice(&CB_COUNT.load(Ordering::Relaxed).to_le_bytes());
    buf[32..36].copy_from_slice(&CB_BYTES.load(Ordering::Relaxed).to_le_bytes());
    buf[36..40].copy_from_slice(&CB_LAST_LEN.load(Ordering::Relaxed).to_le_bytes());
    unsafe {
        let fd = (fs.open)(ctx, RESULT_FILE.as_ptr().cast(), FS_CREATE | FS_WRITE | FS_TRUNC);
        if fd >= 0 {
            let _ = (fs.write)(ctx, fd, buf.as_ptr().cast(), buf.len() as u32);
            let _ = (fs.sync)(ctx, fd);
            let _ = (fs.close)(ctx, fd);
        }
    }
}

unsafe extern "C" fn tick(ctx: *const ContextV1, id: i32, _: *mut c_void) {
    let slot = &mut *addr_of_mut!(STATE);
    let Some(st) = slot.as_mut() else { return };
    if st.timer != id || st.done { return; }
    let c = &*ctx.cast::<CanopusContext>();
    let (Some(fs), Some(time)) = (c.fs.as_ref(), c.time.as_ref()) else { return };

    if st.ticks == 0 {
        st.af_thread_before = core::ptr::read_volatile(AF_THREAD_HANDLE_ADDR as *const u32);
        let cfg = NuttxAudioCfg {
            sample_rate: 16_000,
            frame_ms: 20,
            vol: 16,
            channel_num: 1,
            channel_map: 1, // AUD_CHANNEL_MAP_CH0
            sample_bits: 16,
            device_type: 0, // INT_CODEC -> device 2
            opttype: 1,     // CAPTURE -> stream 1, io_path 1 (AUD_IO_PATH_INPUT_MIC)
            _pad: 0,
            handler: mic_callback,
        };
        let open_fn: NuttxAudioOpenFn = core::mem::transmute(NUTTX_AUDIO_OPEN_ADDR);
        let start_fn: NuttxAudioCtrlFn = core::mem::transmute(NUTTX_AUDIO_START_ADDR);
        let handle = open_fn(&cfg);
        st.handle = handle;
        if !handle.is_null() {
            st.open_ok = 1;
            st.start_ret = start_fn(handle);
        } else {
            st.open_ok = 0;
            st.start_ret = 0xFFFF_FFFF;
        }
        write_result(ctx, fs, st);
        st.ticks = 1;
        if st.open_ok == 0 {
            st.done = true;
            (time.timer_stop)(ctx, id);
        }
        return;
    }

    st.ticks += 1;
    if st.ticks >= 6 {
        if !st.handle.is_null() {
            let stop_fn: NuttxAudioCtrlFn = core::mem::transmute(NUTTX_AUDIO_STOP_ADDR);
            let close_fn: NuttxAudioCtrlFn = core::mem::transmute(NUTTX_AUDIO_CLOSE_ADDR);
            st.stop_ret = stop_fn(st.handle);
            st.close_ret = close_fn(st.handle);
            st.handle = null_mut();
        }
        write_result(ctx, fs, st);
        st.done = true;
        (time.timer_stop)(ctx, id);
    }
}

extern "C" fn activate(ctx: *const ContextV1) -> i32 {
    unsafe {
        let slot = &mut *addr_of_mut!(STATE);
        if slot.is_some() || !services_has(ctx, SVC_TIME, 2) || !services_has(ctx, SVC_FS, 1) { return -1; }
        let c = &*ctx.cast::<CanopusContext>();
        let Some(time) = c.time.as_ref() else { return -2 };
        let timer = (time.timer_create)(ctx, 100, 1, tick, null_mut());
        if timer < 0 { return -3; }
        *slot = Some(ProbeState {
            timer,
            ticks: 0,
            af_thread_before: 0,
            handle: null_mut(),
            open_ok: 0,
            start_ret: 0xFFFF_FFFF,
            stop_ret: 0xFFFF_FFFF,
            close_ret: 0xFFFF_FFFF,
            done: false,
        });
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
        if let Some(st) = (*addr_of_mut!(STATE)).take() {
            if !st.handle.is_null() {
                let stop_fn: NuttxAudioCtrlFn = core::mem::transmute(NUTTX_AUDIO_STOP_ADDR);
                let close_fn: NuttxAudioCtrlFn = core::mem::transmute(NUTTX_AUDIO_CLOSE_ADDR);
                let _ = stop_fn(st.handle);
                let _ = close_fn(st.handle);
            }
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
    module_id: pack(b"mic179"), module_version: pack(b"1.0.0"),
    build_id: pack(b"mic179-1.0.0"), target_id: pack(env!("CANOPUS_TARGET_ID").as_bytes()),
    prepare: Some(canopus_mod_prepare), activate: Some(activate),
    deactivate: Some(canopus_mod_stop), stop: Some(canopus_mod_stop), query: Some(query),
    publish_native_app: None, publish_native_app_stage: None,
};
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! { loop {} }
