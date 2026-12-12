//! Single-use Mirage cross-reboot crash-recovery probe. Run only on a new isolated .179 instance.
//! Boot 1: records 1.wav (sealed), writes unsealed open.tmp + odd byte, writes synced prefix.bin.
//! Boot 2: reloads prefix.bin after reboot, runs recover_pcm -> 2.wav, repeat recovery, and corrupt rejection.
#![no_std]

use canopus_abi::*;
use core::alloc::{GlobalAlloc, Layout};
use core::ffi::c_void;
use core::ptr::{addr_of_mut, null_mut};
use daily_record_core::recording::{Recorder, Sink, DEFAULT_SEGMENT_BUDGET_BYTES};
use daily_record_core::recovery::{pcm16_header, recover_pcm, Recovered, RecoveryError, RecoveryIo};
use sha2::{Digest, Sha256};

// Other core modules link alloc. This probe uses heap-free Recorder and recover_pcm only.
struct NoHeap;
unsafe impl GlobalAlloc for NoHeap {
    unsafe fn alloc(&self, _: Layout) -> *mut u8 { null_mut() }
    unsafe fn dealloc(&self, _: *mut u8, _: Layout) {}
}
#[global_allocator]
static HEAP: NoHeap = NoHeap;

const SEG1_FRAMES: u64 = 131_050;
const SEG2_FRAMES: u64 = 16_000;
const TOTAL_FRAMES: u64 = SEG1_FRAMES + SEG2_FRAMES;
const ODD_TAIL: u8 = 0xAA;

const TEMP: &[u8] = b"open.tmp\0";
const SEG1: &[u8] = b"1.wav\0";
const SEG2: &[u8] = b"2.wav\0";
const SCRATCH2: &[u8] = b"2.tmp\0";
const PREFIX: &[u8] = b"prefix.bin\0";
const PREFIX_TMP: &[u8] = b"prefix.tmp\0";
const PREFIX_MAGIC: [u8; 4] = *b"DRP1";
const CORRUPT: &[u8] = b"corrupt.wav\0";
const CORRUPT_SCRATCH: &[u8] = b"corrupt.tmp\0";
const CORRUPT_BODY: &[u8] = b"corrupt-existing-file";
const DONE: &[u8] = b"done.bin\0";

#[derive(Clone, Copy)]
struct PrefixMeta {
    segment: u32,
    header_offset: u64,
    verified_pcm_len: u64,
    sample_rate: u32,
    channels: u16,
}

impl PrefixMeta {
    fn encode(&self) -> [u8; 64] {
        let mut buf = [0u8; 64];
        buf[0..4].copy_from_slice(&PREFIX_MAGIC);
        buf[4..8].copy_from_slice(&self.segment.to_le_bytes());
        buf[8..16].copy_from_slice(&self.header_offset.to_le_bytes());
        buf[16..24].copy_from_slice(&self.verified_pcm_len.to_le_bytes());
        buf[24..28].copy_from_slice(&self.sample_rate.to_le_bytes());
        buf[28..30].copy_from_slice(&self.channels.to_le_bytes());
        buf[30..32].copy_from_slice(&0u16.to_le_bytes());
        let digest: [u8; 32] = Sha256::digest(&buf[0..32]).into();
        buf[32..64].copy_from_slice(&digest);
        buf
    }

    fn decode(buf: &[u8; 64]) -> Result<Self, ()> {
        if buf[0..4] != PREFIX_MAGIC { return Err(()); }
        let expected: [u8; 32] = Sha256::digest(&buf[0..32]).into();
        if buf[32..64] != expected { return Err(()); }
        let reserved = u16::from_le_bytes([buf[30], buf[31]]);
        if reserved != 0 { return Err(()); }
        let segment = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let header_offset = u64::from_le_bytes([
            buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15],
        ]);
        let verified_pcm_len = u64::from_le_bytes([
            buf[16], buf[17], buf[18], buf[19], buf[20], buf[21], buf[22], buf[23],
        ]);
        let sample_rate = u32::from_le_bytes([buf[24], buf[25], buf[26], buf[27]]);
        let channels = u16::from_le_bytes([buf[28], buf[29]]);
        if segment != 2 || sample_rate == 0 || channels == 0 || verified_pcm_len == 0 {
            return Err(());
        }
        Ok(Self { segment, header_offset, verified_pcm_len, sample_rate, channels })
    }
}

struct RecordSink {
    ctx: *const ContextV1,
    fs: *const CanopusFsObj,
    fd: i32,
}

impl RecordSink {
    fn write_all_fd(&mut self, mut bytes: &[u8]) -> Result<(), ()> {
        while !bytes.is_empty() {
            let n = self.append(bytes)?;
            if n == 0 || n > bytes.len() { return Err(()); }
            bytes = &bytes[n..];
        }
        Ok(())
    }

    fn simulate_crash_tail(&mut self, tail: &[u8]) -> Result<i64, ()> {
        if self.fd < 0 { return Err(()); }
        self.write_all_fd(tail)?;
        unsafe {
            let fs = &*self.fs;
            let len = (fs.size)(self.ctx, self.fd);
            if (fs.sync)(self.ctx, self.fd) != 0 { return Err(()); }
            let fd = core::mem::replace(&mut self.fd, -1);
            if (fs.close)(self.ctx, fd) != 0 { return Err(()); }
            Ok(len)
        }
    }
}

impl Drop for RecordSink {
    fn drop(&mut self) {
        if self.fd >= 0 { unsafe { ((*self.fs).close)(self.ctx, self.fd); } }
    }
}

impl Sink for RecordSink {
    type Error = ();

    fn available(&mut self) -> Result<Option<u64>, ()> {
        // Test budget only. Canopus FS v1 cannot report real free space.
        Ok(Some(DEFAULT_SEGMENT_BUDGET_BYTES))
    }

    fn begin(&mut self, segment: u32, _: u64) -> Result<(), ()> {
        if segment > 2 || self.fd >= 0 { return Err(()); }
        unsafe {
            let fs = &*self.fs;
            if (fs.exists)(self.ctx, TEMP.as_ptr().cast()) != 0 { return Err(()); }
            self.fd = (fs.open)(self.ctx, TEMP.as_ptr().cast(), FS_CREATE | FS_WRITE);
        }
        if self.fd < 0 { return Err(()); }
        self.write_all_fd(&[0; 44])
    }

    fn append(&mut self, bytes: &[u8]) -> Result<usize, ()> {
        let n = unsafe { ((*self.fs).write)(self.ctx, self.fd, bytes.as_ptr().cast(), bytes.len() as u32) };
        usize::try_from(n).map_err(|_| ())
    }

    fn seal(&mut self, segment: u32, _: u64, frames: u64) -> Result<(), ()> {
        if segment != 1 { return Err(()); }
        let header = pcm16_header(16_000, 1, frames).map_err(|_| ())?;
        let name = SEG1.as_ptr().cast();
        unsafe {
            let fs = &*self.fs;
            if (fs.seek)(self.ctx, self.fd, 0, FS_SEEK_SET) != 0 { return Err(()); }
            self.write_all_fd(&header)?;
            if (fs.size)(self.ctx, self.fd) != 44 + 2 * frames as i64 || (fs.sync)(self.ctx, self.fd) != 0 {
                return Err(());
            }
            let fd = core::mem::replace(&mut self.fd, -1);
            if (fs.close)(self.ctx, fd) != 0 || (fs.exists)(self.ctx, name) != 0
                || (fs.rename)(self.ctx, TEMP.as_ptr().cast(), name) != 0
            {
                return Err(());
            }
        }
        Ok(())
    }
}

struct CanopusRecoveryIo {
    ctx: *const ContextV1,
    fs: *const CanopusFsObj,
    source_path: &'static [u8],
    source_header_offset: u64,
    verified_pcm_len: u64,
    scratch_path: &'static [u8],
    dest_path: &'static [u8],
    source_fd: i32,
    scratch_fd: i32,
    scratch_read_fd: i32,
    scratch_written: u64,
    scratch_created: bool,
}

impl CanopusRecoveryIo {
    fn new(
        ctx: *const ContextV1,
        fs: *const CanopusFsObj,
        source_path: &'static [u8],
        source_header_offset: u64,
        verified_pcm_len: u64,
        scratch_path: &'static [u8],
        dest_path: &'static [u8],
    ) -> Self {
        Self {
            ctx,
            fs,
            source_path,
            source_header_offset,
            verified_pcm_len,
            scratch_path,
            dest_path,
            source_fd: -1,
            scratch_fd: -1,
            scratch_read_fd: -1,
            scratch_written: 0,
            scratch_created: false,
        }
    }

    fn ensure_source_open(&mut self) -> Result<i32, ()> {
        if self.source_fd < 0 {
            let fd = unsafe { ((*self.fs).open)(self.ctx, self.source_path.as_ptr().cast(), FS_READ) };
            if fd < 0 { return Err(()); }
            self.source_fd = fd;
        }
        Ok(self.source_fd)
    }
}

fn close_fd(ctx: *const ContextV1, fs: *const CanopusFsObj, fd: &mut i32) -> Result<(), ()> {
    if *fd >= 0 {
        let cur = core::mem::replace(fd, -1);
        if unsafe { ((*fs).close)(ctx, cur) } != 0 {
            return Err(());
        }
    }
    Ok(())
}

impl Drop for CanopusRecoveryIo {
    fn drop(&mut self) {
        let _ = close_fd(self.ctx, self.fs, &mut self.source_fd);
        let _ = close_fd(self.ctx, self.fs, &mut self.scratch_fd);
        let _ = close_fd(self.ctx, self.fs, &mut self.scratch_read_fd);
    }
}

impl RecoveryIo for CanopusRecoveryIo {
    type Error = ();

    fn source_len(&mut self) -> Result<u64, ()> {
        let required = self.source_header_offset.checked_add(self.verified_pcm_len).ok_or(())?;
        let required_i64 = i64::try_from(required).map_err(|_| ())?;
        let fd = self.ensure_source_open()?;
        let actual = unsafe { ((*self.fs).size)(self.ctx, fd) };
        if actual < required_i64 { return Err(()); }
        Ok(self.verified_pcm_len)
    }

    fn read_source(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, ()> {
        if offset > self.verified_pcm_len { return Err(()); }
        let remaining = (self.verified_pcm_len - offset).min(out.len() as u64) as usize;
        if remaining == 0 { return Ok(0); }
        let pos = self.source_header_offset.checked_add(offset).ok_or(())?;
        let pos_i64 = i64::try_from(pos).map_err(|_| ())?;
        let fd = self.ensure_source_open()?;
        unsafe {
            let fs = &*self.fs;
            if (fs.seek)(self.ctx, fd, pos_i64, FS_SEEK_SET) != pos_i64 {
                return Err(());
            }
            let n = (fs.read)(self.ctx, fd, out.as_mut_ptr().cast(), remaining as u32);
            usize::try_from(n).map_err(|_| ())
        }
    }

    fn published_digest(&mut self) -> Result<Option<(u64, [u8; 32])>, ()> {
        unsafe {
            let fs = &*self.fs;
            if (fs.exists)(self.ctx, self.dest_path.as_ptr().cast()) == 0 {
                return Ok(None);
            }
            let fd = (fs.open)(self.ctx, self.dest_path.as_ptr().cast(), FS_READ);
            if fd < 0 { return Err(()); }
            let mut buf = [0u8; 512];
            let mut hash = Sha256::new();
            let mut total = 0u64;
            loop {
                let n = (fs.read)(self.ctx, fd, buf.as_mut_ptr().cast(), buf.len() as u32);
                if n < 0 {
                    (fs.close)(self.ctx, fd);
                    return Err(());
                }
                if n == 0 { break; }
                let count = n as usize;
                hash.update(&buf[..count]);
                total += count as u64;
            }
            if (fs.close)(self.ctx, fd) != 0 { return Err(()); }
            Ok(Some((total, hash.finalize().into())))
        }
    }

    fn create_scratch(&mut self) -> Result<(), ()> {
        if self.scratch_fd >= 0 { return Err(()); }
        unsafe {
            let fs = &*self.fs;
            if (fs.exists)(self.ctx, self.scratch_path.as_ptr().cast()) != 0 { return Err(()); }
            let fd = (fs.open)(self.ctx, self.scratch_path.as_ptr().cast(), FS_CREATE | FS_WRITE);
            if fd < 0 { return Err(()); }
            self.scratch_fd = fd;
            self.scratch_written = 0;
            self.scratch_created = true;
        }
        Ok(())
    }

    fn write_scratch(&mut self, bytes: &[u8]) -> Result<usize, ()> {
        if self.scratch_fd < 0 { return Err(()); }
        let n = unsafe { ((*self.fs).write)(self.ctx, self.scratch_fd, bytes.as_ptr().cast(), bytes.len() as u32) };
        let written = usize::try_from(n).map_err(|_| ())?;
        self.scratch_written = self.scratch_written.checked_add(written as u64).ok_or(())?;
        Ok(written)
    }

    fn sync_scratch(&mut self) -> Result<(), ()> {
        if self.scratch_fd < 0 { return Err(()); }
        let expected_i64 = i64::try_from(self.scratch_written).map_err(|_| ())?;
        unsafe {
            let fs = &*self.fs;
            if (fs.size)(self.ctx, self.scratch_fd) != expected_i64 { return Err(()); }
            if (fs.sync)(self.ctx, self.scratch_fd) != 0 { return Err(()); }
        }
        close_fd(self.ctx, self.fs, &mut self.scratch_fd)
    }

    fn read_scratch(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, ()> {
        let pos_i64 = i64::try_from(offset).map_err(|_| ())?;
        unsafe {
            let fs = &*self.fs;
            if self.scratch_read_fd < 0 {
                let fd = (fs.open)(self.ctx, self.scratch_path.as_ptr().cast(), FS_READ);
                if fd < 0 { return Err(()); }
                let actual = (fs.size)(self.ctx, fd);
                let expected = i64::try_from(self.scratch_written).map_err(|_| ())?;
                if actual != expected {
                    (fs.close)(self.ctx, fd);
                    return Err(());
                }
                self.scratch_read_fd = fd;
            }
            if (fs.seek)(self.ctx, self.scratch_read_fd, pos_i64, FS_SEEK_SET) != pos_i64 {
                return Err(());
            }
            let n = (fs.read)(self.ctx, self.scratch_read_fd, out.as_mut_ptr().cast(), out.len() as u32);
            usize::try_from(n).map_err(|_| ())
        }
    }

    fn publish_scratch(&mut self) -> Result<(), ()> {
        close_fd(self.ctx, self.fs, &mut self.source_fd)?;
        close_fd(self.ctx, self.fs, &mut self.scratch_fd)?;
        close_fd(self.ctx, self.fs, &mut self.scratch_read_fd)?;
        unsafe {
            let fs = &*self.fs;
            if (fs.exists)(self.ctx, self.dest_path.as_ptr().cast()) != 0 { return Err(()); }
            if (fs.rename)(self.ctx, self.scratch_path.as_ptr().cast(), self.dest_path.as_ptr().cast()) != 0 {
                return Err(());
            }
        }
        Ok(())
    }
}

fn write_synced_file(ctx: *const ContextV1, fs: &CanopusFsObj, path: &[u8], data: &[u8]) -> Result<(), ()> {
    unsafe {
        if (fs.exists)(ctx, path.as_ptr().cast()) != 0 { return Err(()); }
        let fd = (fs.open)(ctx, path.as_ptr().cast(), FS_CREATE | FS_WRITE);
        if fd < 0 { return Err(()); }
        let mut rest = data;
        while !rest.is_empty() {
            let n = (fs.write)(ctx, fd, rest.as_ptr().cast(), rest.len() as u32);
            let Ok(count) = usize::try_from(n) else {
                (fs.close)(ctx, fd);
                return Err(());
            };
            if count == 0 || count > rest.len() {
                (fs.close)(ctx, fd);
                return Err(());
            }
            rest = &rest[count..];
        }
        let synced = (fs.sync)(ctx, fd);
        let closed = (fs.close)(ctx, fd);
        if synced != 0 || closed != 0 { return Err(()); }
    }
    Ok(())
}

fn write_atomic_file(
    ctx: *const ContextV1,
    fs: &CanopusFsObj,
    tmp: &[u8],
    dest: &[u8],
    data: &[u8],
) -> Result<(), ()> {
    unsafe {
        if (fs.exists)(ctx, dest.as_ptr().cast()) != 0 { return Err(()); }
    }
    write_synced_file(ctx, fs, tmp, data)?;
    unsafe {
        if (fs.exists)(ctx, dest.as_ptr().cast()) != 0
            || (fs.rename)(ctx, tmp.as_ptr().cast(), dest.as_ptr().cast()) != 0
        {
            return Err(());
        }
    }
    Ok(())
}

fn read_exact_file<const N: usize>(ctx: *const ContextV1, fs: &CanopusFsObj, path: &[u8]) -> Result<[u8; N], ()> {
    let mut buf = [0u8; N];
    unsafe {
        let fd = (fs.open)(ctx, path.as_ptr().cast(), FS_READ);
        if fd < 0 { return Err(()); }
        if (fs.size)(ctx, fd) != N as i64 {
            (fs.close)(ctx, fd);
            return Err(());
        }
        let mut offset = 0usize;
        while offset < N {
            let n = (fs.read)(ctx, fd, buf[offset..].as_mut_ptr().cast(), (N - offset) as u32);
            let Ok(count) = usize::try_from(n) else {
                (fs.close)(ctx, fd);
                return Err(());
            };
            if count == 0 || count > N - offset {
                (fs.close)(ctx, fd);
                return Err(());
            }
            offset += count;
        }
        if (fs.close)(ctx, fd) != 0 { return Err(()); }
    }
    Ok(buf)
}

enum Phase {
    Record(Recorder<RecordSink>),
    Recover,
    VerifyRepeatAndCorrupt(Recovered, PrefixMeta),
    Done,
}

struct Run {
    phase: Phase,
    timer: i32,
    samples: [u16; 512],
}

static mut RUN: Option<Run> = None;

unsafe extern "C" fn tick(ctx: *const ContextV1, id: i32, _: *mut c_void) {
    let slot = &mut *addr_of_mut!(RUN);
    let Some(run) = slot.as_mut() else { return };
    if run.timer != id { return; }
    let c = &*ctx.cast::<CanopusContext>();
    let (Some(fs), Some(time)) = (c.fs.as_ref(), c.time.as_ref()) else { return };

    let phase = core::mem::replace(&mut run.phase, Phase::Done);
    match phase {
        Phase::Record(mut recorder) => {
            let goal = (recorder.written_frames() + 4096).min(TOTAL_FRAMES);
            while recorder.written_frames() < goal {
                let first = recorder.written_frames();
                let n = (goal - first).min(run.samples.len() as u64) as usize;
                for (i, sample) in run.samples[..n].iter_mut().enumerate() {
                    *sample = (first + i as u64) as u16;
                }
                let bytes = core::slice::from_raw_parts(run.samples.as_ptr().cast(), n * 2);
                if recorder.accept(first, bytes).is_err() {
                    (time.timer_stop)(ctx, id);
                    return;
                }
            }
            if recorder.written_frames() < TOTAL_FRAMES {
                run.phase = Phase::Record(recorder);
                return;
            }
            // Boot 1 end: write 1 odd byte, sync/close open.tmp without sealing 2.wav,
            // durably publish prefix.bin, then stop and wait for reboot into Boot 2.
            let mut sink = recorder.into_inner();
            let verified_pcm_len = SEG2_FRAMES * 2 + 1;
            let expected_size = (44 + verified_pcm_len) as i64;
            let meta = PrefixMeta {
                segment: 2,
                header_offset: 44,
                verified_pcm_len,
                sample_rate: 16_000,
                channels: 1,
            };
            if sink.simulate_crash_tail(&[ODD_TAIL]) == Ok(expected_size)
                && write_atomic_file(ctx, fs, PREFIX_TMP, PREFIX, &meta.encode()).is_ok()
            {
                run.phase = Phase::Done;
            }
            (time.timer_stop)(ctx, id);
        }
        Phase::Recover => {
            let Ok(raw_meta) = read_exact_file::<64>(ctx, fs, PREFIX) else {
                (time.timer_stop)(ctx, id);
                return;
            };
            let Ok(meta) = PrefixMeta::decode(&raw_meta) else {
                (time.timer_stop)(ctx, id);
                return;
            };
            let mut io = CanopusRecoveryIo::new(
                ctx,
                c.fs,
                TEMP,
                meta.header_offset,
                meta.verified_pcm_len,
                SCRATCH2,
                SEG2,
            );
            match recover_pcm(&mut io, meta.sample_rate, meta.channels) {
                Ok(recovered)
                    if io.scratch_created
                        && recovered.frames == meta.verified_pcm_len / (u64::from(meta.channels) * 2)
                        && recovered.discarded_tail_bytes == meta.verified_pcm_len % (u64::from(meta.channels) * 2)
                        && (fs.exists)(ctx, SEG2.as_ptr().cast()) != 0
                        && (fs.exists)(ctx, SCRATCH2.as_ptr().cast()) == 0
                        && (fs.exists)(ctx, TEMP.as_ptr().cast()) != 0 =>
                {
                    run.phase = Phase::VerifyRepeatAndCorrupt(recovered, meta);
                }
                _ => {
                    (time.timer_stop)(ctx, id);
                }
            }
        }
        Phase::VerifyRepeatAndCorrupt(first, meta) => {
            let mut io_repeat = CanopusRecoveryIo::new(
                ctx,
                c.fs,
                TEMP,
                meta.header_offset,
                meta.verified_pcm_len,
                SCRATCH2,
                SEG2,
            );
            let repeat_ok = matches!(recover_pcm(&mut io_repeat, meta.sample_rate, meta.channels), Ok(r) if r == first)
                && !io_repeat.scratch_created;

            let corrupt_rejected = if write_synced_file(ctx, fs, CORRUPT, CORRUPT_BODY).is_ok() {
                let mut io_corrupt = CanopusRecoveryIo::new(
                    ctx,
                    c.fs,
                    TEMP,
                    meta.header_offset,
                    meta.verified_pcm_len,
                    CORRUPT_SCRATCH,
                    CORRUPT,
                );
                matches!(recover_pcm(&mut io_corrupt, meta.sample_rate, meta.channels), Err(RecoveryError::Verification))
                    && !io_corrupt.scratch_created
                    && (fs.exists)(ctx, CORRUPT_SCRATCH.as_ptr().cast()) == 0
            } else {
                false
            };

            let mut summary = [0u8; 48];
            summary[0..4].copy_from_slice(&(first.frames as u32).to_le_bytes());
            summary[4..8].copy_from_slice(&(first.discarded_tail_bytes as u32).to_le_bytes());
            summary[8..12].copy_from_slice(&(u32::from(repeat_ok)).to_le_bytes());
            summary[12..16].copy_from_slice(&(u32::from(corrupt_rejected)).to_le_bytes());
            summary[16..48].copy_from_slice(&first.sha256);
            let _ = write_synced_file(ctx, fs, DONE, &summary);
            (time.timer_stop)(ctx, id);
        }
        Phase::Done => {
            (time.timer_stop)(ctx, id);
        }
    }
}

extern "C" fn activate(ctx: *const ContextV1) -> i32 {
    unsafe {
        let slot = &mut *addr_of_mut!(RUN);
        if slot.is_some() || !services_has(ctx, SVC_TIME, 2) || !services_has(ctx, SVC_FS, 1) { return -1; }
        let c = &*ctx.cast::<CanopusContext>();
        let (Some(fs), Some(time)) = (c.fs.as_ref(), c.time.as_ref()) else { return -2 };

        let has = |p: &[u8]| (fs.exists)(ctx, p.as_ptr().cast()) != 0;
        let phase = if ![SEG1, SEG2, TEMP, SCRATCH2, PREFIX, PREFIX_TMP, CORRUPT, CORRUPT_SCRATCH, DONE]
            .into_iter()
            .any(has)
        {
            // Boot 1: clean private directory -> record 1.wav + unsealed open.tmp + prefix.bin.
            let sink = RecordSink { ctx, fs: c.fs, fd: -1 };
            let Ok(recorder) = Recorder::with_byte_budget(sink, DEFAULT_SEGMENT_BUDGET_BYTES, 2, 44, 0) else {
                return -4;
            };
            Phase::Record(recorder)
        } else if has(SEG1) && has(TEMP) && has(PREFIX)
            && ![SEG2, SCRATCH2, PREFIX_TMP, CORRUPT, CORRUPT_SCRATCH, DONE].into_iter().any(has)
        {
            // Boot 2: post-reboot recovery from persisted open.tmp + prefix.bin.
            Phase::Recover
        } else {
            return -3;
        };

        let timer = (time.timer_create)(ctx, 100, 1, tick, null_mut());
        if timer < 0 { return -5; }
        *slot = Some(Run { phase, timer, samples: [0; 512] });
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
    module_id: pack(b"recovery179"), module_version: pack(b"1.0.0"),
    build_id: pack(b"recovery179-1.0.0"), target_id: pack(env!("CANOPUS_TARGET_ID").as_bytes()),
    prepare: Some(canopus_mod_prepare), activate: Some(activate),
    deactivate: Some(canopus_mod_stop), stop: Some(canopus_mod_stop), query: Some(query),
    publish_native_app: None, publish_native_app_stage: None,
};
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! { loop {} }
