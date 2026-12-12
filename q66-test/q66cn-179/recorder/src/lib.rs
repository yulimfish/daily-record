//! Single-use Mirage probe. Run only on a new isolated .179 instance.
#![no_std]

use canopus_abi::*;
use core::alloc::{GlobalAlloc, Layout};
use core::ffi::c_void;
use core::ptr::{addr_of_mut, null_mut};
use daily_record_core::recording::{Recorder, Sink, DEFAULT_SEGMENT_BUDGET_BYTES};
use daily_record_core::recovery::pcm16_header;

// Other core modules link alloc. This probe uses the heap-free Recorder only.
struct NoHeap;
unsafe impl GlobalAlloc for NoHeap {
    unsafe fn alloc(&self, _: Layout) -> *mut u8 { null_mut() }
    unsafe fn dealloc(&self, _: *mut u8, _: Layout) {}
}
#[global_allocator]
static HEAP: NoHeap = NoHeap;

const FRAMES: u64 = 320_000;
const TEMP: &[u8] = b"open.tmp\0";
const DONE: &[u8] = b"done.bin\0";
const FILES: [&[u8]; 3] = [b"1.wav\0", b"2.wav\0", b"3.wav\0"];

struct Files {
    ctx: *const ContextV1,
    fs: *const CanopusFsObj,
    fd: i32,
}

impl Files {
    fn header(&mut self, mut bytes: &[u8]) -> Result<(), ()> {
        while !bytes.is_empty() {
            let n = self.append(bytes)?;
            if n == 0 || n > bytes.len() { return Err(()); }
            bytes = &bytes[n..];
        }
        Ok(())
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        if self.fd >= 0 { unsafe { ((*self.fs).close)(self.ctx, self.fd); } }
    }
}

impl Sink for Files {
    type Error = ();

    fn available(&mut self) -> Result<Option<u64>, ()> {
        // Test budget only. Canopus FS v1 cannot report real free space.
        Ok(Some(DEFAULT_SEGMENT_BUDGET_BYTES))
    }

    fn begin(&mut self, segment: u32, _: u64) -> Result<(), ()> {
        if segment > FILES.len() as u32 || self.fd >= 0 { return Err(()); }
        unsafe {
            let fs = &*self.fs;
            if (fs.exists)(self.ctx, TEMP.as_ptr().cast()) != 0 { return Err(()); }
            self.fd = (fs.open)(self.ctx, TEMP.as_ptr().cast(), FS_CREATE | FS_WRITE);
        }
        if self.fd < 0 { return Err(()); }
        self.header(&[0; 44])
    }

    fn append(&mut self, bytes: &[u8]) -> Result<usize, ()> {
        let n = unsafe { ((*self.fs).write)(self.ctx, self.fd, bytes.as_ptr().cast(), bytes.len() as u32) };
        usize::try_from(n).map_err(|_| ())
    }

    fn seal(&mut self, segment: u32, _: u64, frames: u64) -> Result<(), ()> {
        let header = pcm16_header(16_000, 1, frames).map_err(|_| ())?;
        let name = FILES[segment as usize - 1].as_ptr().cast();
        unsafe {
            let fs = &*self.fs;
            if (fs.seek)(self.ctx, self.fd, 0, FS_SEEK_SET) != 0 { return Err(()); }
            self.header(&header)?;
            if (fs.size)(self.ctx, self.fd) != 44 + 2 * frames as i64 || (fs.sync)(self.ctx, self.fd) != 0 { return Err(()); }
            let fd = core::mem::replace(&mut self.fd, -1);
            if (fs.close)(self.ctx, fd) != 0 || (fs.exists)(self.ctx, name) != 0
                || (fs.rename)(self.ctx, TEMP.as_ptr().cast(), name) != 0 { return Err(()); }
        }
        Ok(())
    }
}

struct Run {
    recorder: Recorder<Files>,
    start: u32,
    timer: i32,
    samples: [u16; 512],
}

// Supervisor serializes lifecycle and timer callbacks on the module owner.
static mut RUN: Option<Run> = None;

unsafe extern "C" fn tick(ctx: *const ContextV1, id: i32, _: *mut c_void) {
    let slot = &mut *addr_of_mut!(RUN);
    let Some(run) = slot.as_mut() else { return };
    if run.timer != id { return; }
    let c = &*ctx.cast::<CanopusContext>();
    let time = &*c.time;
    let elapsed = (time.monotonic_ms)(ctx).wrapping_sub(run.start);
    let goal = (u64::from(elapsed) * 16).min(FRAMES);
    let recorder = &mut run.recorder;
    while recorder.written_frames() < goal {
        let first = recorder.written_frames();
        let n = (goal - first).min(run.samples.len() as u64) as usize;
        for (i, sample) in run.samples[..n].iter_mut().enumerate() {
            *sample = (first + i as u64) as u16;
        }
        let bytes = core::slice::from_raw_parts(run.samples.as_ptr().cast(), n * 2);
        if recorder.accept(first, bytes).is_err() { break; }
    }
    if recorder.written_frames() == goal && goal < FRAMES { return; }
    (time.timer_stop)(ctx, id);
    if recorder.stop().is_ok() && recorder.persisted_frames() == FRAMES {
        let result = [recorder.persisted_frames() as u32, (time.monotonic_ms)(ctx).wrapping_sub(run.start)];
        ((*c.fs).write_all)(ctx, DONE.as_ptr().cast(), result.as_ptr().cast(), 8);
    }
}

extern "C" fn activate(ctx: *const ContextV1) -> i32 {
    unsafe {
        let slot = &mut *addr_of_mut!(RUN);
        if slot.is_some() || !services_has(ctx, SVC_TIME, 2) || !services_has(ctx, SVC_FS, 1) { return -1; }
        let c = &*ctx.cast::<CanopusContext>();
        let (Some(fs), Some(time)) = (c.fs.as_ref(), c.time.as_ref()) else { return -2 };
        if FILES.into_iter().chain([DONE, TEMP]).any(|p| (fs.exists)(ctx, p.as_ptr().cast()) != 0) { return -3; }
        let sink = Files {ctx, fs, fd: -1};
        let Ok(recorder) = Recorder::with_byte_budget(sink, DEFAULT_SEGMENT_BUDGET_BYTES, 2, 44, 0) else { return -4 };
        let timer = (time.timer_create)(ctx, 250, 1, tick, null_mut());
        if timer < 0 { return -5; }
        *slot = Some(Run { recorder, timer, start: (time.monotonic_ms)(ctx), samples: [0; 512] });
        if (time.timer_set_background)(ctx, timer, 1) != 0 || (time.timer_start)(ctx, timer) != 0 {
            (time.timer_destroy)(ctx, timer);
            *slot = None;
            return -6;
        }
    }
    0
}

#[no_mangle]
pub extern "C" fn canopus_mod_stop(ctx: *const ContextV1) -> i32 {
    unsafe {
        if let Some(run) = (*addr_of_mut!(RUN)).take() {
            let time = &*(*ctx.cast::<CanopusContext>()).time;
            (time.timer_stop)(ctx, run.timer);
            (time.timer_destroy)(ctx, run.timer);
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
    module_id: pack(b"recorder179"), module_version: pack(b"1.0.0"),
    build_id: pack(b"recorder179-1.0.0"), target_id: pack(env!("CANOPUS_TARGET_ID").as_bytes()),
    prepare: Some(canopus_mod_prepare), activate: Some(activate),
    deactivate: Some(canopus_mod_stop), stop: Some(canopus_mod_stop), query: Some(query),
    publish_native_app: None, publish_native_app_stage: None,
};
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! { loop {} }
