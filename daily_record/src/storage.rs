//! Persistent device storage: `SegmentIndex` (`idx_<seq>.bin`), `session.bin` checkpoints,
//! and startup crash recovery (`recover_pcm`) over Canopus FS v1.

extern crate alloc;
use alloc::vec::Vec;
use canopus_abi::*;
use daily_record_core::recovery::{recover_pcm, Recovered, RecoveryError, RecoveryIo};
use daily_record_core::segment_index::{
    self, Cursor, IndexError, IndexIo, SegmentRecord, REASON_INTERRUPTED,
};
use sha2::{Digest, Sha256};

use crate::capture_pipeline::format_segment_name;

pub const SESSION_FILE: &[u8] = b"session.bin\0";
pub const SESSION_TMP: &[u8] = b"session.tmp\0";
pub const OPEN_TMP: &[u8] = b"open.tmp\0";
pub const SEG_TIMES_FILE: &[u8] = b"seg_times.bin\0";
pub const SEG_TIMES_TMP: &[u8] = b"seg_times.tmp\0";
pub const ROTATE_TMP: &[u8] = b"rot.tmp\0";
const SESSION_MAGIC: [u8; 4] = *b"DRS1";
const FALLBACK_ARCHIVE_GAP_WINDOW: u32 = 64;

const DRI2_MAGIC: &[u8; 4] = b"DRI2";
const DRI2_KIND_SEGMENT: u8 = 1;
const DRI2_KIND_GAP: u8 = 2;
const DRI2_KIND_END: u8 = 3;
const DRI2_SEGMENT_SIZE: usize = 156;
// The original DRI2 bytes stay intact so every later chain digest remains valid.
// A local receipt travels with its index through rotation and reverse cleanup.
const RECEIPT_MAGIC: &[u8; 4] = b"DRR1";
const MARKED_SIZE: usize = DRI2_SEGMENT_SIZE + 4 + 32;

fn has_reclaim_receipt(raw: &[u8]) -> bool {
    raw.len() == MARKED_SIZE && raw[28] == DRI2_KIND_SEGMENT
        && &raw[DRI2_SEGMENT_SIZE..MARKED_SIZE - 32] == RECEIPT_MAGIC
        && raw[MARKED_SIZE - 32..] == Sha256::digest(&raw[..MARKED_SIZE - 32])[..]
}
const DRI2_GAP_SIZE: usize = 110;
const DRI2_END_SIZE: usize = 94;
const SEG_TIME_RECORD_SIZE: usize = 12;

/// Filesystem abstraction over `CanopusFsObj` so host tests exercise identical logic.
pub trait FsOps {
    fn exists(&self, path: &[u8]) -> bool;
    fn open(&self, path: &[u8], flags: u32) -> Result<i32, ()>;
    fn read(&self, fd: i32, out: &mut [u8]) -> Result<usize, ()>;
    fn write(&self, fd: i32, data: &[u8]) -> Result<usize, ()>;
    fn seek(&self, fd: i32, offset: u64) -> Result<u64, ()>;
    fn size(&self, fd: i32) -> Result<u64, ()>;
    fn sync(&self, fd: i32) -> Result<(), ()>;
    fn close(&self, fd: i32) -> Result<(), ()>;
    fn rename(&self, old: &[u8], new: &[u8]) -> Result<(), ()>;
    fn remove(&self, path: &[u8]) -> Result<(), ()>;
    fn has_index_after(&self, seq: u64) -> Result<bool, ()>;
    /// Only minimal backends without directory support may fall back to probing.
    fn probe_only(&self) -> bool { false }
    /// Visits each non-directory filename (without NUL terminator) in the module data directory.
    /// Return `false` from `visit` to stop early. Default returns `Err(())` for minimal test mocks.
    fn for_each_file(&self, _visit: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), ()> {
        Err(())
    }
}

/// Real Canopus FS v1 adapter.
pub struct CanopusFs {
    ctx: *const ContextV1,
    fs: *const CanopusFsObj,
}

impl CanopusFs {
    pub fn new(ctx: *const ContextV1, fs: *const CanopusFsObj) -> Self {
        Self { ctx, fs }
    }
}

impl FsOps for CanopusFs {
    fn exists(&self, path: &[u8]) -> bool {
        unsafe { ((*self.fs).exists)(self.ctx, path.as_ptr().cast()) != 0 }
    }

    fn open(&self, path: &[u8], flags: u32) -> Result<i32, ()> {
        let fd = unsafe { ((*self.fs).open)(self.ctx, path.as_ptr().cast(), flags) };
        if fd < 0 { Err(()) } else { Ok(fd) }
    }

    fn read(&self, fd: i32, out: &mut [u8]) -> Result<usize, ()> {
        let n = unsafe { ((*self.fs).read)(self.ctx, fd, out.as_mut_ptr().cast(), out.len() as u32) };
        usize::try_from(n).map_err(|_| ())
    }

    fn write(&self, fd: i32, data: &[u8]) -> Result<usize, ()> {
        let n = unsafe { ((*self.fs).write)(self.ctx, fd, data.as_ptr().cast(), data.len() as u32) };
        usize::try_from(n).map_err(|_| ())
    }

    fn seek(&self, fd: i32, offset: u64) -> Result<u64, ()> {
        let off = i64::try_from(offset).map_err(|_| ())?;
        let pos = unsafe { ((*self.fs).seek)(self.ctx, fd, off, FS_SEEK_SET) };
        u64::try_from(pos).map_err(|_| ())
    }

    fn size(&self, fd: i32) -> Result<u64, ()> {
        let sz = unsafe { ((*self.fs).size)(self.ctx, fd) };
        u64::try_from(sz).map_err(|_| ())
    }

    fn sync(&self, fd: i32) -> Result<(), ()> {
        if unsafe { ((*self.fs).sync)(self.ctx, fd) } == 0 { Ok(()) } else { Err(()) }
    }

    fn close(&self, fd: i32) -> Result<(), ()> {
        if unsafe { ((*self.fs).close)(self.ctx, fd) } == 0 { Ok(()) } else { Err(()) }
    }

    fn rename(&self, old: &[u8], new: &[u8]) -> Result<(), ()> {
        if unsafe { ((*self.fs).rename)(self.ctx, old.as_ptr().cast(), new.as_ptr().cast()) } == 0 {
            Ok(())
        } else {
            Err(())
        }
    }

    fn remove(&self, path: &[u8]) -> Result<(), ()> {
        if unsafe { ((*self.fs).remove)(self.ctx, path.as_ptr().cast()) } == 0 { Ok(()) } else { Err(()) }
    }

    fn has_index_after(&self, seq: u64) -> Result<bool, ()> {
        let dot: &[u8] = b".\0";
        unsafe {
            let fs = &*self.fs;
            let dir = (fs.opendir)(self.ctx, dot.as_ptr().cast());
            if dir.is_null() {
                return Err(());
            }
            let mut ent = CanopusFsDirent {
                name: [0u8; 64],
                is_dir: 0,
                _pad: [0u8; 3],
            };
            let mut found = false;
            loop {
                let rc = (fs.readdir)(self.ctx, dir, &mut ent);
                if rc < 0 {
                    let _ = (fs.closedir)(self.ctx, dir);
                    return Err(());
                }
                // Canopus FS v1 `readdir` returns 0 on entry, 1 (>0) on EOF, <0 on error.
                if rc > 0 {
                    break;
                }
                if ent.is_dir == 0 {
                    let end = ent.name.iter().position(|&b| b == 0).unwrap_or(ent.name.len());
                    if let Some(parsed) = parse_index_filename(&ent.name[..end]) {
                        if parsed > seq {
                            found = true;
                            break;
                        }
                    }
                }
            }
            if (fs.closedir)(self.ctx, dir) != 0 {
                return Err(());
            }
            Ok(found)
        }
    }

    fn for_each_file(&self, visit: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), ()> {
        let dot: &[u8] = b".\0";
        unsafe {
            let fs = &*self.fs;
            let dir = (fs.opendir)(self.ctx, dot.as_ptr().cast());
            if dir.is_null() {
                return Err(());
            }
            let mut ent = CanopusFsDirent {
                name: [0u8; 64],
                is_dir: 0,
                _pad: [0u8; 3],
            };
            loop {
                let rc = (fs.readdir)(self.ctx, dir, &mut ent);
                if rc < 0 {
                    let _ = (fs.closedir)(self.ctx, dir);
                    return Err(());
                }
                // Canopus FS v1 `readdir` returns 0 on entry, 1 (>0) on EOF, <0 on error.
                if rc > 0 {
                    break;
                }
                if ent.is_dir == 0 {
                    let end = ent.name.iter().position(|&b| b == 0).unwrap_or(ent.name.len());
                    if !visit(&ent.name[..end]) {
                        break;
                    }
                }
            }
            if (fs.closedir)(self.ctx, dir) != 0 {
                return Err(());
            }
            Ok(())
        }
    }
}

pub fn format_index_name(seq: u64, suffix: &[u8], out: &mut [u8; 32]) -> usize {
    let mut digits = [0u8; 20];
    let mut n = seq;
    let mut count = 0usize;
    if n == 0 {
        digits[0] = b'0';
        count = 1;
    } else {
        while n > 0 {
            digits[count] = b'0' + (n % 10) as u8;
            n /= 10;
            count += 1;
        }
    }
    let mut pos = 0usize;
    for &b in b"idx_" {
        out[pos] = b;
        pos += 1;
    }
    for i in (0..count).rev() {
        out[pos] = digits[i];
        pos += 1;
    }
    for &b in suffix {
        out[pos] = b;
        pos += 1;
    }
    out[pos] = 0;
    pos + 1
}

pub fn format_segment_tmp_name(segment: u32, out: &mut [u8; 24]) -> usize {
    let mut digits = [0u8; 10];
    let mut n = segment;
    let mut count = 0usize;
    if n == 0 {
        digits[0] = b'0';
        count = 1;
    } else {
        while n > 0 {
            digits[count] = b'0' + (n % 10) as u8;
            n /= 10;
            count += 1;
        }
    }
    let mut pos = 0usize;
    for i in (0..count).rev() {
        out[pos] = digits[i];
        pos += 1;
    }
    for &b in b".tmp\0" {
        out[pos] = b;
        pos += 1;
    }
    pos
}

pub fn parse_index_filename(name: &[u8]) -> Option<u64> {
    parse_pos_u64(name.strip_prefix(b"idx_")?.strip_suffix(b".bin")?)
}

fn push_u64_digits(mut n: u64, out: &mut [u8], mut pos: usize) -> usize {
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    if n == 0 {
        digits[0] = b'0';
        count = 1;
    } else {
        while n > 0 {
            digits[count] = b'0' + (n % 10) as u8;
            n /= 10;
            count += 1;
        }
    }
    for i in (0..count).rev() {
        out[pos] = digits[i];
        pos += 1;
    }
    pos
}

fn push_bytes(src: &[u8], out: &mut [u8], mut pos: usize) -> usize {
    for &b in src {
        out[pos] = b;
        pos += 1;
    }
    pos
}

/// Formats `a<slot>_<segment>.wav\0` into a fixed stack buffer.
pub fn format_archive_segment_name(slot: u32, segment: u32, out: &mut [u8; 32]) -> usize {
    let mut pos = push_bytes(b"a", out, 0);
    pos = push_u64_digits(u64::from(slot), out, pos);
    pos = push_bytes(b"_", out, pos);
    pos = push_u64_digits(u64::from(segment), out, pos);
    push_bytes(b".wav\0", out, pos)
}

/// Formats `a<slot>_idx_<seq><suffix>\0` into a fixed stack buffer.
pub fn format_archive_index_name(slot: u32, seq: u64, suffix: &[u8], out: &mut [u8; 48]) -> usize {
    let mut pos = push_bytes(b"a", out, 0);
    pos = push_u64_digits(u64::from(slot), out, pos);
    pos = push_bytes(b"_idx_", out, pos);
    pos = push_u64_digits(seq, out, pos);
    pos = push_bytes(suffix, out, pos);
    out[pos] = 0;
    pos + 1
}

/// Formats `a<slot>_times.bin\0` into a fixed stack buffer.
pub fn format_archive_times_name(slot: u32, out: &mut [u8; 32]) -> usize {
    let mut pos = push_bytes(b"a", out, 0);
    pos = push_u64_digits(u64::from(slot), out, pos);
    push_bytes(b"_times.bin\0", out, pos)
}

fn parse_pos_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || bytes[0] == b'0' {
        return None;
    }
    let mut val = 0u32;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    if val == 0 { None } else { Some(val) }
}

fn parse_pos_u64(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || bytes[0] == b'0' {
        return None;
    }
    let mut val = 0u64;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(u64::from(b - b'0'))?;
    }
    if val == 0 { None } else { Some(val) }
}

/// Parses active sealed segment filename `<seg>.wav` (`seg >= 1`).
pub fn parse_segment_filename(name: &[u8]) -> Option<u32> {
    let rest = name.strip_suffix(b".wav")?;
    parse_pos_u32(rest)
}

/// Parses archived sealed segment filename `a<slot>_<seg>.wav` (`slot >= 1`, `seg >= 1`).
pub fn parse_archive_segment_filename(name: &[u8]) -> Option<(u32, u32)> {
    let rest = name.strip_prefix(b"a")?.strip_suffix(b".wav")?;
    let sep = rest.iter().position(|&b| b == b'_')?;
    let slot = parse_pos_u32(&rest[..sep])?;
    let seg = parse_pos_u32(&rest[sep + 1..])?;
    Some((slot, seg))
}

/// Parses archived index filename `a<slot>_idx_<seq>.bin` (`slot >= 1`, `seq >= 1`).
pub fn parse_archive_index_filename(name: &[u8]) -> Option<(u32, u64)> {
    let rest = name.strip_prefix(b"a")?.strip_suffix(b".bin")?;
    let sep = rest.iter().position(|&b| b == b'_')?;
    let slot = parse_pos_u32(&rest[..sep])?;
    let seq_part = rest[sep + 1..].strip_prefix(b"idx_")?;
    let seq = parse_pos_u64(seq_part)?;
    Some((slot, seq))
}

/// Parses archived timestamps filename `a<slot>_times.bin` (`slot >= 1`).
pub fn parse_archive_times_filename(name: &[u8]) -> Option<u32> {
    let rest = name.strip_prefix(b"a")?.strip_suffix(b"_times.bin")?;
    parse_pos_u32(rest)
}

fn parse_index_tmp_filename(name: &[u8]) -> Option<u64> {
    let rest = name.strip_prefix(b"idx_")?.strip_suffix(b".tmp")?;
    parse_pos_u64(rest)
}

fn parse_segment_tmp_filename(name: &[u8]) -> Option<u32> {
    let rest = name.strip_suffix(b".tmp")?;
    parse_pos_u32(rest)
}

/// 80-byte durable session checkpoint metadata (`session.bin`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionMeta {
    pub session_id: [u8; 16],
    pub active_segment: u32,
    pub first_frame: u64,
    pub verified_pcm_len: u64,
    pub sample_rate: u32,
    pub channels: u16,
}

impl SessionMeta {
    pub fn encode(&self) -> [u8; 80] {
        let mut buf = [0u8; 80];
        buf[0..4].copy_from_slice(&SESSION_MAGIC);
        buf[4..20].copy_from_slice(&self.session_id);
        buf[20..24].copy_from_slice(&self.active_segment.to_le_bytes());
        buf[24..32].copy_from_slice(&self.first_frame.to_le_bytes());
        buf[32..40].copy_from_slice(&self.verified_pcm_len.to_le_bytes());
        buf[40..44].copy_from_slice(&self.sample_rate.to_le_bytes());
        buf[44..46].copy_from_slice(&self.channels.to_le_bytes());
        // buf[46..48] = 0 reserved
        let digest: [u8; 32] = Sha256::digest(&buf[0..48]).into();
        buf[48..80].copy_from_slice(&digest);
        buf
    }

    pub fn decode(buf: &[u8; 80]) -> Result<Self, ()> {
        if buf[0..4] != SESSION_MAGIC {
            return Err(());
        }
        let expected: [u8; 32] = Sha256::digest(&buf[0..48]).into();
        if buf[48..80] != expected {
            return Err(());
        }
        if buf[46] != 0 || buf[47] != 0 {
            return Err(());
        }
        let mut session_id = [0u8; 16];
        session_id.copy_from_slice(&buf[4..20]);
        let active_segment = u32::from_le_bytes(buf[20..24].try_into().unwrap());
        let first_frame = u64::from_le_bytes(buf[24..32].try_into().unwrap());
        let verified_pcm_len = u64::from_le_bytes(buf[32..40].try_into().unwrap());
        let sample_rate = u32::from_le_bytes(buf[40..44].try_into().unwrap());
        let channels = u16::from_le_bytes(buf[44..46].try_into().unwrap());
        if active_segment == 0
            || !matches!(sample_rate, 8_000 | 16_000)
            || channels != crate::mic::CHANNELS
            || verified_pcm_len > daily_record_core::recording::DEFAULT_SEGMENT_BUDGET_BYTES - 44 {
            return Err(());
        }
        Ok(Self {
            session_id,
            active_segment,
            first_frame,
            verified_pcm_len,
            sample_rate,
            channels,
        })
    }
}

pub fn write_all_fd<F: FsOps>(fs: &F, fd: i32, mut data: &[u8]) -> Result<(), ()> {
    while !data.is_empty() {
        let n = fs.write(fd, data)?;
        if n == 0 || n > data.len() {
            return Err(());
        }
        data = &data[n..];
    }
    Ok(())
}

pub fn write_atomic_replace<F: FsOps>(fs: &F, tmp: &[u8], dest: &[u8], data: &[u8]) -> Result<(), ()> {
    if fs.exists(tmp) {
        let _ = fs.remove(tmp);
    }
    let fd = fs.open(tmp, FS_CREATE | FS_WRITE | FS_TRUNC)?;
    if write_all_fd(fs, fd, data).is_err() || fs.sync(fd).is_err() {
        let _ = fs.close(fd);
        return Err(());
    }
    fs.close(fd)?;
    fs.rename(tmp, dest)
}

pub fn read_exact_file<F: FsOps, const N: usize>(fs: &F, path: &[u8]) -> Result<[u8; N], ()> {
    read_fixed_file(fs, path)?.ok_or(())
}

// A wrong-sized record is structurally invalid. I/O errors must remain retryable.
fn read_fixed_file<F: FsOps, const N: usize>(fs: &F, path: &[u8]) -> Result<Option<[u8; N]>, ()> {
    let fd = fs.open(path, FS_READ)?;
    let Ok(sz) = fs.size(fd) else {
        let _ = fs.close(fd);
        return Err(());
    };
    if sz != N as u64 {
        fs.close(fd)?;
        return Ok(None);
    }
    let mut buf = [0u8; N];
    let mut off = 0usize;
    while off < N {
        let Ok(n) = fs.read(fd, &mut buf[off..]) else {
            let _ = fs.close(fd);
            return Err(());
        };
        if n == 0 || n > N - off {
            let _ = fs.close(fd);
            return Err(());
        }
        off += n;
    }
    fs.close(fd)?;
    Ok(Some(buf))
}

fn file_size<F: FsOps>(fs: &F, path: &[u8]) -> Result<u64, ()> {
    let fd = fs.open(path, FS_READ)?;
    let size = fs.size(fd);
    fs.close(fd)?;
    size
}

pub fn hash_file<F: FsOps>(fs: &F, path: &[u8]) -> Result<Option<(u64, [u8; 32])>, ()> {
    if !fs.exists(path) {
        return Ok(None);
    }
    let fd = fs.open(path, FS_READ)?;
    let mut buf = [0u8; 512];
    let mut hash = Sha256::new();
    let mut total = 0u64;
    loop {
        let Ok(n) = fs.read(fd, &mut buf) else {
            let _ = fs.close(fd);
            return Err(());
        };
        if n == 0 {
            break;
        }
        if n > buf.len() {
            let _ = fs.close(fd);
            return Err(());
        }
        hash.update(&buf[..n]);
        total += n as u64;
    }
    fs.close(fd)?;
    Ok(Some((total, hash.finalize().into())))
}

/// `IndexIo` implementation over `FsOps`.
pub struct FsIndexIo<'a, F: FsOps> {
    fs: &'a F,
}

impl<'a, F: FsOps> FsIndexIo<'a, F> {
    pub fn new(fs: &'a F) -> Self {
        Self { fs }
    }
}

impl<'a, F: FsOps> IndexIo for FsIndexIo<'a, F> {
    type Error = ();

    fn read(&mut self, sequence: u64) -> Result<Option<Vec<u8>>, ()> {
        let mut path = [0u8; 32];
        let n = format_index_name(sequence, b".bin", &mut path);
        if !self.fs.exists(&path[..n]) {
            return Ok(None);
        }
        let fd = self.fs.open(&path[..n], FS_READ)?;
        let Ok(sz) = self.fs.size(fd) else {
            let _ = self.fs.close(fd);
            return Err(());
        };
        if sz > 512 {
            self.fs.close(fd)?;
            // An impossible record length is structural corruption. Let the
            // decoder reject it without allocating a buffer of untrusted size.
            return Ok(Some(Vec::new()));
        }
        let len = sz as usize;
        let mut out = alloc::vec![0u8; len];
        let mut off = 0usize;
        while off < len {
            let Ok(r) = self.fs.read(fd, &mut out[off..]) else {
                let _ = self.fs.close(fd);
                return Err(());
            };
            if r == 0 || r > len - off {
                let _ = self.fs.close(fd);
                return Err(());
            }
            off += r;
        }
        self.fs.close(fd)?;
        Ok(Some(out))
    }

    fn has_after(&mut self, sequence: u64) -> Result<bool, ()> {
        self.fs.has_index_after(sequence)
    }

    fn publish_new(&mut self, sequence: u64, bytes: &[u8]) -> Result<(), ()> {
        let mut tmp = [0u8; 32];
        let tmp_len = format_index_name(sequence, b".tmp", &mut tmp);
        let mut dst = [0u8; 32];
        let dst_len = format_index_name(sequence, b".bin", &mut dst);
        if self.fs.exists(&dst[..dst_len]) || self.fs.exists(&tmp[..tmp_len]) {
            return Err(());
        }
        let fd = self.fs.open(&tmp[..tmp_len], FS_CREATE | FS_WRITE)?;
        if write_all_fd(self.fs, fd, bytes).is_err() || self.fs.sync(fd).is_err() {
            let _ = self.fs.close(fd);
            return Err(());
        }
        self.fs.close(fd)?;
        if self.fs.exists(&dst[..dst_len]) {
            return Err(());
        }
        self.fs.rename(&tmp[..tmp_len], &dst[..dst_len])
    }

    fn segment(&mut self, sequence: u64) -> Result<Option<(u64, [u8; 32])>, ()> {
        let Ok(seg32) = u32::try_from(sequence) else {
            return Err(());
        };
        let mut path = [0u8; 24];
        let n = format_segment_name(seg32, &mut path);
        hash_file(self.fs, &path[..n])
    }
}

/// `RecoveryIo` implementation over `FsOps` for `open.tmp` -> `<seg>.tmp` -> `<seg>.wav`.
pub struct FsRecoveryIo<'a, F: FsOps> {
    fs: &'a F,
    source_header_offset: u64,
    verified_pcm_len: u64,
    scratch_path: [u8; 24],
    scratch_len: usize,
    dest_path: [u8; 24],
    dest_len: usize,
    source_fd: i32,
    scratch_fd: i32,
    scratch_read_fd: i32,
    scratch_written: u64,
}

impl<'a, F: FsOps> FsRecoveryIo<'a, F> {
    pub fn new(fs: &'a F, segment: u32, source_header_offset: u64, verified_pcm_len: u64) -> Self {
        let mut scratch_path = [0u8; 24];
        let scratch_len = format_segment_tmp_name(segment, &mut scratch_path);
        let mut dest_path = [0u8; 24];
        let dest_len = format_segment_name(segment, &mut dest_path);
        Self {
            fs,
            source_header_offset,
            verified_pcm_len,
            scratch_path,
            scratch_len,
            dest_path,
            dest_len,
            source_fd: -1,
            scratch_fd: -1,
            scratch_read_fd: -1,
            scratch_written: 0,
        }
    }

    fn ensure_source_open(&mut self) -> Result<i32, ()> {
        if self.source_fd < 0 {
            self.source_fd = self.fs.open(OPEN_TMP, FS_READ)?;
        }
        Ok(self.source_fd)
    }

    fn close_fd(fs: &F, fd: &mut i32) -> Result<(), ()> {
        if *fd >= 0 {
            let cur = core::mem::replace(fd, -1);
            fs.close(cur)?;
        }
        Ok(())
    }
}

impl<'a, F: FsOps> Drop for FsRecoveryIo<'a, F> {
    fn drop(&mut self) {
        let _ = Self::close_fd(self.fs, &mut self.source_fd);
        let _ = Self::close_fd(self.fs, &mut self.scratch_fd);
        let _ = Self::close_fd(self.fs, &mut self.scratch_read_fd);
    }
}

impl<'a, F: FsOps> RecoveryIo for FsRecoveryIo<'a, F> {
    type Error = ();

    fn source_len(&mut self) -> Result<u64, ()> {
        let required = self
            .source_header_offset
            .checked_add(self.verified_pcm_len)
            .ok_or(())?;
        let fd = self.ensure_source_open()?;
        let actual = self.fs.size(fd)?;
        if actual < required {
            return Err(());
        }
        Ok(self.verified_pcm_len)
    }

    fn read_source(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, ()> {
        if offset > self.verified_pcm_len {
            return Err(());
        }
        let remaining = (self.verified_pcm_len - offset).min(out.len() as u64) as usize;
        if remaining == 0 {
            return Ok(0);
        }
        let pos = self.source_header_offset.checked_add(offset).ok_or(())?;
        let fd = self.ensure_source_open()?;
        if self.fs.seek(fd, pos)? != pos {
            return Err(());
        }
        self.fs.read(fd, &mut out[..remaining])
    }

    fn published_digest(&mut self) -> Result<Option<(u64, [u8; 32])>, ()> {
        hash_file(self.fs, &self.dest_path[..self.dest_len])
    }

    fn create_scratch(&mut self) -> Result<(), ()> {
        if self.scratch_fd >= 0 {
            return Err(());
        }
        let scratch = &self.scratch_path[..self.scratch_len];
        if self.fs.exists(scratch) {
            return Err(());
        }
        self.scratch_fd = self.fs.open(scratch, FS_CREATE | FS_WRITE)?;
        self.scratch_written = 0;
        Ok(())
    }

    fn write_scratch(&mut self, bytes: &[u8]) -> Result<usize, ()> {
        if self.scratch_fd < 0 {
            return Err(());
        }
        let n = self.fs.write(self.scratch_fd, bytes)?;
        self.scratch_written = self.scratch_written.checked_add(n as u64).ok_or(())?;
        Ok(n)
    }

    fn sync_scratch(&mut self) -> Result<(), ()> {
        if self.scratch_fd < 0 {
            return Err(());
        }
        if self.fs.size(self.scratch_fd)? != self.scratch_written {
            return Err(());
        }
        self.fs.sync(self.scratch_fd)?;
        Self::close_fd(self.fs, &mut self.scratch_fd)
    }

    fn read_scratch(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, ()> {
        if self.scratch_read_fd < 0 {
            let scratch = &self.scratch_path[..self.scratch_len];
            let fd = self.fs.open(scratch, FS_READ)?;
            if self.fs.size(fd) != Ok(self.scratch_written) {
                let _ = self.fs.close(fd);
                return Err(());
            }
            self.scratch_read_fd = fd;
        }
        if self.fs.seek(self.scratch_read_fd, offset)? != offset {
            return Err(());
        }
        self.fs.read(self.scratch_read_fd, out)
    }

    fn publish_scratch(&mut self) -> Result<(), ()> {
        Self::close_fd(self.fs, &mut self.source_fd)?;
        Self::close_fd(self.fs, &mut self.scratch_fd)?;
        Self::close_fd(self.fs, &mut self.scratch_read_fd)?;
        let scratch = &self.scratch_path[..self.scratch_len];
        let dest = &self.dest_path[..self.dest_len];
        if self.fs.exists(dest) {
            return Err(());
        }
        self.fs.rename(scratch, dest)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupRecovery {
    Clean,
    Recovered {
        segment: u32,
        frames: u64,
        discarded_tail_bytes: u64,
    },
    ClosedWithoutOpenTail,
}

#[derive(Debug, PartialEq, Eq)]
pub enum StorageError {
    MetaCorrupt,
    Index(IndexError),
    Recovery(RecoveryError),
    Io,
}

/// `IndexIo` wrapper used only while scanning an active session during startup recovery.
/// Verifies every existing `.wav` file against its index SHA-256, while allowing earlier
/// segments whose `.wav` was already deleted by `auto_reclaim` to advance the hash chain.
struct ReclaimedAwareIndexIo<'a, F: FsOps> {
    fs: &'a F,
    last_segment_meta: Option<(u64, [u8; 32])>,
}

impl<'a, F: FsOps> ReclaimedAwareIndexIo<'a, F> {
    fn new(fs: &'a F) -> Self {
        Self {
            fs,
            last_segment_meta: None,
        }
    }
}

impl<'a, F: FsOps> IndexIo for ReclaimedAwareIndexIo<'a, F> {
    type Error = ();

    fn read(&mut self, sequence: u64) -> Result<Option<Vec<u8>>, ()> {
        let mut inner = FsIndexIo::new(self.fs);
        let mut res = inner.read(sequence)?;
        self.last_segment_meta = match res.as_mut() {
            Some(bytes) if has_reclaim_receipt(bytes) => {
                bytes.truncate(DRI2_SEGMENT_SIZE);
                let mut len_b = [0u8; 8];
                len_b.copy_from_slice(&bytes[51..59]);
                let mut sha = [0u8; 32];
                sha.copy_from_slice(&bytes[59..91]);
                Some((u64::from_le_bytes(len_b), sha))
            }
            _ => None,
        };
        Ok(res)
    }

    fn has_after(&mut self, sequence: u64) -> Result<bool, ()> {
        self.fs.has_index_after(sequence)
    }

    fn publish_new(&mut self, sequence: u64, bytes: &[u8]) -> Result<(), ()> {
        FsIndexIo::new(self.fs).publish_new(sequence, bytes)
    }

    fn segment(&mut self, sequence: u64) -> Result<Option<(u64, [u8; 32])>, ()> {
        let Ok(seg32) = u32::try_from(sequence) else {
            return Err(());
        };
        let mut path = [0u8; 24];
        let n = format_segment_name(seg32, &mut path);
        match hash_file(self.fs, &path[..n])? {
            Some(found) => Ok(Some(found)),
            None => Ok(self.last_segment_meta),
        }
    }
}

// Keep unidentifiable audio out of the active namespace without destroying it.
fn quarantine_file<F: FsOps>(fs: &F, path: &[u8], suffix: &[u8]) -> Result<(), StorageError> {
    if !fs.exists(path) { return Ok(()); }
    let mut dest = [0u8; 24];
    for slot in 1..=64 {
        let pos = push_u64_digits(slot, &mut dest, 0);
        let n = push_bytes(suffix, &mut dest, pos);
        if !fs.exists(&dest[..n]) {
            return fs.rename(path, &dest[..n]).map_err(|_| StorageError::Io);
        }
    }
    Err(StorageError::Io)
}

fn quarantine_corrupt_session<F: FsOps>(fs: &F, audio: &[u8]) -> Result<(), StorageError> {
    // Move the checkpoint last. A stale session.tmp must not become active
    // after the next boot and reintroduce the same failed recovery.
    quarantine_file(fs, SESSION_TMP, b".bad\0")?;
    quarantine_file(fs, audio, b".pcm\0")?;
    quarantine_file(fs, SESSION_FILE, b".bad\0")
}

fn quarantine_tail<F: FsOps>(fs: &F) -> Result<(), StorageError> {
    quarantine_file(fs, OPEN_TMP, b".pcm\0")?;
    if fs.exists(SESSION_FILE) { fs.remove(SESSION_FILE).map_err(|_| StorageError::Io)?; }
    Ok(())
}

// The recorder syncs and closes a complete WAV before it renames open.tmp.
// A power cut may leave that rename as the last successful operation.
fn recover_renamed_wav<F: FsOps>(fs: &F, meta: &SessionMeta, cursor: &mut Cursor) -> Result<StartupRecovery, StorageError> {
    let mut path = [0u8; 24];
    let n = format_segment_name(meta.active_segment, &mut path);
    let path = &path[..n];
    if !fs.exists(path) {
        if meta.verified_pcm_len == 0 { return Ok(StartupRecovery::ClosedWithoutOpenTail); }
        // Neither possible location contains the checkpointed audio. Keep the
        // expected length and session identity for diagnosis and manual recovery.
        quarantine_corrupt_session(fs, OPEN_TMP)?;
        return Err(StorageError::Recovery(RecoveryError::Verification));
    }
    let fd = fs.open(path, FS_READ).map_err(|_| StorageError::Io)?;
    let mut header = [0; 44];
    let read = (|| {
        let size = fs.size(fd)?;
        if size < header.len() as u64 { return Ok(size); }
        let mut offset = 0;
        while offset < header.len() {
            let got = fs.read(fd, &mut header[offset..])?;
            if got == 0 || got > header.len() - offset { return Err(()); }
            offset += got;
        }
        Ok(size)
    })();
    fs.close(fd).map_err(|_| StorageError::Io)?;
    let size = read.map_err(|_| StorageError::Io)?;
    let fmt_tag = u16::from_le_bytes([header[20], header[21]]);
    let pcm = size.saturating_sub(44);
    let (frames, valid) = if fmt_tag == crate::adpcm2::WAV_FORMAT_ADPCM2 {
        let block = crate::adpcm2::BLOCK_BYTES as u64;
        let blocks = pcm / block;
        let frames = blocks.saturating_mul(crate::adpcm2::BLOCK_SAMPLES as u64);
        let ok = blocks > 0
            && pcm % block == 0
            && pcm >= meta.verified_pcm_len
            && size <= daily_record_core::recording::DEFAULT_SEGMENT_BUDGET_BYTES
            && matches!(meta.sample_rate, 8_000 | 16_000)
            && u32::try_from(pcm)
                .map(|n| crate::adpcm2::adpcm2_wav_header_with_rate(meta.sample_rate, n))
                .ok()
                == Some(header);
        (frames, ok)
    } else {
        let frame_bytes = 2 * u64::from(meta.channels);
        let frames = pcm / frame_bytes;
        let ok = frames > 0
            && pcm % frame_bytes == 0
            && pcm >= meta.verified_pcm_len
            && size <= daily_record_core::recording::DEFAULT_SEGMENT_BUDGET_BYTES
            && daily_record_core::recovery::pcm16_header(meta.sample_rate, meta.channels, frames) == Ok(header);
        (frames, ok)
    };
    if !valid {
        quarantine_corrupt_session(fs, path)?;
        return Err(StorageError::Recovery(RecoveryError::Verification));
    }
    record_sealed_segment(fs, cursor, meta.active_segment, meta.first_frame, frames, meta.sample_rate, meta.channels, REASON_INTERRUPTED)?;
    Ok(StartupRecovery::Recovered { segment: meta.active_segment, frames, discarded_tail_bytes: 0 })
}

/// Runs on module `activate`: if a prior session left `session.bin` (and optional `open.tmp`),
/// recovers any verified PCM prefix into `<active_segment>.wav`, commits it to `SegmentIndex`,
/// appends `End { REASON_INTERRUPTED }`, and cleans up `open.tmp` + `session.bin`.
///
/// Anti-brick resilience: never panics on truncated/garbage `session.bin`, corrupted `idx_*.bin`,
/// or stale/truncated `open.tmp`; quarantines/removes broken transient files before returning error.
pub fn recover_pending_session<F: FsOps>(fs: &F) -> Result<StartupRecovery, StorageError> {
    // Finish any interrupted session rotation before checking active session state.
    finish_pending_rotation(fs)?;
    if fs.exists(SEG_TIMES_TMP) {
        let _ = fs.remove(SEG_TIMES_TMP);
    }

    if !fs.exists(SESSION_FILE) {
        if fs.exists(SESSION_TMP) && read_fixed_file::<F, 80>(fs, SESSION_TMP)
            .map_err(|_| StorageError::Io)?.and_then(|raw| SessionMeta::decode(&raw).ok()).is_some() {
            fs.rename(SESSION_TMP, SESSION_FILE).map_err(|_| StorageError::Io)?;
        } else {
            quarantine_tail(fs)?;
            if fs.exists(SESSION_TMP) { fs.remove(SESSION_TMP).map_err(|_| StorageError::Io)?; }
            return Ok(StartupRecovery::Clean);
        }
    }
    let Some(meta) = read_fixed_file::<F, 80>(fs, SESSION_FILE).map_err(|_| StorageError::Io)?
        .and_then(|raw| SessionMeta::decode(&raw).ok()) else {
        quarantine_tail(fs)?;
        return Err(StorageError::MetaCorrupt);
    };

    let mut scan_io = ReclaimedAwareIndexIo::new(fs);
    let mut cursor = match segment_index::scan(&mut scan_io, meta.session_id, |_, _| {}) {
        Ok(c) => c,
        Err(err) => {
            if err != IndexError::Storage { quarantine_corrupt_session(fs, OPEN_TMP)?; }
            return Err(StorageError::Index(err));
        }
    };

    // Remove any leftover scratch file from a previously interrupted recovery or index publish.
    let mut scratch_path = [0u8; 24];
    let scratch_len = format_segment_tmp_name(meta.active_segment, &mut scratch_path);
    if fs.exists(&scratch_path[..scratch_len]) {
        let _ = fs.remove(&scratch_path[..scratch_len]);
    }
    for offset in 0..=1u64 {
        if let Some(seq) = cursor.next_sequence().checked_add(offset) {
            let mut idx_tmp = [0u8; 32];
            let n = format_index_name(seq, b".tmp", &mut idx_tmp);
            if fs.exists(&idx_tmp[..n]) {
                let _ = fs.remove(&idx_tmp[..n]);
            }
        }
    }

    // If the session index already has an End record (e.g. crash between append_end and
    // removing session.bin), never write a new segment past End; just remove transient files.
    if cursor.end_reason().is_some() {
        // End proves the indexed session closed, not that an unrelated open
        // tail is disposable. Preserve it outside the recording namespace.
        quarantine_tail(fs)?;
        if fs.exists(SESSION_TMP) {
            let _ = fs.remove(SESSION_TMP);
        }
        return Ok(StartupRecovery::ClosedWithoutOpenTail);
    }

    let mut write_io = FsIndexIo::new(fs);
    let frame_bytes = u64::from(meta.channels) * 2;
    let outcome = if cursor.segment_count() >= u64::from(meta.active_segment) {
        // The segment index is already durable. Never republish a reclaimed WAV.
        StartupRecovery::ClosedWithoutOpenTail
    } else if cursor.segment_count() + 1 != u64::from(meta.active_segment) || cursor.frame_position() != meta.first_frame {
        quarantine_tail(fs)?;
        return Err(StorageError::MetaCorrupt);
    } else if !fs.exists(OPEN_TMP) {
        recover_renamed_wav(fs, &meta, &mut cursor)?
    } else if is_adpcm2_open_tmp(fs) && meta.verified_pcm_len >= crate::adpcm2::BLOCK_BYTES as u64 {
        recover_adpcm2_open_tmp(fs, &meta, &mut write_io, &mut cursor)?
    } else if meta.verified_pcm_len >= frame_bytes {
        if file_size(fs, OPEN_TMP).map_err(|_| StorageError::Io)? < meta.verified_pcm_len.saturating_add(44) {
            quarantine_tail(fs)?;
            return Err(StorageError::Recovery(RecoveryError::Verification));
        }
        let mut rec_io = FsRecoveryIo::new(fs, meta.active_segment, 44, meta.verified_pcm_len);
        let recovered = recover_pcm(&mut rec_io, meta.sample_rate, meta.channels);
        // Before any scratch writes, verification can fail only on a conflicting
        // published WAV. Keep it separately and retry the checkpoint on Record.
        // A read error or bad scratch readback must leave the destination alone.
        if recovered == Err(RecoveryError::Verification) && rec_io.scratch_written == 0 {
            quarantine_file(fs, &rec_io.dest_path[..rec_io.dest_len], b".pcm\0")?;
        }
        drop(rec_io);
        let Recovered {
            frames,
            discarded_tail_bytes,
            sha256,
        } = recovered.map_err(StorageError::Recovery)?;
        let record = SegmentRecord {
            first_frame: meta.first_frame,
            frames,
            sample_rate: meta.sample_rate,
            channels: meta.channels,
            bytes: 44 + frames * frame_bytes,
            sha256,
            reason: REASON_INTERRUPTED,
        };
        segment_index::append_segment(&mut write_io, &mut cursor, &record).map_err(StorageError::Index)?;
        StartupRecovery::Recovered {
            segment: meta.active_segment,
            frames,
            discarded_tail_bytes,
        }
    } else {
        StartupRecovery::ClosedWithoutOpenTail
    };

    segment_index::append_end(&mut write_io, &mut cursor, REASON_INTERRUPTED).map_err(StorageError::Index)?;
    if fs.exists(OPEN_TMP) {
        // A checkpoint only proves the prefix. Preserve any additional bytes
        // separately, including audio captured before the first checkpoint.
        let bytes = file_size(fs, OPEN_TMP).map_err(|_| StorageError::Io)?;
        if bytes > 44 + meta.verified_pcm_len || (bytes > 44 && matches!(outcome, StartupRecovery::ClosedWithoutOpenTail)) {
            quarantine_tail(fs)?;
        } else {
            fs.remove(OPEN_TMP).map_err(|_| StorageError::Io)?;
        }
    }
    if fs.exists(SESSION_TMP) {
        let _ = fs.remove(SESSION_TMP);
    }
    if fs.exists(SESSION_FILE) { fs.remove(SESSION_FILE).map_err(|_| StorageError::Io)?; }
    Ok(outcome)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SegmentItem {
    pub archive_slot: u32,
    pub index_seq: u64,
    pub seg_ordinal: u32,
    pub session: [u8; 16],
    pub sha256: [u8; 32],
    pub start_ms: u64,
    pub duration_ms: u64,
    pub bytes: u64,
}

impl SegmentItem {
    pub const fn empty() -> Self {
        Self {
            archive_slot: 0,
            index_seq: 0,
            seg_ordinal: 0,
            session: [0; 16],
            sha256: [0; 32],
            start_ms: 0,
            duration_ms: 0,
            bytes: 0,
        }
    }
}

/// Lists sealed `.wav` segments (oldest archive slot first, then active session)
/// up to `out.len()`. Uses bounded stack buffers with zero dynamic growth.
pub fn list_sealed_segments<F: FsOps>(fs: &F, out: &mut [SegmentItem]) -> usize {
    if out.is_empty() {
        return 0;
    }
    let mut count = 0usize;
    let mut slot = 0u32;
    while let Ok(Some(next)) = try_next_archive_slot_after(fs, slot) {
        slot = next;
        let cur_slot = next;
        let slot_start = count;
        let _ = scan_session_records(fs, cur_slot, false, |session, index_seq, ordinal, rec| {
            if count >= out.len() {
                return false;
            }
            let Ok(seg_ordinal) = u32::try_from(ordinal) else {
                return true;
            };
            let rate = u64::from(rec.sample_rate.max(1));
            out[count] = SegmentItem {
                archive_slot: cur_slot,
                index_seq,
                seg_ordinal,
                session,
                sha256: rec.sha256,
                start_ms: 0,
                duration_ms: rec.frames.saturating_mul(1000) / rate,
                bytes: rec.bytes,
            };
            count += 1;
            count < out.len()
        });
        if count > slot_start {
            let mut targets = [(0u64, 0u64); 16];
            let batch = (count - slot_start).min(targets.len());
            for i in 0..batch {
                targets[i].0 = u64::from(out[slot_start + i].seg_ordinal);
            }
            if load_segment_times(fs, cur_slot, &mut targets[..batch]).is_ok() {
                for i in 0..batch {
                    out[slot_start + i].start_ms = targets[i].1;
                }
            }
        }
        if count >= out.len() {
            return count;
        }
    }
    let slot_start = count;
    let _ = scan_session_records(fs, 0, false, |session, index_seq, ordinal, rec| {
        if count >= out.len() {
            return false;
        }
        let Ok(seg_ordinal) = u32::try_from(ordinal) else {
            return true;
        };
        let rate = u64::from(rec.sample_rate.max(1));
        out[count] = SegmentItem {
            archive_slot: 0,
            index_seq,
            seg_ordinal,
            session,
            sha256: rec.sha256,
            start_ms: 0,
            duration_ms: rec.frames.saturating_mul(1000) / rate,
            bytes: rec.bytes,
        };
        count += 1;
        count < out.len()
    });
    if count > slot_start {
        let mut targets = [(0u64, 0u64); 16];
        let batch = (count - slot_start).min(targets.len());
        for i in 0..batch {
            targets[i].0 = u64::from(out[slot_start + i].seg_ordinal);
        }
        if load_segment_times(fs, 0, &mut targets[..batch]).is_ok() {
            for i in 0..batch {
                out[slot_start + i].start_ms = targets[i].1;
            }
        }
    }
    count
}

/// Safely deletes a sealed `.wav` segment by recording a reclaim receipt in `DRI2`
/// before unlinking the WAV file, and cleaning up empty archive slots.
pub fn delete_sealed_segment<F: FsOps>(fs: &F, item: &SegmentItem) -> Result<(), ()> {
    if item.seg_ordinal == 0 || item.index_seq == 0 {
        return Err(());
    }
    mark_reclaimed(fs, item.archive_slot, item.index_seq, &item.session, &item.sha256)?;
    let mut active_wav = [0u8; 24];
    let mut archive_wav = [0u8; 32];
    let wav_path: &[u8] = if item.archive_slot == 0 {
        let n = format_segment_name(item.seg_ordinal, &mut active_wav);
        &active_wav[..n]
    } else {
        let n = format_archive_segment_name(item.archive_slot, item.seg_ordinal, &mut archive_wav);
        &archive_wav[..n]
    };
    if fs.exists(wav_path) {
        fs.remove(wav_path)?;
    }
    if item.archive_slot > 0 {
        cleanup_archive_slot_if_empty(fs, item.archive_slot);
    }
    Ok(())
}

/// Counts all sealed `.wav` files pending sync across both the active session and all archived slots.
pub fn pending_wav_count<F: FsOps>(fs: &F) -> u32 {
    let mut count = 0u32;
    if fs
        .for_each_file(&mut |name| {
            if parse_segment_filename(name).is_some()
                || parse_archive_segment_filename(name).is_some()
            {
                count = count.saturating_add(1);
            }
            true
        })
        .is_ok()
    {
        return count;
    }

    if !fs.probe_only() { return count; }
    // Fallback for minimal FsOps mocks that don't implement `for_each_file`.
    let mut active_idx = 1u64;
    let mut wav_path = [0u8; 24];
    let mut idx_path = [0u8; 32];
    while {
        let n = format_index_name(active_idx, b".bin", &mut idx_path);
        fs.exists(&idx_path[..n])
    } {
        if let Ok(seg) = u32::try_from(active_idx) {
            let wn = format_segment_name(seg, &mut wav_path);
            if fs.exists(&wav_path[..wn]) {
                count = count.saturating_add(1);
            }
        }
        active_idx += 1;
    }
    let mut slot = 1u32;
    let mut empty_run = 0u32;
    let mut a_idx_path = [0u8; 48];
    let mut a_wav_path = [0u8; 32];
    while empty_run < FALLBACK_ARCHIVE_GAP_WINDOW {
        let n1 = format_archive_index_name(slot, 1, b".bin", &mut a_idx_path);
        if fs.exists(&a_idx_path[..n1]) {
            empty_run = 0;
            let mut seq = 1u64;
            while {
                let n = format_archive_index_name(slot, seq, b".bin", &mut a_idx_path);
                fs.exists(&a_idx_path[..n])
            } {
                if let Ok(seg) = u32::try_from(seq) {
                    let wn = format_archive_segment_name(slot, seg, &mut a_wav_path);
                    if fs.exists(&a_wav_path[..wn]) {
                        count = count.saturating_add(1);
                    }
                }
                seq += 1;
            }
        } else {
            empty_run += 1;
        }
        let Some(next) = slot.checked_add(1) else {
            break;
        };
        slot = next;
    }
    count
}

#[cfg(test)]
fn next_archive_slot_after<F: FsOps>(fs: &F, after: u32) -> Option<u32> {
    try_next_archive_slot_after(fs, after).expect("archive enumeration failed")
}

/// Finds the smallest archived slot after `after`. Only a completed scan can report EOF.
pub fn try_next_archive_slot_after<F: FsOps>(fs: &F, after: u32) -> Result<Option<u32>, IndexError> {
    let mut best: Option<u32> = None;
    if fs
        .for_each_file(&mut |name| {
            let slot = parse_archive_index_filename(name)
                .map(|(s, _)| s)
                .or_else(|| parse_archive_segment_filename(name).map(|(s, _)| s));
            if let Some(s) = slot {
                if s > after {
                    best = Some(match best {
                        Some(cur) if cur < s => cur,
                        _ => s,
                    });
                }
            }
            true
        })
        .is_ok()
    {
        return Ok(best);
    }

    if !fs.probe_only() { return Err(IndexError::Storage); }
    // Fallback when `for_each_file` is unimplemented: probe across a bounded gap window
    // so cleaned-up earlier slots (e.g. slot 1 deleted while slot 2 remains) are still found.
    let mut path = [0u8; 48];
    let mut candidate = after;
    for _ in 0..FALLBACK_ARCHIVE_GAP_WINDOW {
        let Some(next) = candidate.checked_add(1) else { break; };
        candidate = next;
        let n = format_archive_index_name(candidate, 1, b".bin", &mut path);
        if fs.exists(&path[..n]) {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

fn max_existing_archive_slot<F: FsOps>(fs: &F) -> u32 {
    let mut max_slot = 0u32;
    if fs
        .for_each_file(&mut |name| {
            let slot = parse_archive_index_filename(name)
                .map(|(s, _)| s)
                .or_else(|| parse_archive_segment_filename(name).map(|(s, _)| s))
                .or_else(|| parse_archive_times_filename(name));
            if let Some(s) = slot {
                if s > max_slot {
                    max_slot = s;
                }
            }
            true
        })
        .is_ok()
    {
        return max_slot;
    }

    if !fs.probe_only() { return u32::MAX; }
    // Fallback probe for minimal mocks across a bounded gap window.
    let mut slot = 1u32;
    let mut empty_run = 0u32;
    let mut path = [0u8; 48];
    while empty_run < FALLBACK_ARCHIVE_GAP_WINDOW {
        let n = format_archive_index_name(slot, 1, b".bin", &mut path);
        if fs.exists(&path[..n]) {
            max_slot = slot;
            empty_run = 0;
        } else {
            empty_run += 1;
        }
        let Some(next) = slot.checked_add(1) else {
            break;
        };
        slot = next;
    }
    max_slot
}

/// Clean up archive metadata only when no WAV remains and the index scan
/// confirms a reclaim receipt for every missing indexed segment.
/// Keep the metadata if the scan fails or a rotation is pending.
pub fn cleanup_archive_slot_if_empty<F: FsOps>(fs: &F, slot: u32) {
    if slot == 0 || fs.exists(ROTATE_TMP) {
        return;
    }
    let mut has_wav = false;
    let dir_ok = fs
        .for_each_file(&mut |name| {
            if let Some((s, _)) = parse_archive_segment_filename(name) {
                if s == slot {
                    has_wav = true;
                    return false;
                }
            }
            true
        })
        .is_ok();

    if dir_ok {
        if has_wav {
            return;
        }
        if scan_session_records(fs, slot, false, |_, _, _, _| false).is_err() { return; }
        let mut times_path = [0u8; 32];
        let tn = format_archive_times_name(slot, &mut times_path);
        if fs.exists(&times_path[..tn]) && fs.remove(&times_path[..tn]).is_err() { return; }
        // A failed cleanup leaves an enumerable prefix for the next LIST.
        let _ = remove_index_tail(fs, slot);
        return;
    }

    if !fs.probe_only() { return; }
    // Fallback for minimal mocks without `for_each_file`.
    if scan_session_records(fs, slot, false, |_, _, _, _| false).is_err() { return; }
    let mut a_idx = [0u8; 48];
    let mut a_wav = [0u8; 32];
    let mut max_seq = 0u64;
    let mut seq = 1u64;
    while {
        let n = format_archive_index_name(slot, seq, b".bin", &mut a_idx);
        fs.exists(&a_idx[..n])
    } {
        max_seq = seq;
        if let Ok(seg) = u32::try_from(seq) {
            let wn = format_archive_segment_name(slot, seg, &mut a_wav);
            if fs.exists(&a_wav[..wn]) {
                return;
            }
        }
        seq += 1;
    }
    let mut times_path = [0u8; 32];
    let tn = format_archive_times_name(slot, &mut times_path);
    if fs.exists(&times_path[..tn]) {
        let _ = fs.remove(&times_path[..tn]);
    }
    for k in (1..=max_seq).rev() {
        let n = format_archive_index_name(slot, k, b".bin", &mut a_idx);
        if fs.remove(&a_idx[..n]).is_err() { return; }
    }
}

fn write_rotate_marker<F: FsOps>(fs: &F, slot: u32) -> Result<(), StorageError> {
    let fd = fs
        .open(ROTATE_TMP, FS_CREATE | FS_WRITE | FS_TRUNC)
        .map_err(|_| StorageError::Io)?;
    let res = (|| -> Result<(), ()> {
        write_all_fd(fs, fd, &slot.to_le_bytes())?;
        fs.sync(fd)
    })();
    let close_res = fs.close(fd);
    if res.is_err() || close_res.is_err() {
        let _ = fs.remove(ROTATE_TMP);
        return Err(StorageError::Io);
    }
    Ok(())
}

fn move_active_to_archive_slot<F: FsOps>(fs: &F, slot: u32) -> Result<(), StorageError> {
    let dir_ok = fs.for_each_file(&mut |_| false).is_ok();
    if !dir_ok && !fs.probe_only() { return Err(StorageError::Io); }
    if dir_ok {
        // 1. Rename all active <seg>.wav -> a<slot>_<seg>.wav in stack-bounded batches.
        loop {
            let mut batch = [0u32; 32];
            let mut count = 0usize;
            fs.for_each_file(&mut |name| {
                if let Some(seg) = parse_segment_filename(name) {
                    batch[count] = seg;
                    count += 1;
                    if count >= batch.len() {
                        return false;
                    }
                }
                true
            })
            .map_err(|_| StorageError::Io)?;
            if count == 0 {
                break;
            }
            let mut old_p = [0u8; 24];
            let mut new_p = [0u8; 32];
            for &seg in &batch[..count] {
                let on = format_segment_name(seg, &mut old_p);
                let nn = format_archive_segment_name(slot, seg, &mut new_p);
                if fs.exists(&new_p[..nn]) {
                    return Err(StorageError::Io);
                } else {
                    fs.rename(&old_p[..on], &new_p[..nn])
                        .map_err(|_| StorageError::Io)?;
                }
            }
        }
        // 2. Rename all active idx_<k>.bin (k >= 1) -> a<slot>_idx_<k>.bin in stack-bounded batches.
        loop {
            let mut batch = [0u64; 32];
            let mut count = 0usize;
            fs.for_each_file(&mut |name| {
                if let Some(seq) = parse_index_filename(name) {
                    batch[count] = seq;
                    count += 1;
                    if count >= batch.len() {
                        return false;
                    }
                }
                true
            })
            .map_err(|_| StorageError::Io)?;
            if count == 0 {
                break;
            }
            let mut old_p = [0u8; 32];
            let mut new_p = [0u8; 48];
            for &seq in &batch[..count] {
                let on = format_index_name(seq, b".bin", &mut old_p);
                let nn = format_archive_index_name(slot, seq, b".bin", &mut new_p);
                if fs.exists(&new_p[..nn]) {
                    return Err(StorageError::Io);
                } else {
                    fs.rename(&old_p[..on], &new_p[..nn])
                        .map_err(|_| StorageError::Io)?;
                }
            }
        }
        // 3. Rename seg_times.bin -> a<slot>_times.bin if present.
        if fs.exists(SEG_TIMES_FILE) {
            let mut new_t = [0u8; 32];
            let tn = format_archive_times_name(slot, &mut new_t);
            if fs.exists(&new_t[..tn]) {
                return Err(StorageError::Io);
            } else {
                fs.rename(SEG_TIMES_FILE, &new_t[..tn])
                    .map_err(|_| StorageError::Io)?;
            }
        }
        return Ok(());
    }

    // Fallback when `for_each_file` is unavailable: probe active and already-moved indices.
    let mut max_seq = 0u64;
    let mut seq = 1u64;
    let mut idx_p = [0u8; 32];
    let mut wav_p = [0u8; 24];
    let mut a_idx = [0u8; 48];
    let mut a_wav = [0u8; 32];
    while {
        let n1 = format_index_name(seq, b".bin", &mut idx_p);
        let n2 = format_archive_index_name(slot, seq, b".bin", &mut a_idx);
        fs.exists(&idx_p[..n1]) || fs.exists(&a_idx[..n2])
    } {
        max_seq = seq;
        seq += 1;
    }
    for k in 1..=max_seq {
        if let Ok(seg) = u32::try_from(k) {
            let on = format_segment_name(seg, &mut wav_p);
            if fs.exists(&wav_p[..on]) {
                let nn = format_archive_segment_name(slot, seg, &mut a_wav);
                if fs.exists(&a_wav[..nn]) {
                    return Err(StorageError::Io);
                } else {
                    fs.rename(&wav_p[..on], &a_wav[..nn])
                        .map_err(|_| StorageError::Io)?;
                }
            }
        }
        let on = format_index_name(k, b".bin", &mut idx_p);
        if fs.exists(&idx_p[..on]) {
            let nn = format_archive_index_name(slot, k, b".bin", &mut a_idx);
            if fs.exists(&a_idx[..nn]) {
                return Err(StorageError::Io);
            } else {
                fs.rename(&idx_p[..on], &a_idx[..nn])
                    .map_err(|_| StorageError::Io)?;
            }
        }
    }
    if fs.exists(SEG_TIMES_FILE) {
        let mut new_t = [0u8; 32];
        let tn = format_archive_times_name(slot, &mut new_t);
        if fs.exists(&new_t[..tn]) {
            return Err(StorageError::Io);
        } else {
            fs.rename(SEG_TIMES_FILE, &new_t[..tn])
                .map_err(|_| StorageError::Io)?;
        }
    }
    Ok(())
}

/// Resumes and completes any session rotation interrupted mid-flight by power loss or I/O error.
pub fn is_adpcm2_open_tmp<F: FsOps>(fs: &F) -> bool {
    let Ok(Some(hdr)) = read_fixed_file::<F, 44>(fs, OPEN_TMP) else {
        return false;
    };
    u16::from_le_bytes([hdr[20], hdr[21]]) == crate::adpcm2::WAV_FORMAT_ADPCM2
}

fn recover_adpcm2_open_tmp<F: FsOps>(
    fs: &F,
    meta: &SessionMeta,
    write_io: &mut FsIndexIo<'_, F>,
    cursor: &mut Cursor,
) -> Result<StartupRecovery, StorageError> {
    let block = crate::adpcm2::BLOCK_BYTES as u64;
    let total_size = file_size(fs, OPEN_TMP).map_err(|_| StorageError::Io)?;
    if total_size < meta.verified_pcm_len.saturating_add(44) {
        quarantine_tail(fs)?;
        return Err(StorageError::Recovery(RecoveryError::Verification));
    }
    let blocks = meta.verified_pcm_len / block;
    let data_bytes = blocks * block;
    let Ok(data_u32) = u32::try_from(data_bytes) else {
        quarantine_tail(fs)?;
        return Err(StorageError::Recovery(RecoveryError::Verification));
    };
    if blocks == 0 || 44 + data_bytes > daily_record_core::recording::DEFAULT_SEGMENT_BUDGET_BYTES {
        quarantine_tail(fs)?;
        return Err(StorageError::Recovery(RecoveryError::Verification));
    }
    let mut dest_path = [0u8; 24];
    let n = format_segment_name(meta.active_segment, &mut dest_path);
    let dest = &dest_path[..n];
    if fs.exists(dest) {
        quarantine_file(fs, dest, b".pcm\0")?;
    }
    let src_fd = fs.open(OPEN_TMP, FS_READ).map_err(|_| StorageError::Io)?;
    let dst_fd = match fs.open(dest, FS_CREATE | FS_WRITE | FS_TRUNC) {
        Ok(fd) => fd,
        Err(_) => {
            let _ = fs.close(src_fd);
            return Err(StorageError::Io);
        }
    };
    let copy_res = (|| -> Result<[u8; 32], ()> {
        let mut hasher = Sha256::new();
        let hdr = crate::adpcm2::adpcm2_wav_header_with_rate(meta.sample_rate, data_u32);
        write_all_fd(fs, dst_fd, &hdr)?;
        hasher.update(&hdr);
        fs.seek(src_fd, 44)?;
        let mut buf = [0u8; 512];
        let mut rem = data_bytes;
        while rem > 0 {
            let want = rem.min(buf.len() as u64) as usize;
            let got = fs.read(src_fd, &mut buf[..want])?;
            if got == 0 || got > want {
                return Err(());
            }
            write_all_fd(fs, dst_fd, &buf[..got])?;
            hasher.update(&buf[..got]);
            rem -= got as u64;
        }
        fs.sync(dst_fd)?;
        Ok(hasher.finalize().into())
    })();
    let _ = fs.close(src_fd);
    let _ = fs.close(dst_fd);
    let sha256 = copy_res.map_err(|_| StorageError::Io)?;
    let frames = blocks.saturating_mul(crate::adpcm2::BLOCK_SAMPLES as u64);
    let record = SegmentRecord {
        first_frame: meta.first_frame,
        frames,
        sample_rate: meta.sample_rate,
        channels: meta.channels,
        bytes: 44 + data_bytes,
        sha256,
        reason: REASON_INTERRUPTED,
    };
    segment_index::append_segment(write_io, cursor, &record).map_err(StorageError::Index)?;
    let _ = fs.remove(OPEN_TMP);
    Ok(StartupRecovery::Recovered {
        segment: meta.active_segment,
        frames,
        discarded_tail_bytes: total_size.saturating_sub(44 + data_bytes),
    })
}

fn finish_pending_rotation<F: FsOps>(fs: &F) -> Result<(), StorageError> {
    if !fs.exists(ROTATE_TMP) {
        return Ok(());
    }
    let slot = read_fixed_file::<F, 4>(fs, ROTATE_TMP).map_err(|_| StorageError::Io)?
        .map(u32::from_le_bytes).unwrap_or(0);
    if slot != 0 {
        move_active_to_archive_slot(fs, slot)?;
    }
    fs.remove(ROTATE_TMP).map_err(|_| StorageError::Io)
}

/// Recover pending work before preparing the next recording. Archive remaining
/// WAVs, including orphans, using `rot.tmp` to resume interrupted moves.
/// When no WAV remains, archive inconsistent indexes or unexplained gaps for
/// inspection. Remove old metadata only after the index scan accounts for all
/// missing segments with reclaim receipts. Stop on storage errors.
pub fn rotate_previous_session<F: FsOps>(fs: &F) -> Result<(), StorageError> {
    recover_pending_session(fs)?;

    let mut idx1_path = [0u8; 32];
    let idx1_len = format_index_name(1, b".bin", &mut idx1_path);
    let has_idx1 = fs.exists(&idx1_path[..idx1_len]);

    let mut has_active_wav = false;
    let dir_ok = fs
        .for_each_file(&mut |name| {
            if parse_segment_filename(name).is_some() {
                has_active_wav = true;
                return false;
            }
            true
        })
        .is_ok();

    if !dir_ok && !fs.probe_only() { return Err(StorageError::Io); }
    // An index without a corresponding WAV is evidence until proven reclaimed.
    // Preserve it in an archive so it cannot block starting a new recording.
    if !has_active_wav && (dir_ok || has_idx1) {
        match scan_session_records(fs, 0, false, |_, _, _, _| false) {
            Err(IndexError::Storage) => return Err(StorageError::Io),
            Err(_) => has_active_wav = true,
            Ok(_) => {}
        }
    }
    if dir_ok {
        if has_active_wav {
            let slot = max_existing_archive_slot(fs)
                .checked_add(1)
                .ok_or(StorageError::Io)?;
            write_rotate_marker(fs, slot)?;
            move_active_to_archive_slot(fs, slot)?;
            fs.remove(ROTATE_TMP).map_err(|_| StorageError::Io)?;
        } else {
            // The scan accounted for all missing segments and no WAV remains.
            remove_index_tail(fs, 0)?;
            if fs.exists(SEG_TIMES_FILE) {
                fs.remove(SEG_TIMES_FILE).map_err(|_| StorageError::Io)?;
            }
        }
    } else if has_idx1 {
        // Fallback path when `for_each_file` is not implemented on a minimal FsOps mock.
        let mut max_seq = 0u64;
        let mut seq = 1u64;
        let mut idx_p = [0u8; 32];
        let mut wav_p = [0u8; 24];
        while {
            let n = format_index_name(seq, b".bin", &mut idx_p);
            fs.exists(&idx_p[..n])
        } {
            max_seq = seq;
            if let Ok(seg) = u32::try_from(seq) {
                let wn = format_segment_name(seg, &mut wav_p);
                if fs.exists(&wav_p[..wn]) {
                    has_active_wav = true;
                }
            }
            seq += 1;
        }
        if has_active_wav {
            let slot = max_existing_archive_slot(fs)
                .checked_add(1)
                .ok_or(StorageError::Io)?;
            write_rotate_marker(fs, slot)?;
            move_active_to_archive_slot(fs, slot)?;
            fs.remove(ROTATE_TMP).map_err(|_| StorageError::Io)?;
        } else {
            for k in (1..=max_seq).rev() {
                let n = format_index_name(k, b".bin", &mut idx_p);
                fs.remove(&idx_p[..n]).map_err(|_| StorageError::Io)?;
            }
            if fs.exists(SEG_TIMES_FILE) {
                fs.remove(SEG_TIMES_FILE).map_err(|_| StorageError::Io)?;
            }
        }
    } else {
        if fs.exists(b"1.wav\0") { return Err(StorageError::Io); }
        if fs.exists(SEG_TIMES_FILE) {
            fs.remove(SEG_TIMES_FILE).map_err(|_| StorageError::Io)?;
        }
    }

    // Remove stray active temp/checkpoint files.
    if fs.exists(SESSION_TMP) { fs.remove(SESSION_TMP).map_err(|_| StorageError::Io)?; }
    if dir_ok {
        remove_active_tmp_files(fs);
    }
    Ok(())
}

// Only called after confirming no WAVs remain. Delete highest sequence first,
// stopping at the first failure. Re-scan at gaps instead of probing a sparse range.
fn remove_index_tail<F: FsOps>(fs: &F, slot: u32) -> Result<(), StorageError> {
    loop {
        let mut highest = 0;
        fs.for_each_file(&mut |name| {
            let seq = if slot == 0 {
                parse_index_filename(name)
            } else {
                parse_archive_index_filename(name).filter(|&(s, _)| s == slot).map(|(_, n)| n)
            };
            highest = highest.max(seq.unwrap_or(0));
            true
        }).map_err(|_| StorageError::Io)?;
        if highest == 0 { return Ok(()); }
        let mut active = [0; 32];
        let mut archive = [0; 48];
        for seq in (1..=highest).rev() {
            let path = if slot == 0 {
                let n = format_index_name(seq, b".bin", &mut active);
                &active[..n]
            } else {
                let n = format_archive_index_name(slot, seq, b".bin", &mut archive);
                &archive[..n]
            };
            if seq != highest && !fs.exists(path) { break; }
            fs.remove(path).map_err(|_| StorageError::Io)?;
            if seq == 1 { return Ok(()); }
        }
    }
}

fn remove_active_tmp_files<F: FsOps>(fs: &F) {
    if fs.exists(SEG_TIMES_TMP) {
        let _ = fs.remove(SEG_TIMES_TMP);
    }
    loop {
        let mut idx_batch = [0u64; 16];
        let mut idx_count = 0usize;
        let mut seg_batch = [0u32; 16];
        let mut seg_count = 0usize;
        if fs
            .for_each_file(&mut |name| {
                if let Some(seq) = parse_index_tmp_filename(name) {
                    if idx_count < idx_batch.len() {
                        idx_batch[idx_count] = seq;
                        idx_count += 1;
                    }
                } else if let Some(seg) = parse_segment_tmp_filename(name) {
                    if seg_count < seg_batch.len() {
                        seg_batch[seg_count] = seg;
                        seg_count += 1;
                    }
                }
                idx_count < idx_batch.len() || seg_count < seg_batch.len()
            })
            .is_err()
            || (idx_count == 0 && seg_count == 0)
        {
            break;
        }
        let mut removed_any = false;
        let mut ip = [0u8; 32];
        for &seq in &idx_batch[..idx_count] {
            let n = format_index_name(seq, b".tmp", &mut ip);
            if fs.remove(&ip[..n]).is_ok() {
                removed_any = true;
            }
        }
        let mut sp = [0u8; 24];
        for &seg in &seg_batch[..seg_count] {
            let n = format_segment_tmp_name(seg, &mut sp);
            if fs.remove(&sp[..n]).is_ok() {
                removed_any = true;
            }
        }
        if !removed_any {
            break;
        }
    }
}

// Ignore only a torn trailing record. A short read within the file must not
// replace earlier timestamps or change a previously advertised manifest.
fn stream_segment_times<F: FsOps>(fs: &F, path: &[u8], mut visit: impl FnMut(&[u8]) -> Result<(), ()>) -> Result<(), ()> {
    if !fs.exists(path) { return Ok(()); }
    let fd = fs.open(path, FS_READ)?;
    let result = (|| {
        let size = fs.size(fd)?;
        let mut remaining = size - size % SEG_TIME_RECORD_SIZE as u64;
        let mut buf = [0u8; SEG_TIME_RECORD_SIZE * 16];
        while remaining != 0 {
            let len = remaining.min(buf.len() as u64) as usize;
            let mut off = 0;
            while off < len {
                let n = fs.read(fd, &mut buf[off..len])?;
                if n == 0 || n > len - off { return Err(()); }
                off += n;
            }
            visit(&buf[..len])?;
            remaining -= len as u64;
        }
        Ok(())
    })();
    fs.close(fd)?;
    result
}

/// Check the active session once at startup. The writer appends ordinals in
/// order and may update the current ordinal before the first PCM arrives.
pub fn active_time_missing<F: FsOps>(fs: &F) -> bool {
    let mut last = 0;
    if fs.for_each_file(&mut |name| {
        if let Some(n) = parse_segment_filename(name) { last = last.max(n); }
        true
    }).is_err() || last == 0 { return false; }
    let mut through = 0u32;
    let read = stream_segment_times(fs, SEG_TIMES_FILE, |chunk| {
        for record in chunk.chunks_exact(SEG_TIME_RECORD_SIZE) {
            let ordinal = u32::from_le_bytes(record[..4].try_into().map_err(|_| ())?);
            if ordinal == through.saturating_add(1) && record[4..] != [0; 8] {
                through = ordinal;
            }
        }
        Ok(())
    });
    read.is_err() || through < last
}

/// Appends a 12-byte `[u32 seg_le, u64 epoch_ms_le]` wall-clock record to `seg_times.bin` and syncs.
/// Uses atomic copy-to-tmp + rename (`seg_times.tmp` -> `seg_times.bin`) because Canopus
/// `sup_file_open` unconditionally passes `O_TRUNC` on every `FS_WRITE` open (even without
/// `FS_TRUNC`). Discards any partial trailing bytes from a prior torn write by copying only
/// complete 12-byte records.
pub fn record_segment_time<F: FsOps>(
    fs: &F,
    segment: u32,
    epoch_ms: u64,
) -> Result<(), StorageError> {
    if segment == 0 || epoch_ms == 0 {
        return Ok(());
    }
    if fs.exists(SEG_TIMES_TMP) {
        let _ = fs.remove(SEG_TIMES_TMP);
    }
    let out_fd = fs
        .open(SEG_TIMES_TMP, FS_CREATE | FS_WRITE | FS_TRUNC)
        .map_err(|_| StorageError::Io)?;
    let res = (|| -> Result<(), ()> {
        stream_segment_times(fs, SEG_TIMES_FILE, |chunk| write_all_fd(fs, out_fd, chunk))?;
        let mut rec = [0u8; SEG_TIME_RECORD_SIZE];
        rec[0..4].copy_from_slice(&segment.to_le_bytes());
        rec[4..12].copy_from_slice(&epoch_ms.to_le_bytes());
        write_all_fd(fs, out_fd, &rec)?;
        fs.sync(out_fd)
    })();
    let close_res = fs.close(out_fd);
    if res.is_err() || close_res.is_err() {
        let _ = fs.remove(SEG_TIMES_TMP);
        return Err(StorageError::Io);
    }
    if fs.rename(SEG_TIMES_TMP, SEG_TIMES_FILE).is_err() {
        let _ = fs.remove(SEG_TIMES_TMP);
        return Err(StorageError::Io);
    }
    Ok(())
}

/// Streams `seg_times.bin` (if `archive_slot == 0`) or `a<slot>_times.bin` (`archive_slot > 0`)
/// using a fixed stack buffer (zero heap) and updates matching `(seg_ordinal, start_ms)` pairs
/// whenever a non-zero wall-clock `epoch_ms` was recorded. Later records for the same segment win.
pub fn load_segment_times<F: FsOps>(fs: &F, archive_slot: u32, targets: &mut [(u64, u64)]) -> Result<(), ()> {
    if targets.is_empty() {
        return Ok(());
    }
    let mut path_buf = [0u8; 32];
    let path: &[u8] = if archive_slot == 0 {
        SEG_TIMES_FILE
    } else {
        let n = format_archive_times_name(archive_slot, &mut path_buf);
        &path_buf[..n]
    };
    stream_segment_times(fs, path, |chunk| {
        for record in chunk.chunks_exact(SEG_TIME_RECORD_SIZE) {
            let seg = u32::from_le_bytes(record[..4].try_into().map_err(|_| ())?);
            let epoch_ms = u64::from_le_bytes(record[4..].try_into().map_err(|_| ())?);
            if seg > 0 && epoch_ms > 0 {
                let seg_u64 = u64::from(seg);
                for target in targets.iter_mut() {
                    if target.0 == seg_u64 {
                        target.1 = epoch_ms;
                    }
                }
            }
        }
        Ok(())
    })
}

fn index_path(slot: u32, seq: u64, out: &mut [u8; 48]) -> &[u8] {
    let len = if slot == 0 {
        let mut active = [0; 32];
        let n = format_index_name(seq, b".bin", &mut active);
        out[..n].copy_from_slice(&active[..n]);
        n
    } else {
        format_archive_index_name(slot, seq, b".bin", out)
    };
    &out[..len]
}

fn read_index_into_stack<F: FsOps>(
    fs: &F,
    archive_slot: u32,
    seq: u64,
    out: &mut [u8; MARKED_SIZE],
) -> Result<Option<(usize, bool)>, IndexError> {
    let mut name = [0; 48];
    let path = index_path(archive_slot, seq, &mut name);
    if !fs.exists(path) {
        return Ok(None);
    }
    let fd = fs.open(path, FS_READ).map_err(|_| IndexError::Storage)?;
    let Ok(sz) = fs.size(fd) else {
        let _ = fs.close(fd);
        return Err(IndexError::Storage);
    };
    if sz == 0 || sz > out.len() as u64 {
        let _ = fs.close(fd);
        return Err(IndexError::Corrupt);
    }
    let len = sz as usize;
    let mut off = 0usize;
    while off < len {
        let Ok(r) = fs.read(fd, &mut out[off..len]) else {
            let _ = fs.close(fd);
            return Err(IndexError::Storage);
        };
        if r == 0 || r > len - off {
            let _ = fs.close(fd);
            return Err(IndexError::Storage);
        }
        off += r;
    }
    fs.close(fd).map_err(|_| IndexError::Storage)?;
    if has_reclaim_receipt(&out[..len]) {
        Ok(Some((DRI2_SEGMENT_SIZE, true)))
    } else if len > DRI2_SEGMENT_SIZE {
        Err(IndexError::Corrupt)
    } else {
        Ok(Some((len, false)))
    }
}

fn has_unindexed_tail<F: FsOps>(
    fs: &F,
    archive_slot: u32,
    seq: u64,
    segments: u64,
) -> Result<bool, IndexError> {
    let mut found = false;
    if fs
        .for_each_file(&mut |name| {
            // A WAV awaiting publication of its index makes this LIST incomplete.
            found = if archive_slot == 0 {
                parse_index_filename(name).is_some_and(|n| n >= seq)
                    || parse_segment_filename(name).is_some_and(|n| u64::from(n) > segments)
            } else {
                parse_archive_index_filename(name).is_some_and(|(s, n)| s == archive_slot && n >= seq)
                    || parse_archive_segment_filename(name).is_some_and(|(s, n)| s == archive_slot && u64::from(n) > segments)
            };
            !found
        })
        .is_ok()
    {
        return Ok(found);
    }
    if !fs.probe_only() { return Err(IndexError::Storage); }
    if archive_slot == 0 {
        return fs.has_index_after(seq).map_err(|_| IndexError::Storage);
    }
    // Fallback check for seq + 1 when `for_each_file` is unavailable.
    if let Some(next) = seq.checked_add(1) {
        let mut p = [0u8; 48];
        let n = format_archive_index_name(archive_slot, next, b".bin", &mut p);
        Ok(fs.exists(&p[..n]))
    } else {
        Ok(false)
    }
}

// Check even the slots beyond a full LIST page. Object IDs and receipt anchors
// both use session + ordinal, so the same session in two slots is ambiguous.
pub(crate) fn check_session_slots<F: FsOps>(fs: &F, mut valid: impl FnMut(u32, [u8; 16]) -> bool) -> Result<(), IndexError> {
    let mut result = Ok(());
    fs.for_each_file(&mut |name| {
        let slot = match parse_archive_index_filename(name) {
            Some((slot, 1)) => slot,
            _ if name == b"idx_1.bin" => 0,
            _ => return true,
        };
        let mut buf = [0; MARKED_SIZE];
        result = match read_index_into_stack(fs, slot, 1, &mut buf) {
            Ok(Some((len, _))) if len >= DRI2_END_SIZE && &buf[..4] == DRI2_MAGIC => {
                let mut session = [0; 16];
                session.copy_from_slice(&buf[4..20]);
                if valid(slot, session) { Ok(()) } else { Err(IndexError::Corrupt) }
            }
            Err(err) => Err(err),
            _ => Err(IndexError::Corrupt),
        };
        result.is_ok()
    }).map_err(|_| IndexError::Storage)?;
    result
}

/// Zero-heap `DRI2` index scanner for either the active session (`archive_slot == 0`)
/// or an archived session (`archive_slot >= 1`).
///
/// Verifies the full cryptographic SHA-256 index hash chain, skips segments whose `.wav`
/// file is absent with a valid receipt, hashes and verifies every still-present
/// `.wav` file before passing it to `visit`, and stops early if `visit` returns `false`.
pub fn scan_session_segments<F: FsOps, V: FnMut(u64, &SegmentRecord) -> bool>(
    fs: &F,
    archive_slot: u32,
    mut visit: V,
) -> Result<Option<[u8; 16]>, IndexError> {
    scan_session_records(fs, archive_slot, true, |_, _, ordinal, rec| visit(ordinal, rec))
}

/// Recheck the immutable record at its actual index position (gaps also use indices).
pub(crate) fn snapshot_record_matches<F: FsOps>(fs: &F, slot: u32, seq: u64, session: &[u8; 16], sha256: &[u8; 32]) -> Result<bool, IndexError> {
    let mut buf = [0u8; MARKED_SIZE];
    Ok(matches!(read_index_into_stack(fs, slot, seq, &mut buf)?, Some((DRI2_SEGMENT_SIZE, _)))
        && matches_segment(&buf, seq, session, sha256))
}

fn matches_segment(buf: &[u8; MARKED_SIZE], seq: u64, session: &[u8; 16], sha256: &[u8; 32]) -> bool {
    &buf[..4] == DRI2_MAGIC && buf[4..20] == *session
        && buf[20..28] == seq.to_le_bytes() && buf[28] == DRI2_KIND_SEGMENT
        && buf[59..91] == *sha256 && buf[124..156] == Sha256::digest(&buf[..124])[..]
}

pub(crate) fn mark_reclaimed<F: FsOps>(fs: &F, slot: u32, seq: u64, session: &[u8; 16], sha256: &[u8; 32]) -> Result<(), ()> {
    let mut buf = [0; MARKED_SIZE];
    let Some((DRI2_SEGMENT_SIZE, marked)) = read_index_into_stack(fs, slot, seq, &mut buf).map_err(|_| ())? else { return Err(()); };
    if !matches_segment(&buf, seq, session, sha256) { return Err(()); }
    if marked { return Ok(()); }
    buf[DRI2_SEGMENT_SIZE..MARKED_SIZE - 32].copy_from_slice(RECEIPT_MAGIC);
    let digest = Sha256::digest(&buf[..MARKED_SIZE - 32]);
    buf[MARKED_SIZE - 32..].copy_from_slice(&digest);
    let mut name = [0; 48];
    let path = index_path(slot, seq, &mut name);
    write_atomic_replace(fs, b"reclaim.tmp\0", path, &buf)?;
    if read_exact_file::<_, MARKED_SIZE>(fs, path)? != buf { return Err(()); }
    Ok(())
}

/// LIST uses validated index records and lengths. The receiver verifies the stream,
/// and automatic reclamation independently hashes the current file before deletion.
pub(crate) fn scan_session_records<F: FsOps, V: FnMut([u8; 16], u64, u64, &SegmentRecord) -> bool>(
    fs: &F, archive_slot: u32, verify_wavs: bool, mut visit: V,
) -> Result<Option<[u8; 16]>, IndexError> {
    let mut buf = [0u8; MARKED_SIZE];
    let Some((first_len, first_marked)) = read_index_into_stack(fs, archive_slot, 1, &mut buf)? else {
        if has_unindexed_tail(fs, archive_slot, 1, 0)? {
            return Err(IndexError::Corrupt);
        }
        return Ok(None);
    };
    if first_len < DRI2_END_SIZE || &buf[..4] != DRI2_MAGIC {
        return Err(IndexError::Corrupt);
    }
    let mut session = [0u8; 16];
    session.copy_from_slice(&buf[4..20]);

    let mut next_seq = 1u64;
    let mut seg_ordinal = 0u64;
    let mut frame_pos = 0u64;
    let mut open_gap = false;
    let mut end_seen = false;
    let mut prior = [0u8; 32];
    let mut current_len = Some((first_len, first_marked));

    while let Some((len, marked)) = current_len {
        if end_seen
            || len < DRI2_END_SIZE
            || &buf[..4] != DRI2_MAGIC
            || buf[4..20] != session
            || u64::from_le_bytes(buf[20..28].try_into().unwrap()) != next_seq
        {
            return Err(IndexError::Corrupt);
        }
        let kind = buf[28];
        let expected_len = match kind {
            DRI2_KIND_SEGMENT => DRI2_SEGMENT_SIZE,
            DRI2_KIND_GAP => DRI2_GAP_SIZE,
            DRI2_KIND_END => DRI2_END_SIZE,
            _ => return Err(IndexError::Corrupt),
        };
        if len != expected_len {
            return Err(IndexError::Corrupt);
        }
        let (body, digest_bytes) = buf[..expected_len].split_at(expected_len - 32);
        if body[expected_len - 64..] != prior {
            return Err(IndexError::Corrupt);
        }
        let digest: [u8; 32] = Sha256::digest(body).into();
        if digest_bytes != digest {
            return Err(IndexError::Corrupt);
        }

        match kind {
            DRI2_KIND_SEGMENT => {
                let first_frame = u64::from_le_bytes(buf[29..37].try_into().unwrap());
                let frames = u64::from_le_bytes(buf[37..45].try_into().unwrap());
                let sample_rate = u32::from_le_bytes(buf[45..49].try_into().unwrap());
                let channels = u16::from_le_bytes(buf[49..51].try_into().unwrap());
                let bytes = u64::from_le_bytes(buf[51..59].try_into().unwrap());
                let mut sha256 = [0u8; 32];
                sha256.copy_from_slice(&buf[59..91]);
                let reason = buf[91];

                let pcm16_wav_bytes = frames
                    .checked_mul(u64::from(channels))
                    .and_then(|v| v.checked_mul(2))
                    .and_then(|v| v.checked_add(44));
                let adpcm2_wav_bytes = (matches!(sample_rate, 8_000 | 16_000)
                    && channels == 1
                    && frames % crate::adpcm2::BLOCK_SAMPLES as u64 == 0)
                    .then(|| {
                        (frames / crate::adpcm2::BLOCK_SAMPLES as u64)
                            .checked_mul(crate::adpcm2::BLOCK_BYTES as u64)
                            .and_then(|v| v.checked_add(44))
                    })
                    .flatten();
                if open_gap
                    || first_frame != frame_pos
                    || frames == 0
                    || sample_rate == 0
                    || channels == 0
                    || reason > daily_record_core::segment_index::REASON_WRITE_ERROR
                    || (pcm16_wav_bytes != Some(bytes) && adpcm2_wav_bytes != Some(bytes))
                    || bytes > u64::from(u32::MAX)
                {
                    return Err(IndexError::Corrupt);
                }

                seg_ordinal = seg_ordinal.checked_add(1).ok_or(IndexError::Overflow)?;
                frame_pos = frame_pos.checked_add(frames).ok_or(IndexError::Overflow)?;

                let seg32 = u32::try_from(seg_ordinal).map_err(|_| IndexError::Overflow)?;
                let mut active_wav = [0u8; 24];
                let mut archive_wav = [0u8; 32];
                let wav_path: &[u8] = if archive_slot == 0 {
                    let n = format_segment_name(seg32, &mut active_wav);
                    &active_wav[..n]
                } else {
                    let n = format_archive_segment_name(archive_slot, seg32, &mut archive_wav);
                    &archive_wav[..n]
                };

                // A reset after receipt publication can leave the WAV in place.
                if fs.exists(wav_path) {
                    let valid = if verify_wavs {
                        hash_file(fs, wav_path).map_err(|_| IndexError::Storage)? == Some((bytes, sha256))
                    } else {
                        file_size(fs, wav_path).map_err(|_| IndexError::Storage)? == bytes
                    };
                    if !valid {
                        return Err(IndexError::Corrupt);
                    }
                    let rec = SegmentRecord {
                        first_frame,
                        frames,
                        sample_rate,
                        channels,
                        bytes,
                        sha256,
                        reason,
                    };
                    if !visit(session, next_seq, seg_ordinal, &rec) {
                        return Ok(Some(session));
                    }
                } else if !marked {
                    return Err(IndexError::Corrupt);
                }
            }
            DRI2_KIND_GAP => {
                let first_frame = u64::from_le_bytes(buf[29..37].try_into().unwrap());
                let raw_frames = u64::from_le_bytes(buf[38..46].try_into().unwrap());
                let gap_frames = match buf[37] {
                    0 if raw_frames == 0 => None,
                    1 if raw_frames != 0 => Some(raw_frames),
                    _ => return Err(IndexError::Corrupt),
                };
                if open_gap || first_frame != frame_pos {
                    return Err(IndexError::Corrupt);
                }
                match gap_frames {
                    Some(n) => {
                        frame_pos = frame_pos.checked_add(n).ok_or(IndexError::Overflow)?;
                        open_gap = false;
                    }
                    None => {
                        open_gap = true;
                    }
                }
            }
            DRI2_KIND_END => {
                let reason = buf[29];
                if reason > daily_record_core::segment_index::REASON_WRITE_ERROR {
                    return Err(IndexError::Corrupt);
                }
                end_seen = true;
            }
            _ => return Err(IndexError::Corrupt),
        }

        prior = digest;
        next_seq = next_seq.checked_add(1).ok_or(IndexError::Overflow)?;
        current_len = read_index_into_stack(fs, archive_slot, next_seq, &mut buf)?;
    }

    if has_unindexed_tail(fs, archive_slot, next_seq, seg_ordinal)? {
        return Err(IndexError::Corrupt);
    }
    Ok(Some(session))
}

/// Appends a newly sealed segment `<segment>.wav` to the session's `SegmentIndex`.
pub fn record_sealed_segment<F: FsOps>(
    fs: &F,
    cursor: &mut Cursor,
    segment: u32,
    first_frame: u64,
    frames: u64,
    sample_rate: u32,
    channels: u16,
    reason: u8,
) -> Result<(), StorageError> {
    let mut path = [0u8; 24];
    let n = format_segment_name(segment, &mut path);
    let Some((bytes, sha256)) = hash_file(fs, &path[..n]).map_err(|_| StorageError::Io)? else {
        return Err(StorageError::Io);
    };
    let record = SegmentRecord {
        first_frame,
        frames,
        sample_rate,
        channels,
        bytes,
        sha256,
        reason,
    };
    let mut idx_io = FsIndexIo::new(fs);
    segment_index::append_segment(&mut idx_io, cursor, &record).map_err(StorageError::Index)
}

pub fn checkpoint_session<F: FsOps>(fs: &F, meta: &SessionMeta) -> Result<(), StorageError> {
    write_atomic_replace(fs, SESSION_TMP, SESSION_FILE, &meta.encode())
        .map_err(|_| StorageError::Io)
}

pub fn finalize_session<F: FsOps>(
    fs: &F,
    cursor: &mut Cursor,
    reason: u8,
) -> Result<(), StorageError> {
    if cursor.end_reason().is_none() {
        let mut idx_io = FsIndexIo::new(fs);
        segment_index::append_end(&mut idx_io, cursor, reason).map_err(StorageError::Index)?;
    }
    if fs.exists(SESSION_FILE) {
        fs.remove(SESSION_FILE).map_err(|_| StorageError::Io)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::RefCell;
    use daily_record_core::recovery::pcm16_header;
    use daily_record_core::segment_index::REASON_NORMAL;
    use std::collections::BTreeMap;
    use std::string::String;

    struct OpenFd {
        path: String,
        pos: usize,
    }

    struct MemFs {
        files: RefCell<BTreeMap<String, Vec<u8>>>,
        fds: RefCell<BTreeMap<i32, OpenFd>>,
        next_fd: RefCell<i32>,
        fail_open: core::cell::Cell<Option<&'static [u8]>>,
        fail_remove: core::cell::Cell<Option<&'static [u8]>>,
        short_time_read: core::cell::Cell<bool>,
        fail_time_close: core::cell::Cell<bool>,
        wav_reads: core::cell::Cell<usize>,
    }

    impl MemFs {
        fn new() -> Self {
            Self {
                files: RefCell::new(BTreeMap::new()),
                fds: RefCell::new(BTreeMap::new()),
                next_fd: RefCell::new(3),
                fail_open: Default::default(),
                fail_remove: Default::default(),
                short_time_read: Default::default(),
                fail_time_close: Default::default(),
                wav_reads: Default::default(),
            }
        }

        fn key(path: &[u8]) -> String {
            let end = path.iter().position(|&b| b == 0).unwrap_or(path.len());
            String::from_utf8_lossy(&path[..end]).into_owned()
        }
    }

    impl FsOps for MemFs {
        fn exists(&self, path: &[u8]) -> bool {
            self.files.borrow().contains_key(&Self::key(path))
        }
        fn open(&self, path: &[u8], flags: u32) -> Result<i32, ()> {
            if self.fail_open.get() == Some(path) { return Err(()); }
            let k = Self::key(path);
            let mut files = self.files.borrow_mut();
            if !files.contains_key(&k) {
                if flags & FS_CREATE == 0 {
                    return Err(());
                }
                files.insert(k.clone(), Vec::new());
            } else if flags & FS_TRUNC != 0 {
                files.get_mut(&k).unwrap().clear();
            }
            let mut nfd = self.next_fd.borrow_mut();
            let fd = *nfd;
            *nfd += 1;
            self.fds.borrow_mut().insert(fd, OpenFd { path: k, pos: 0 });
            Ok(fd)
        }
        fn read(&self, fd: i32, out: &mut [u8]) -> Result<usize, ()> {
            let mut fds = self.fds.borrow_mut();
            let ofd = fds.get_mut(&fd).ok_or(())?;
            let files = self.files.borrow();
            let data = files.get(&ofd.path).ok_or(())?;
            if ofd.path.ends_with(".wav") { self.wav_reads.set(self.wav_reads.get() + 1); }
            if self.short_time_read.get() && ofd.path.ends_with("_times.bin") && ofd.pos > 0 {
                return Ok(0);
            }
            if ofd.pos >= data.len() {
                return Ok(0);
            }
            let n = out.len().min(data.len() - ofd.pos);
            out[..n].copy_from_slice(&data[ofd.pos..ofd.pos + n]);
            ofd.pos += n;
            Ok(n)
        }
        fn write(&self, fd: i32, data: &[u8]) -> Result<usize, ()> {
            let mut fds = self.fds.borrow_mut();
            let ofd = fds.get_mut(&fd).ok_or(())?;
            let mut files = self.files.borrow_mut();
            let file = files.get_mut(&ofd.path).ok_or(())?;
            if ofd.pos + data.len() > file.len() {
                file.resize(ofd.pos + data.len(), 0);
            }
            file[ofd.pos..ofd.pos + data.len()].copy_from_slice(data);
            ofd.pos += data.len();
            Ok(data.len())
        }
        fn seek(&self, fd: i32, offset: u64) -> Result<u64, ()> {
            let mut fds = self.fds.borrow_mut();
            let ofd = fds.get_mut(&fd).ok_or(())?;
            ofd.pos = offset as usize;
            Ok(offset)
        }
        fn size(&self, fd: i32) -> Result<u64, ()> {
            let fds = self.fds.borrow();
            let ofd = fds.get(&fd).ok_or(())?;
            let files = self.files.borrow();
            Ok(files.get(&ofd.path).ok_or(())?.len() as u64)
        }
        fn sync(&self, _fd: i32) -> Result<(), ()> { Ok(()) }
        fn close(&self, fd: i32) -> Result<(), ()> {
            let file = self.fds.borrow_mut().remove(&fd).ok_or(())?;
            if self.fail_time_close.get() && file.path.ends_with("_times.bin") { return Err(()); }
            Ok(())
        }
        fn rename(&self, old: &[u8], new: &[u8]) -> Result<(), ()> {
            let ok = Self::key(old);
            let nk = Self::key(new);
            let mut files = self.files.borrow_mut();
            let data = files.remove(&ok).ok_or(())?;
            files.insert(nk, data);
            Ok(())
        }
        fn remove(&self, path: &[u8]) -> Result<(), ()> {
            if self.fail_remove.get() == Some(path) { return Err(()); }
            self.files.borrow_mut().remove(&Self::key(path)).map(|_| ()).ok_or(())
        }
        fn has_index_after(&self, seq: u64) -> Result<bool, ()> {
            Ok(self
                .files
                .borrow()
                .keys()
                .filter_map(|k| parse_index_filename(k.as_bytes()))
                .any(|s| s > seq))
        }
        fn for_each_file(&self, visit: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), ()> {
            let names: Vec<String> = self.files.borrow().keys().cloned().collect();
            for name in &names {
                if !visit(name.as_bytes()) {
                    break;
                }
            }
            Ok(())
        }
    }

    #[test]
    fn recovery_rejects_impossible_checkpoints_before_creating_wav() {
        for (sample_rate, channels, verified_pcm_len) in [(12000, 1, 4), (16000, 2, 4), (16000, 1, 262102)] {
            let fs = MemFs::new();
            checkpoint_session(&fs, &SessionMeta {
                session_id: [8; 16], active_segment: 1, first_frame: 0,
                verified_pcm_len, sample_rate, channels,
            }).unwrap();
            fs.files.borrow_mut().insert("open.tmp".into(), alloc::vec![42; 48]);
            assert_eq!(recover_pending_session(&fs), Err(StorageError::MetaCorrupt));
            assert!(!fs.exists(b"1.wav\0"));
            assert!(fs.exists(b"1.pcm\0"));
        }
    }

    #[test]
    fn recovery_keeps_uncheckpointed_audio_outside_the_verified_wav() {
        for verified in [0, 2] {
            let fs = MemFs::new();
            checkpoint_session(&fs, &SessionMeta {
                session_id: [8; 16], active_segment: 1, first_frame: 0,
                verified_pcm_len: verified, sample_rate: 16_000, channels: 1,
            }).unwrap();
            let mut original = alloc::vec![0; 44];
            original.extend([1, 2, 3, 4]);
            fs.files.borrow_mut().insert("open.tmp".into(), original.clone());
            recover_pending_session(&fs).unwrap();
            assert_eq!(fs.files.borrow().get("1.pcm"), Some(&original));
            if verified == 0 {
                assert!(!fs.exists(b"1.wav\0"));
            } else {
                assert_eq!(&fs.files.borrow()["1.wav"][44..], &[1, 2]);
            }
            assert_eq!(recover_pending_session(&fs).unwrap(), StartupRecovery::Clean);
            assert!(!fs.exists(b"2.pcm\0"));
        }
    }

    #[test]
    fn recovery_quarantines_invalid_renamed_wav_and_allows_a_new_session() {
        for len in [17, 44, 48] {
            let fs = MemFs::new();
            let meta = SessionMeta {
                session_id: [8; 16], active_segment: 1, first_frame: 0,
                verified_pcm_len: 0, sample_rate: 16_000, channels: 1,
            };
            checkpoint_session(&fs, &meta).unwrap();
            let bad = alloc::vec![7; len];
            fs.files.borrow_mut().insert("1.wav".into(), bad.clone());
            fs.files.borrow_mut().insert("1.pcm".into(), alloc::vec![2]);
            fs.fail_open.set(Some(b"1.wav\0"));
            assert_eq!(recover_pending_session(&fs), Err(StorageError::Io));
            assert!(fs.exists(SESSION_FILE));
            fs.fail_open.set(None);
            assert_eq!(recover_pending_session(&fs), Err(StorageError::Recovery(RecoveryError::Verification)));
            assert_eq!(recover_pending_session(&fs), Ok(StartupRecovery::Clean));
            rotate_previous_session(&fs).unwrap();
            assert_eq!(fs.files.borrow()["1.pcm"], [2]);
            assert_eq!(fs.files.borrow()["2.pcm"], bad);
            assert_eq!(fs.files.borrow()["1.bad"], meta.encode());
            assert!(!fs.exists(b"1.wav\0") && fs.fds.borrow().is_empty());
            checkpoint_session(&fs, &SessionMeta { session_id: [9; 16], ..meta }).unwrap();
        }
    }

    #[test]
    fn missing_checkpoint_audio_preserves_evidence_and_allows_new_recording() {
        for prefix in [0, 1] {
            let fs = MemFs::new();
            sealed(&fs, 8, prefix);
            let previous = fs.files.borrow().clone();
            let meta = SessionMeta {
                session_id: [8; 16], active_segment: prefix + 1, first_frame: prefix.into(),
                verified_pcm_len: 4, sample_rate: 16_000, channels: 1,
            };
            checkpoint_session(&fs, &meta).unwrap();
            assert_eq!(recover_pending_session(&fs), Err(StorageError::Recovery(RecoveryError::Verification)));
            assert_eq!(fs.files.borrow()["1.bad"], meta.encode());
            assert!(!fs.exists(SESSION_FILE));
            assert_eq!(recover_pending_session(&fs), Ok(StartupRecovery::Clean));
            rotate_previous_session(&fs).unwrap();
            sealed(&fs, 9, 1);
            for (name, bytes) in previous {
                assert_eq!(fs.files.borrow()[&std::format!("a1_{name}")], bytes);
            }
            assert_eq!(fs.files.borrow()["1.bad"], meta.encode());
        }
    }

    #[test]
    fn missing_checkpoint_audio_with_zero_verified_bytes_is_empty() {
        let fs = MemFs::new();
        checkpoint_session(&fs, &SessionMeta {
            session_id: [8; 16], active_segment: 1, first_frame: 0,
            verified_pcm_len: 0, sample_rate: 16_000, channels: 1,
        }).unwrap();
        assert_eq!(recover_pending_session(&fs), Ok(StartupRecovery::ClosedWithoutOpenTail));
        assert!(!fs.exists(SESSION_FILE) && !fs.exists(b"1.bad\0"));
    }

    #[test]
    fn recovery_does_not_loop_on_a_conflicting_published_wav() {
        let fs = MemFs::new();
        checkpoint_session(&fs, &SessionMeta {
            session_id: [8; 16], active_segment: 1, first_frame: 0,
            verified_pcm_len: 4, sample_rate: 16_000, channels: 1,
        }).unwrap();
        let mut original = pcm16_header(16_000, 1, 2).unwrap().to_vec();
        original.extend([1, 2, 3, 4]);
        let mut other = original.clone();
        other[47] ^= 1;
        fs.files.borrow_mut().insert("open.tmp".into(), original.clone());
        fs.files.borrow_mut().insert("1.wav".into(), other.clone());
        fs.fail_open.set(Some(b"1.wav\0"));
        assert_eq!(recover_pending_session(&fs), Err(StorageError::Recovery(RecoveryError::Storage)));
        assert_eq!(fs.files.borrow()["1.wav"], other);
        fs.fail_open.set(None);
        assert_eq!(recover_pending_session(&fs), Err(StorageError::Recovery(RecoveryError::Verification)));
        assert!(fs.exists(SESSION_FILE) && fs.exists(OPEN_TMP));
        assert!(matches!(recover_pending_session(&fs), Ok(StartupRecovery::Recovered { frames: 2, .. })));
        rotate_previous_session(&fs).unwrap();
        assert_eq!(fs.files.borrow()["a1_1.wav"], original);
        assert_eq!(fs.files.borrow()["1.pcm"], other);
        assert!(!fs.exists(SESSION_FILE) && !fs.exists(OPEN_TMP) && fs.fds.borrow().is_empty());
    }

    #[test]
    fn recovery_distinguishes_oversized_index_from_retryable_io() {
        let fs = MemFs::new();
        let meta = SessionMeta {
            session_id: [8; 16], active_segment: 1, first_frame: 0,
            verified_pcm_len: 4, sample_rate: 16_000, channels: 1,
        };
        checkpoint_session(&fs, &meta).unwrap();
        fs.files.borrow_mut().insert("idx_1.bin".into(), alloc::vec![5; 513]);
        fs.files.borrow_mut().insert("open.tmp".into(), alloc::vec![6; 48]);
        fs.fail_open.set(Some(b"idx_1.bin\0"));
        assert_eq!(recover_pending_session(&fs), Err(StorageError::Index(IndexError::Storage)));
        assert!(fs.exists(SESSION_FILE) && fs.exists(OPEN_TMP));
        fs.fail_open.set(None);
        assert_eq!(recover_pending_session(&fs), Err(StorageError::Index(IndexError::Corrupt)));
        assert_eq!(recover_pending_session(&fs), Ok(StartupRecovery::Clean));
        rotate_previous_session(&fs).unwrap();
        assert_eq!(fs.files.borrow()["1.pcm"], [6; 48]);
        assert_eq!(fs.files.borrow()["1.bad"], meta.encode());
        assert!(!fs.exists(b"idx_1.bin\0") && fs.fds.borrow().is_empty());
        checkpoint_session(&fs, &SessionMeta { session_id: [9; 16], ..meta }).unwrap();
    }

    #[test]
    fn recovery_indexes_renamed_wav_even_if_checkpoint_precedes_last_write() {
        let fs = MemFs::new();
        checkpoint_session(&fs, &SessionMeta {
            session_id: [8; 16], active_segment: 1, first_frame: 0,
            verified_pcm_len: 0, sample_rate: 16_000, channels: 1,
        }).unwrap();
        let mut wav = pcm16_header(16_000, 1, 2).unwrap().to_vec();
        wav.extend([1, 2, 3, 4]);
        fs.files.borrow_mut().insert("1.wav".into(), wav.clone());
        assert!(matches!(recover_pending_session(&fs), Ok(StartupRecovery::Recovered { frames: 2, .. })));
        let cursor = segment_index::scan(&mut FsIndexIo::new(&fs), [8; 16], |_, _| {}).unwrap();
        assert_eq!((cursor.segment_count(), cursor.audio_frames()), (1, 2));
        assert_eq!(cursor.end_reason(), Some(REASON_INTERRUPTED));
        assert_eq!(fs.files.borrow()["1.wav"], wav);
    }

    #[test]
    fn recovery_io_errors_preserve_checkpoint_until_retry() {
        for bad_file in [SESSION_FILE, OPEN_TMP, &b"1.tmp\0"[..], b"idx_1.tmp\0", b"idx_2.tmp\0"] {
            let fs = MemFs::new();
            checkpoint_session(&fs, &SessionMeta {
                session_id: [8; 16], active_segment: 1, first_frame: 0,
                verified_pcm_len: 4, sample_rate: 16_000, channels: 1,
            }).unwrap();
            fs.files.borrow_mut().insert("open.tmp".into(), alloc::vec![7; 48]);
            fs.fail_open.set(Some(bad_file));
            assert!(recover_pending_session(&fs).is_err());
            assert!(fs.exists(SESSION_FILE) && fs.exists(OPEN_TMP), "{bad_file:?}");
            assert!(rotate_previous_session(&fs).is_err());
            fs.fail_open.set(None);
            recover_pending_session(&fs).unwrap();
            let cursor = segment_index::scan(&mut FsIndexIo::new(&fs), [8; 16], |_, _| {}).unwrap();
            assert_eq!((cursor.segment_count(), cursor.audio_frames()), (1, 2));
            assert_eq!(cursor.end_reason(), Some(REASON_INTERRUPTED));
            assert!(fs.fds.borrow().is_empty());
        }
    }

    #[test]
    fn rotation_refuses_collisions_and_failed_marker_cleanup() {
        let fs = MemFs::new();
        write_rotate_marker(&fs, 1).unwrap();
        fs.files.borrow_mut().insert("1.wav".into(), alloc::vec![1]);
        fs.files.borrow_mut().insert("a1_1.wav".into(), alloc::vec![2]);
        assert_eq!(recover_pending_session(&fs), Err(StorageError::Io));
        assert_eq!(fs.files.borrow()["1.wav"], [1]);
        assert_eq!(fs.files.borrow()["a1_1.wav"], [2]);
        fs.remove(b"a1_1.wav\0").unwrap();
        fs.fail_remove.set(Some(ROTATE_TMP));
        assert_eq!(rotate_previous_session(&fs), Err(StorageError::Io));
        assert!(fs.exists(ROTATE_TMP));
        fs.fail_remove.set(None);
        rotate_previous_session(&fs).unwrap();
        assert_eq!(fs.files.borrow()["a1_1.wav"], [1]);
        assert!(!fs.exists(ROTATE_TMP));
    }

    fn sealed(fs: &MemFs, sid: u8, count: u32) {
        let mut c = segment_index::scan(&mut FsIndexIo::new(fs), [sid; 16], |_, _| {}).unwrap();
        for n in 1..=count {
            let mut wav = pcm16_header(16_000, 1, 1).unwrap().to_vec();
            wav.extend([sid, n as u8]);
            fs.files.borrow_mut().insert(std::format!("{n}.wav"), wav);
            record_sealed_segment(fs, &mut c, n, u64::from(n-1), 1, 16_000, 1, REASON_NORMAL).unwrap();
        }
    }

    fn first_page(b: &mut impl crate::sender::Backend) -> crate::sender::Entry {
        let mut page = [crate::sender::Entry { id: [0;16], session: [0;16], seq: 0, start_ms: 0, duration_ms: 0, bytes: 0, interrupted: false }; 4];
        assert!(b.list(0, &mut page).unwrap().0 > 0);
        page[0]
    }

    fn authorize_reclaim(fs: &impl FsOps, slot: u32, seq: u64, sid: u8) {
        let mut buf = [0; MARKED_SIZE];
        assert_eq!(read_index_into_stack(fs, slot, seq, &mut buf), Ok(Some((DRI2_SEGMENT_SIZE, false))));
        mark_reclaimed(fs, slot, seq, &[sid; 16], buf[59..91].try_into().unwrap()).unwrap();
    }

    #[test]
    fn duplicate_session_in_two_slots_cannot_alias_recordings() {
        use crate::sender::{FsBackend, SnapshotStore};
        for auto in [false, true] {
            let fs = MemFs::new();
            sealed(&fs, 1, 1);
            rotate_previous_session(&fs).unwrap();
            sealed(&fs, 1, 1);
            record_segment_time(&fs, 1, 7900).unwrap();
            let mut store = SnapshotStore::new();
            let mut b = FsBackend::new(&mut store, &fs, true, 1, 1, None, (0, 0)).with_auto_reclaim(auto);
            assert_eq!(b.refresh_snapshot(), Err(8));
            assert_eq!(pending_wav_count(&fs), 2);
        }
    }

    #[test]
    fn full_snapshot_rejects_corrupt_end_before_reclamation() {
        use crate::sender::{Backend, FsBackend, SnapshotStore};
        let fs = MemFs::new();
        sealed(&fs, 1, 32);
        rotate_previous_session(&fs).unwrap();
        let mut store = SnapshotStore::new();
        let mut b = FsBackend::new(&mut store, &fs, true, 1, 1, None, (0, 0)).with_auto_reclaim(true);
        let first = first_page(&mut b);
        let digest = b.manifest_info(&first.id).unwrap().0;
        fs.files.borrow_mut().insert("a1_idx_33.bin".into(), alloc::vec![0; 513]);
        assert_eq!(b.list(0, &mut [first; 4]), Err(8));
        assert_eq!(b.commit(&first.id, &digest), Err(5));
        assert_eq!(pending_wav_count(&fs), 32);
        fs.remove(b"a1_idx_33.bin\0").unwrap();
        assert_eq!(first_page(&mut b).id, first.id);
    }

    #[test]
    fn full_snapshot_rejects_an_unindexed_active_tail() {
        use crate::sender::{FsBackend, SnapshotStore};
        let fs = MemFs::new();
        sealed(&fs, 1, 32);
        fs.files.borrow_mut().insert("33.wav".into(), alloc::vec![0; 46]);
        let mut store = SnapshotStore::new();
        let mut b = FsBackend::new(&mut store, &fs, true, 1, 1, None, (0, 0));
        assert_eq!(b.refresh_snapshot(), Err(8));
        assert_eq!(pending_wav_count(&fs), 33);
    }

    #[test]
    fn duplicate_session_beyond_page_capacity_blocks_reclamation() {
        use crate::sender::{FsBackend, SnapshotStore};
        let fs = MemFs::new();
        sealed(&fs, 3, 32);
        rotate_previous_session(&fs).unwrap();
        sealed(&fs, 3, 1);
        let mut store = SnapshotStore::new();
        let mut b = FsBackend::new(&mut store, &fs, true, 1, 1, None, (0, 0)).with_auto_reclaim(true);
        assert_eq!(b.refresh_snapshot(), Err(8));
        assert_eq!(pending_wav_count(&fs), 33);
    }

    #[test]
    fn repeated_session_after_retained_batch_cannot_restart_ordinal_one() {
        use crate::sender::{Backend, FsBackend, SnapshotStore};
        let fs = MemFs::new();
        sealed(&fs, 1, 32);
        rotate_previous_session(&fs).unwrap();
        let mut store = SnapshotStore::new();
        let mut b = FsBackend::new(&mut store, &fs, true, 1, 1, None, (0, 0));
        let mut page = [first_page(&mut b); 4];
        for cursor in (0..32).step_by(4) {
            assert_eq!(b.list(cursor, &mut page).unwrap().0, 4);
            for entry in page {
                let hash = b.manifest_info(&entry.id).unwrap().0;
                b.commit(&entry.id, &hash).unwrap();
            }
        }
        sealed(&fs, 1, 1);
        assert_eq!(b.list(0, &mut page), Err(8));
        assert_eq!(pending_wav_count(&fs), 33);
    }

    #[test]
    fn time_read_shorter_than_file_cannot_rewrite_existing_timestamps() {
        let fs = MemFs::new();
        for i in 1..=17 { record_segment_time(&fs, i, u64::from(i) * 1000).unwrap(); }
        let original = fs.files.borrow()["seg_times.bin"].clone();
        fs.short_time_read.set(true);
        assert_eq!(record_segment_time(&fs, 18, 18000), Err(StorageError::Io));
        assert_eq!(fs.files.borrow()["seg_times.bin"], original);
        assert!(fs.fds.borrow().is_empty());
        fs.short_time_read.set(false);
        record_segment_time(&fs, 18, 18000).unwrap();
        assert!(fs.files.borrow()["seg_times.bin"].starts_with(&original));
    }

    #[test]
    fn failed_time_close_cannot_publish_partial_metadata() {
        use crate::sender::{FsBackend, SnapshotStore};
        let fs = MemFs::new();
        sealed(&fs, 1, 1);
        record_segment_time(&fs, 1, 1000).unwrap();
        let mut store = SnapshotStore::new();
        let mut b = FsBackend::new(&mut store, &fs, true, 1, 1, None, (0, 0));
        fs.fail_time_close.set(true);
        assert_eq!(b.refresh_snapshot(), Err(8));
        assert_eq!(record_segment_time(&fs, 1, 2000), Err(StorageError::Io));
        assert!(fs.fds.borrow().is_empty());
        fs.fail_time_close.set(false);
        assert_eq!(first_page(&mut b).start_ms, 1000);
    }

    #[test]
    fn early_eof_during_list_does_not_publish_an_old_timestamp() {
        use crate::sender::{FsBackend, SnapshotStore};
        let fs = MemFs::new();
        sealed(&fs, 1, 1);
        for i in 1..=17 { record_segment_time(&fs, 1, i * 1000).unwrap(); }
        let mut store = SnapshotStore::new();
        let mut b = FsBackend::new(&mut store, &fs, true, 1, 1, None, (0, 0));
        fs.short_time_read.set(true);
        assert_eq!(b.refresh_snapshot(), Err(8));
        assert!(fs.fds.borrow().is_empty());
        fs.short_time_read.set(false);
        assert_eq!(first_page(&mut b).start_ms, 17000);
    }

    #[test]
    fn unreadable_time_file_does_not_change_the_retry_manifest() {
        use crate::sender::{Backend, FsBackend, SnapshotStore};
        for archived in [false, true] {
            let fs = MemFs::new();
            sealed(&fs, 1, 1);
            record_segment_time(&fs, 1, 133_629).unwrap();
            if archived { rotate_previous_session(&fs).unwrap(); }
            let mut store = SnapshotStore::new();
            let mut b = FsBackend::new(&mut store, &fs, true, 1, 1, None, (0, 0)).with_auto_reclaim(true);
            let original = first_page(&mut b);
            let digest = b.manifest_info(&original.id).unwrap().0;
            fs.fail_open.set(Some(if archived { b"a1_times.bin\0" } else { SEG_TIMES_FILE }));
            assert_eq!(b.list(0, &mut [original; 4]), Err(8));
            assert_eq!(b.snapshot_contains(&original.id), Ok(false));
            assert_eq!(pending_wav_count(&fs), 1);
            fs.fail_open.set(None);
            assert_eq!(first_page(&mut b).start_ms, 133_629);
            assert_eq!(b.manifest_info(&original.id).unwrap().0, digest);
        }
    }

    #[test]
    fn interrupted_index_cleanup_keeps_list_readable_across_batches() {
        use crate::sender::{FsBackend, SnapshotStore};
        for archived in [false, true] {
            let fs = MemFs::new();
            sealed(&fs, 1, 35);
            if archived { rotate_previous_session(&fs).unwrap(); }
            let slot = u32::from(archived);
            for seq in 1..=35 { authorize_reclaim(&fs, slot, seq, 1); }
            fs.files.borrow_mut().retain(|name, _| !name.ends_with(".wav"));
            if archived {
                sealed(&fs, 2, 1);
                fs.fail_remove.set(Some(b"a1_idx_11.bin\0"));
                cleanup_archive_slot_if_empty(&fs, slot);
            } else {
                fs.fail_remove.set(Some(b"idx_11.bin\0"));
                assert_eq!(rotate_previous_session(&fs), Err(StorageError::Io));
            }
            fs.fail_remove.set(None);
            assert_eq!(scan_session_segments(&fs, slot, |_, _| panic!()), Ok(Some([1; 16])));
            if !archived {
                rotate_previous_session(&fs).unwrap();
                sealed(&fs, 2, 1);
            }
            let mut store = SnapshotStore::new();
            let mut b = FsBackend::new(&mut store, &fs, true, 1, 1, None, (0, 0)).with_auto_reclaim(true);
            assert_eq!(first_page(&mut b).session, [2; 16]);
            assert_eq!(pending_wav_count(&fs), 1);
            assert_eq!(next_archive_slot_after(&fs, 0), None);
        }
    }

    #[test]
    fn stale_snapshot_cannot_read_or_reclaim_reused_active_name() {
        use crate::sender::{Backend, FsBackend, SnapshotStore};
        let fs = MemFs::new();
        sealed(&fs, 1, 1);
        let mut store = SnapshotStore::new();
        let mut b = FsBackend::new(&mut store, &fs, true, 1, 1, None, (0, 0)).with_auto_reclaim(true);
        let id = first_page(&mut b).id;
        let hash = b.manifest_info(&id).unwrap().0;
        rotate_previous_session(&fs).unwrap();
        sealed(&fs, 2, 1);
        assert_eq!(b.read_sealed(&id, &hash, 1, 44, &mut [0;2]), Err(5));
        assert_eq!(b.commit(&id, &hash), Err(5));
        assert_eq!(pending_wav_count(&fs), 2);
    }

    #[test]
    fn unexplained_loss_never_produces_a_complete_snapshot() {
        use crate::sender::{FsBackend, SnapshotStore};
        for archived in [false, true] {
            for missing in [2, 3] {
                for auto in [false, true] {
                    let fs = MemFs::new();
                    sealed(&fs, 1, 3);
                    if archived { rotate_previous_session(&fs).unwrap(); }
                    let prefix = if archived { "a1_" } else { "" };
                    fs.files.borrow_mut().remove(&std::format!("{prefix}{missing}.wav")).unwrap();
                    let originals = fs.files.borrow().clone();
                    let mut store = SnapshotStore::new();
                    let mut backend = FsBackend::new(&mut store, &fs, true, 1, 1, None, (0, 0)).with_auto_reclaim(auto);
                    assert_eq!(backend.refresh_snapshot(), Err(8));
                    assert_eq!(*fs.files.borrow(), originals);
                }
            }
        }
    }

    #[test]
    fn unexplained_loss_survives_rotation_and_empty_archive_cleanup() {
        let fs = MemFs::new();
        sealed(&fs, 1, 1);
        let original = fs.files.borrow()["idx_1.bin"].clone();
        fs.remove(b"1.wav\0").unwrap();
        rotate_previous_session(&fs).unwrap();
        sealed(&fs, 2, 1);
        cleanup_archive_slot_if_empty(&fs, 1);
        assert_eq!(fs.files.borrow().get("a1_idx_1.bin"), Some(&original));
        assert_eq!(scan_session_segments(&fs, 1, |_, _| true), Err(IndexError::Corrupt));
    }

    #[test]
    fn unexplained_loss_at_boot_preserves_the_next_unpublished_tail() {
        let fs = MemFs::new();
        sealed(&fs, 1, 1);
        fs.remove(b"1.wav\0").unwrap();
        let meta = SessionMeta { session_id: [1; 16], active_segment: 2, first_frame: 1,
            verified_pcm_len: 4, sample_rate: 16_000, channels: 1 };
        checkpoint_session(&fs, &meta).unwrap();
        fs.files.borrow_mut().insert("open.tmp".into(), alloc::vec![7; 48]);
        assert_eq!(recover_pending_session(&fs), Err(StorageError::Index(IndexError::Corrupt)));
        assert_eq!(fs.files.borrow()["1.bad"], meta.encode());
        assert_eq!(fs.files.borrow()["1.pcm"], [7; 48]);
        assert_eq!(recover_pending_session(&fs), Ok(StartupRecovery::Clean));
    }

    #[test]
    fn reclaim_proof_survives_restart_and_rejects_corruption() {
        use crate::sender::{Backend, FsBackend, SnapshotStore};
        let fs = MemFs::new();
        sealed(&fs, 7, 2);
        let original = fs.files.borrow()["idx_1.bin"].clone();
        let mut store = SnapshotStore::new();
        let mut b = FsBackend::new(&mut store, &fs, true, 1, 1, None, (0, 0)).with_auto_reclaim(true);
        let id = first_page(&mut b).id;
        let digest = b.manifest_info(&id).unwrap().0;
        fs.fail_open.set(Some(b"reclaim.tmp\0"));
        assert_eq!(b.commit(&id, &digest), Err(8));
        assert!(fs.exists(b"1.wav\0"));
        assert_eq!(fs.files.borrow()["idx_1.bin"], original);
        fs.fail_open.set(None);
        fs.fail_remove.set(Some(b"1.wav\0"));
        assert_eq!(b.commit(&id, &digest), Err(8));
        fs.fail_remove.set(None);
        let mut second = SnapshotStore::new();
        let mut retry = FsBackend::new(&mut second, &fs, true, 2, 2, None, (0, 0)).with_auto_reclaim(true);
        assert_eq!(first_page(&mut retry).id, id);
        retry.commit(&id, &digest).unwrap();
        rotate_previous_session(&fs).unwrap();
        let mut third = SnapshotStore::new();
        let mut read = FsBackend::new(&mut third, &fs, true, 3, 3, None, (0, 0));
        assert_eq!(first_page(&mut read).seq, 2);
        let mut files = fs.files.borrow_mut();
        let marked = files.get_mut("a1_idx_1.bin").unwrap();
        assert!(marked.starts_with(&original) && marked.len() > original.len());
        *marked.last_mut().unwrap() ^= 1;
        drop(files);
        assert_eq!(read.refresh_snapshot(), Err(8));
        assert!(fs.exists(b"a1_2.wav\0"));
    }

    #[test]
    fn reclaim_verifies_audio_and_retries_failed_remove() {
        use crate::sender::{Backend, FsBackend, SnapshotStore};
        let fs = MemFs::new();
        sealed(&fs, 1, 1);
        let mut store = SnapshotStore::new();
        let mut b = FsBackend::new(&mut store, &fs, true, 1, 1, None, (0, 0)).with_auto_reclaim(true);
        let id = first_page(&mut b).id;
        let hash = b.manifest_info(&id).unwrap().0;
        fs.files.borrow_mut().get_mut("1.wav").unwrap()[44] ^= 1;
        assert_eq!(b.commit(&id, &hash), Err(5));
        fs.files.borrow_mut().get_mut("1.wav").unwrap()[44] ^= 1;
        fs.fail_remove.set(Some(b"1.wav\0"));
        assert_eq!(b.commit(&id, &hash), Err(8));
        fs.fail_remove.set(None);
        b.commit(&id, &hash).unwrap();
        assert!(!fs.exists(b"1.wav\0"));
        b.commit(&id, &hash).unwrap();
    }

    #[test]
    fn continuous_list_filters_old_archive_before_filling_snapshot() {
        use crate::sender::{Backend, FsBackend, SnapshotStore};
        let fs = MemFs::new();
        sealed(&fs, 1, 32);
        rotate_previous_session(&fs).unwrap();
        sealed(&fs, 2, 1);
        let mut store = SnapshotStore::new();
        let mut b = FsBackend::new(&mut store, &fs, true, 1, 1, None, (0, 0));
        b.set_list_session(Some([2; 16]));
        assert_eq!(first_page(&mut b).session, [2; 16]);
        b.set_list_session(None);
        assert_eq!(first_page(&mut b).session, [1; 16]);
    }

    #[test]
    fn retained_batch_advances_without_reading_audio_during_list() {
        use crate::sender::{Backend, FsBackend, SnapshotStore};
        let fs = MemFs::new();
        sealed(&fs, 1, 33);
        fs.wav_reads.set(0);
        let mut store = SnapshotStore::new();
        let mut b = FsBackend::new(&mut store, &fs, true, 1, 1, None, (0, 0));
        let mut page = [first_page(&mut b); 4];
        assert_eq!(fs.wav_reads.get(), 0);
        let mut cursor = 0;
        loop {
            let (count, next) = b.list(cursor, &mut page).unwrap();
            for e in &page[..count] {
                let hash = b.manifest_info(&e.id).unwrap().0;
                b.commit(&e.id, &hash).unwrap();
            }
            if next == 0 { break; }
            cursor = next;
        }
        assert_eq!(first_page(&mut b).seq, 33);
        assert_eq!(pending_wav_count(&fs), 33);
    }

    #[test]
    fn startup_recovery_commits_unsealed_segment_and_closes_index() {
        let fs = MemFs::new();
        let session_id = [7u8; 16];
        let mut io = FsIndexIo::new(&fs);
        let mut cursor = segment_index::scan(&mut io, session_id, |_, _| {}).unwrap();

        // Write sealed 1.wav (100 frames) and commit to index
        let hdr1 = pcm16_header(16_000, 1, 100).unwrap();
        let mut wav1 = Vec::from(&hdr1[..]);
        wav1.extend(core::iter::repeat(0x11u8).take(200));
        fs.files.borrow_mut().insert(String::from("1.wav"), wav1);
        record_sealed_segment(&fs, &mut cursor, 1, 0, 100, 16_000, 1, REASON_NORMAL).unwrap();

        // Simulate unsealed open.tmp with 50 frames + 1 odd trailing byte
        let mut open = alloc::vec![0u8; 44];
        for i in 0..50u16 {
            open.extend_from_slice(&i.to_le_bytes());
        }
        open.push(0xAA);
        fs.files.borrow_mut().insert(String::from("open.tmp"), open);
        checkpoint_session(
            &fs,
            &SessionMeta {
                session_id,
                active_segment: 2,
                first_frame: 100,
                verified_pcm_len: 101,
                sample_rate: 16_000,
                channels: 1,
            },
        )
        .unwrap();

        // Simulated reboot: recover_pending_session recovers 2.wav + updates SegmentIndex + cleans up
        let res = recover_pending_session(&fs).unwrap();
        assert_eq!(
            res,
            StartupRecovery::Recovered {
                segment: 2,
                frames: 50,
                discarded_tail_bytes: 1,
            }
        );
        assert!(fs.exists(b"2.wav\0"));
        assert!(!fs.exists(OPEN_TMP));
        assert!(!fs.exists(SESSION_FILE));

        let mut io2 = FsIndexIo::new(&fs);
        let mut entries = Vec::new();
        let final_cursor = segment_index::scan(&mut io2, session_id, |_, e| entries.push(e.clone())).unwrap();
        assert_eq!(final_cursor.segment_count(), 2);
        assert_eq!(final_cursor.audio_frames(), 150);
        assert_eq!(final_cursor.end_reason(), Some(REASON_INTERRUPTED));
        assert_eq!(entries.len(), 3);

        // Second boot is clean
        assert_eq!(recover_pending_session(&fs).unwrap(), StartupRecovery::Clean);
    }

    #[test]
    fn startup_recovery_quarantines_corrupt_session_and_truncated_open_tmp_without_panicking() {
        // 1. Truncated session.bin + open.tmp -> MetaCorrupt, both removed, next boot clean.
        let fs = MemFs::new();
        fs.files.borrow_mut().insert(String::from("session.bin"), alloc::vec![0xDE, 0xAD, 0xBE]);
        fs.files.borrow_mut().insert(String::from("open.tmp"), alloc::vec![0x55; 128]);
        assert_eq!(recover_pending_session(&fs), Err(StorageError::MetaCorrupt));
        assert!(!fs.exists(SESSION_FILE));
        assert!(!fs.exists(OPEN_TMP));
        assert_eq!(recover_pending_session(&fs).unwrap(), StartupRecovery::Clean);

        // 2. Garbage 80-byte session.bin (bad magic / SHA-256) -> MetaCorrupt + cleanup.
        fs.files.borrow_mut().insert(String::from("session.bin"), alloc::vec![0x42; 80]);
        fs.files.borrow_mut().insert(String::from("open.tmp"), alloc::vec![0x11; 64]);
        assert_eq!(recover_pending_session(&fs), Err(StorageError::MetaCorrupt));
        assert!(!fs.exists(SESSION_FILE));
        assert!(!fs.exists(OPEN_TMP));
        assert_eq!(recover_pending_session(&fs).unwrap(), StartupRecovery::Clean);

        // 3. Valid session.bin + truncated open.tmp (shorter than 44 + verified_pcm_len) -> Recovery error + cleanup.
        let session_id = [9u8; 16];
        checkpoint_session(
            &fs,
            &SessionMeta {
                session_id,
                active_segment: 1,
                first_frame: 0,
                verified_pcm_len: 200,
                sample_rate: 16_000,
                channels: 1,
            },
        )
        .unwrap();
        fs.files.borrow_mut().insert(String::from("open.tmp"), alloc::vec![0u8; 10]);
        assert!(matches!(recover_pending_session(&fs), Err(StorageError::Recovery(_))));
        assert!(!fs.exists(SESSION_FILE));
        assert!(!fs.exists(OPEN_TMP));
        assert_eq!(recover_pending_session(&fs).unwrap(), StartupRecovery::Clean);

        // 4. Valid session.bin + corrupt idx_1.bin -> Index error + cleanup (no panic).
        let fs2 = MemFs::new();
        checkpoint_session(
            &fs2,
            &SessionMeta {
                session_id,
                active_segment: 2,
                first_frame: 100,
                verified_pcm_len: 100,
                sample_rate: 16_000,
                channels: 1,
            },
        )
        .unwrap();
        fs2.files.borrow_mut().insert(String::from("idx_1.bin"), alloc::vec![0xFF; 156]);
        fs2.files.borrow_mut().insert(String::from("open.tmp"), alloc::vec![0u8; 144]);
        assert_eq!(
            recover_pending_session(&fs2),
            Err(StorageError::Index(IndexError::Corrupt))
        );
        assert!(!fs2.exists(SESSION_FILE));
        assert!(!fs2.exists(OPEN_TMP));

        // 5. Stale open.tmp without session.bin -> cleaned up on startup.
        let fs3 = MemFs::new();
        fs3.files.borrow_mut().insert(String::from("open.tmp"), alloc::vec![0u8; 64]);
        assert_eq!(recover_pending_session(&fs3).unwrap(), StartupRecovery::Clean);
        assert!(!fs3.exists(OPEN_TMP));
    }

    #[test]
    fn startup_recovery_succeeds_after_earlier_segment_was_reclaimed_and_with_stale_scratch() {
        let fs = MemFs::new();
        let session_id = [0x33u8; 16];
        let mut io = FsIndexIo::new(&fs);
        let mut cursor = segment_index::scan(&mut io, session_id, |_, _| {}).unwrap();

        let hdr1 = pcm16_header(16_000, 1, 100).unwrap();
        let mut wav1 = Vec::from(&hdr1[..]);
        wav1.extend(core::iter::repeat(0x22u8).take(200));
        fs.files.borrow_mut().insert(String::from("1.wav"), wav1);
        record_sealed_segment(&fs, &mut cursor, 1, 0, 100, 16_000, 1, REASON_NORMAL).unwrap();

        // Simulate auto_reclaim deleting 1.wav while segment 2 is still recording.
        authorize_reclaim(&fs, 0, 1, 0x33);
        fs.remove(b"1.wav\0").unwrap();
        // Also simulate a stale 2.tmp leftover from a previous crashed recovery.
        fs.files.borrow_mut().insert(String::from("2.tmp"), alloc::vec![0x99; 16]);

        let mut open = alloc::vec![0u8; 44];
        open.extend(core::iter::repeat(0x44u8).take(80)); // 40 frames
        fs.files.borrow_mut().insert(String::from("open.tmp"), open);
        checkpoint_session(
            &fs,
            &SessionMeta {
                session_id,
                active_segment: 2,
                first_frame: 100,
                verified_pcm_len: 80,
                sample_rate: 16_000,
                channels: 1,
            },
        )
        .unwrap();

        let res = recover_pending_session(&fs).unwrap();
        assert_eq!(
            res,
            StartupRecovery::Recovered {
                segment: 2,
                frames: 40,
                discarded_tail_bytes: 0,
            }
        );
        assert!(fs.exists(b"2.wav\0"));
        assert!(!fs.exists(b"2.tmp\0"));
        assert!(!fs.exists(OPEN_TMP));
        assert!(!fs.exists(SESSION_FILE));
        assert_eq!(pending_wav_count(&fs), 1);
    }

    #[test]
    fn rotation_preserves_monotonic_archive_slots_and_cleans_empty_sessions() {
        let fs = MemFs::new();
        let make_wav = |byte: u8| {
            let hdr = pcm16_header(16_000, 1, 16).unwrap();
            let mut w = Vec::from(&hdr[..]);
            w.extend(core::iter::repeat(byte).take(32));
            w
        };

        // Session 1 with 1.wav + idx_1.bin + seg_times.bin
        let s1 = [1u8; 16];
        let mut io = FsIndexIo::new(&fs);
        let mut c1 = segment_index::scan(&mut io, s1, |_, _| {}).unwrap();
        fs.files.borrow_mut().insert(String::from("1.wav"), make_wav(1));
        record_sealed_segment(&fs, &mut c1, 1, 0, 16, 16_000, 1, REASON_NORMAL).unwrap();
        record_segment_time(&fs, 1, 1_700_000_001_000).unwrap();

        // Rotate S1 -> slot 1
        rotate_previous_session(&fs).unwrap();
        assert!(fs.exists(b"a1_1.wav\0"));
        assert!(fs.exists(b"a1_idx_1.bin\0"));
        assert!(fs.exists(b"a1_times.bin\0"));
        assert!(!fs.exists(b"1.wav\0"));
        assert!(!fs.exists(b"idx_1.bin\0"));

        // Session 2 with 1.wav + idx_1.bin
        let s2 = [2u8; 16];
        let mut io2 = FsIndexIo::new(&fs);
        let mut c2 = segment_index::scan(&mut io2, s2, |_, _| {}).unwrap();
        fs.files.borrow_mut().insert(String::from("1.wav"), make_wav(2));
        record_sealed_segment(&fs, &mut c2, 1, 0, 16, 16_000, 1, REASON_NORMAL).unwrap();
        // Rotate S2 -> slot 2
        rotate_previous_session(&fs).unwrap();
        assert!(fs.exists(b"a2_1.wav\0"));
        assert!(fs.exists(b"a2_idx_1.bin\0"));

        // Delete slot 1 wav & cleanup -> slot 1 gone, slot 2 remains
        authorize_reclaim(&fs, 1, 1, 1);
        fs.remove(b"a1_1.wav\0").unwrap();
        cleanup_archive_slot_if_empty(&fs, 1);
        assert!(!fs.exists(b"a1_idx_1.bin\0"));
        assert!(!fs.exists(b"a1_times.bin\0"));
        assert!(fs.exists(b"a2_1.wav\0"));

        // Session 3 -> rotates to slot 3 (> slot 2 so oldest-first order is preserved!)
        let s3 = [3u8; 16];
        let mut io3 = FsIndexIo::new(&fs);
        let mut c3 = segment_index::scan(&mut io3, s3, |_, _| {}).unwrap();
        fs.files.borrow_mut().insert(String::from("1.wav"), make_wav(3));
        record_sealed_segment(&fs, &mut c3, 1, 0, 16, 16_000, 1, REASON_NORMAL).unwrap();
        rotate_previous_session(&fs).unwrap();
        assert!(!fs.exists(b"a1_1.wav\0"));
        assert!(fs.exists(b"a3_1.wav\0"));
        assert_eq!(next_archive_slot_after(&fs, 0), Some(2));
        assert_eq!(next_archive_slot_after(&fs, 2), Some(3));
        assert_eq!(next_archive_slot_after(&fs, 3), None);
        assert_eq!(pending_wav_count(&fs), 2);

        // Session 4 whose wav was already reclaimed -> rotate deletes old idx without archiving!
        let s4 = [4u8; 16];
        let mut io4 = FsIndexIo::new(&fs);
        let mut c4 = segment_index::scan(&mut io4, s4, |_, _| {}).unwrap();
        fs.files.borrow_mut().insert(String::from("1.wav"), make_wav(4));
        record_sealed_segment(&fs, &mut c4, 1, 0, 16, 16_000, 1, REASON_NORMAL).unwrap();
        record_segment_time(&fs, 1, 1_700_000_004_000).unwrap();
        authorize_reclaim(&fs, 0, 1, 4);
        fs.remove(b"1.wav\0").unwrap();
        rotate_previous_session(&fs).unwrap();
        assert!(!fs.exists(b"idx_1.bin\0"));
        assert!(!fs.exists(SEG_TIMES_FILE));
        assert_eq!(next_archive_slot_after(&fs, 3), None);
    }

    #[test]
    fn seg_times_recovers_from_torn_trailing_bytes() {
        let fs = MemFs::new();
        record_segment_time(&fs, 1, 1_700_000_000_000).unwrap();
        // Inject 5 partial garbage bytes simulating a mid-write power loss.
        fs.files.borrow_mut().get_mut("seg_times.bin").unwrap().extend_from_slice(&[0xAA; 5]);
        record_segment_time(&fs, 2, 1_700_000_008_190).unwrap();

        let mut targets = [(1u64, 0u64), (2u64, 0u64), (3u64, 99u64)];
        load_segment_times(&fs, 0, &mut targets).unwrap();
        assert_eq!(targets[0].1, 1_700_000_000_000);
        assert_eq!(targets[1].1, 1_700_000_008_190);
        assert_eq!(targets[2].1, 99);
    }

    #[test]
    fn seg_times_preserves_prior_records_when_write_open_always_truncates() {
        // Simulates Canopus Supervisor `sup_file_open`, which unconditionally passes O_TRUNC
        // whenever FS_WRITE is set.
        struct AlwaysTruncWriteFs(MemFs);
        impl FsOps for AlwaysTruncWriteFs {
            fn exists(&self, path: &[u8]) -> bool { self.0.exists(path) }
            fn open(&self, path: &[u8], flags: u32) -> Result<i32, ()> {
                let effective = if flags & FS_WRITE != 0 {
                    flags | FS_TRUNC
                } else {
                    flags
                };
                self.0.open(path, effective)
            }
            fn read(&self, fd: i32, out: &mut [u8]) -> Result<usize, ()> { self.0.read(fd, out) }
            fn write(&self, fd: i32, data: &[u8]) -> Result<usize, ()> { self.0.write(fd, data) }
            fn seek(&self, fd: i32, offset: u64) -> Result<u64, ()> { self.0.seek(fd, offset) }
            fn size(&self, fd: i32) -> Result<u64, ()> { self.0.size(fd) }
            fn sync(&self, fd: i32) -> Result<(), ()> { self.0.sync(fd) }
            fn close(&self, fd: i32) -> Result<(), ()> { self.0.close(fd) }
            fn rename(&self, old: &[u8], new: &[u8]) -> Result<(), ()> { self.0.rename(old, new) }
            fn remove(&self, path: &[u8]) -> Result<(), ()> { self.0.remove(path) }
            fn has_index_after(&self, seq: u64) -> Result<bool, ()> { self.0.has_index_after(seq) }
            fn for_each_file(&self, visit: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), ()> {
                self.0.for_each_file(visit)
            }
        }

        let fs = AlwaysTruncWriteFs(MemFs::new());
        record_segment_time(&fs, 1, 133_629).unwrap();
        record_segment_time(&fs, 2, 141_819).unwrap();
        record_segment_time(&fs, 3, 150_009).unwrap();

        assert_eq!(fs.0.files.borrow().get("seg_times.bin").unwrap().len(), 36);
        assert!(!fs.exists(b"seg_times.tmp\0"));

        let mut targets = [(1u64, 0u64), (2u64, 0u64), (3u64, 0u64)];
        load_segment_times(&fs, 0, &mut targets).unwrap();
        assert_eq!(targets[0].1, 133_629);
        assert_eq!(targets[1].1, 141_819);
        assert_eq!(targets[2].1, 150_009);
    }

    #[test]
    fn startup_recovery_and_rotation_clean_leftover_seg_times_tmp() {
        let fs = MemFs::new();
        record_segment_time(&fs, 1, 133_629).unwrap();
        // Simulate power cut mid-record_segment_time leaving seg_times.tmp behind.
        fs.files
            .borrow_mut()
            .insert(String::from("seg_times.tmp"), alloc::vec![0x55; 12]);
        assert!(fs.exists(SEG_TIMES_TMP));

        assert_eq!(recover_pending_session(&fs).unwrap(), StartupRecovery::Clean);
        assert!(!fs.exists(SEG_TIMES_TMP));
        let mut targets = [(1u64, 0u64)];
        load_segment_times(&fs, 0, &mut targets).unwrap();
        assert_eq!(targets[0].1, 133_629);

        // Also verify rotate_previous_session cleans leftover seg_times.tmp.
        fs.files
            .borrow_mut()
            .insert(String::from("seg_times.tmp"), alloc::vec![0xAA; 12]);
        rotate_previous_session(&fs).unwrap();
        assert!(!fs.exists(SEG_TIMES_TMP));
    }

    #[test]
    fn rotation_resumes_cleanly_after_mid_rename_crash_without_data_loss() {
        let make_wav = |byte: u8| {
            let hdr = pcm16_header(16_000, 1, 16).unwrap();
            let mut w = Vec::from(&hdr[..]);
            w.extend(core::iter::repeat(byte).take(32));
            w
        };

        // Case 1: Crash after all WAVs renamed to a1_*.wav, BEFORE idx_*.bin and seg_times.bin renamed.
        let fs = MemFs::new();
        let s1 = [0xA1u8; 16];
        let mut io = FsIndexIo::new(&fs);
        let mut c = segment_index::scan(&mut io, s1, |_, _| {}).unwrap();
        fs.files.borrow_mut().insert(String::from("1.wav"), make_wav(1));
        record_sealed_segment(&fs, &mut c, 1, 0, 16, 16_000, 1, REASON_NORMAL).unwrap();
        fs.files.borrow_mut().insert(String::from("2.wav"), make_wav(2));
        record_sealed_segment(&fs, &mut c, 2, 16, 16, 16_000, 1, REASON_NORMAL).unwrap();
        record_segment_time(&fs, 1, 1_700_000_100_000).unwrap();
        record_segment_time(&fs, 2, 1_700_000_200_000).unwrap();

        // Simulate crash mid-rotation: rot.tmp=1 written, 1.wav & 2.wav moved, idx_* still active.
        write_rotate_marker(&fs, 1).unwrap();
        fs.rename(b"1.wav\0", b"a1_1.wav\0").unwrap();
        fs.rename(b"2.wav\0", b"a1_2.wav\0").unwrap();

        // Reboot recovery must complete the rotation instead of deleting idx_*.bin!
        assert_eq!(recover_pending_session(&fs).unwrap(), StartupRecovery::Clean);
        assert!(!fs.exists(ROTATE_TMP));
        assert!(fs.exists(b"a1_1.wav\0"));
        assert!(fs.exists(b"a1_2.wav\0"));
        assert!(fs.exists(b"a1_idx_1.bin\0"));
        assert!(fs.exists(b"a1_idx_2.bin\0"));
        assert!(fs.exists(b"a1_times.bin\0"));
        assert!(!fs.exists(b"idx_1.bin\0"));
        assert!(!fs.exists(SEG_TIMES_FILE));
        let mut found = Vec::new();
        let scanned_sid = scan_session_segments(&fs, 1, |seq, _| {
            found.push(seq);
            true
        })
        .unwrap();
        assert_eq!(scanned_sid, Some(s1));
        assert_eq!(found, alloc::vec![1, 2]);

        // Case 2: Crash halfway through WAV renames (1.wav moved to a2_1.wav, 2.wav still active).
        let s2 = [0xA2u8; 16];
        let mut io2 = FsIndexIo::new(&fs);
        let mut c2 = segment_index::scan(&mut io2, s2, |_, _| {}).unwrap();
        fs.files.borrow_mut().insert(String::from("1.wav"), make_wav(3));
        record_sealed_segment(&fs, &mut c2, 1, 0, 16, 16_000, 1, REASON_NORMAL).unwrap();
        fs.files.borrow_mut().insert(String::from("2.wav"), make_wav(4));
        record_sealed_segment(&fs, &mut c2, 2, 16, 16, 16_000, 1, REASON_NORMAL).unwrap();
        write_rotate_marker(&fs, 2).unwrap();
        fs.rename(b"1.wav\0", b"a2_1.wav\0").unwrap();

        // Calling rotate_previous_session directly resumes slot 2 (does NOT split into slot 3!).
        rotate_previous_session(&fs).unwrap();
        assert!(!fs.exists(ROTATE_TMP));
        assert!(fs.exists(b"a2_1.wav\0"));
        assert!(fs.exists(b"a2_2.wav\0"));
        assert!(fs.exists(b"a2_idx_1.bin\0"));
        assert!(fs.exists(b"a2_idx_2.bin\0"));
        assert!(!fs.exists(b"a3_2.wav\0"));
        let mut found2 = Vec::new();
        assert_eq!(
            scan_session_segments(&fs, 2, |seq, _| {
                found2.push(seq);
                true
            })
            .unwrap(),
            Some(s2)
        );
        assert_eq!(found2, alloc::vec![1, 2]);

        // Case 3: Truncated/corrupt rot.tmp (crash before any rename) is removed safely.
        fs.files.borrow_mut().insert(String::from("rot.tmp"), alloc::vec![0x01, 0x02]);
        rotate_previous_session(&fs).unwrap();
        assert!(!fs.exists(ROTATE_TMP));
    }

    #[test]
    fn rotation_preserves_orphan_active_wav_without_idx_and_frees_active_name() {
        let fs = MemFs::new();
        let hdr = pcm16_header(16_000, 1, 16).unwrap();
        let mut wav = Vec::from(&hdr[..]);
        wav.extend(core::iter::repeat(0x77u8).take(32));
        // Crash after open.tmp -> 1.wav rename, before idx_1.bin was published.
        fs.files.borrow_mut().insert(String::from("1.wav"), wav.clone());
        record_segment_time(&fs, 1, 1_700_000_000_000).unwrap();

        rotate_previous_session(&fs).unwrap();
        assert!(!fs.exists(b"1.wav\0"));
        assert!(!fs.exists(SEG_TIMES_FILE));
        assert_eq!(fs.files.borrow()["a1_1.wav"], wav);
        assert_eq!(pending_wav_count(&fs), 1);
    }

    #[test]
    fn startup_recovery_cleans_stale_idx_tmp_and_handles_already_ended_session() {
        // 1. Stale idx_2.tmp & idx_3.tmp from a crashed publish_new must not block recovery.
        let fs = MemFs::new();
        let sid = [0x55u8; 16];
        let mut io = FsIndexIo::new(&fs);
        let mut cursor = segment_index::scan(&mut io, sid, |_, _| {}).unwrap();
        let hdr1 = pcm16_header(16_000, 1, 100).unwrap();
        let mut wav1 = Vec::from(&hdr1[..]);
        wav1.extend(core::iter::repeat(0x11u8).take(200));
        fs.files.borrow_mut().insert(String::from("1.wav"), wav1);
        record_sealed_segment(&fs, &mut cursor, 1, 0, 100, 16_000, 1, REASON_NORMAL).unwrap();

        let mut open = alloc::vec![0u8; 44];
        open.extend(core::iter::repeat(0x22u8).take(80));
        fs.files.borrow_mut().insert(String::from("open.tmp"), open);
        fs.files.borrow_mut().insert(String::from("idx_2.tmp"), alloc::vec![0xAA; 16]);
        fs.files.borrow_mut().insert(String::from("idx_3.tmp"), alloc::vec![0xBB; 16]);
        checkpoint_session(
            &fs,
            &SessionMeta {
                session_id: sid,
                active_segment: 2,
                first_frame: 100,
                verified_pcm_len: 80,
                sample_rate: 16_000,
                channels: 1,
            },
        )
        .unwrap();

        let rec = recover_pending_session(&fs).unwrap();
        assert_eq!(
            rec,
            StartupRecovery::Recovered {
                segment: 2,
                frames: 40,
                discarded_tail_bytes: 0,
            }
        );
        assert!(fs.exists(b"2.wav\0"));
        assert!(!fs.exists(b"idx_2.tmp\0"));
        assert!(!fs.exists(b"idx_3.tmp\0"));

        // 2. Crash after finalize_session appended End but before removing session.bin + open.tmp.
        let mut open2 = alloc::vec![0u8; 44];
        open2.extend(core::iter::repeat(0x33u8).take(80));
        fs.files.borrow_mut().insert(String::from("open.tmp"), open2);
        checkpoint_session(
            &fs,
            &SessionMeta {
                session_id: sid,
                active_segment: 3,
                first_frame: 140,
                verified_pcm_len: 80,
                sample_rate: 16_000,
                channels: 1,
            },
        )
        .unwrap();

        assert_eq!(
            recover_pending_session(&fs).unwrap(),
            StartupRecovery::ClosedWithoutOpenTail
        );
        assert!(!fs.exists(b"3.wav\0"));
        assert_eq!(fs.files.borrow()["1.pcm"].len(), 44 + 80);
        assert!(!fs.exists(OPEN_TMP));
        assert!(!fs.exists(SESSION_FILE));
    }

    #[test]
    fn fallback_without_for_each_file_handles_archive_slot_gaps_and_rotation() {
        struct NoDirFs(MemFs);
        impl FsOps for NoDirFs {
            fn probe_only(&self) -> bool { true }
            fn exists(&self, path: &[u8]) -> bool { self.0.exists(path) }
            fn open(&self, path: &[u8], flags: u32) -> Result<i32, ()> { self.0.open(path, flags) }
            fn read(&self, fd: i32, out: &mut [u8]) -> Result<usize, ()> { self.0.read(fd, out) }
            fn write(&self, fd: i32, data: &[u8]) -> Result<usize, ()> { self.0.write(fd, data) }
            fn seek(&self, fd: i32, offset: u64) -> Result<u64, ()> { self.0.seek(fd, offset) }
            fn size(&self, fd: i32) -> Result<u64, ()> { self.0.size(fd) }
            fn sync(&self, fd: i32) -> Result<(), ()> { self.0.sync(fd) }
            fn close(&self, fd: i32) -> Result<(), ()> { self.0.close(fd) }
            fn rename(&self, old: &[u8], new: &[u8]) -> Result<(), ()> { self.0.rename(old, new) }
            fn remove(&self, path: &[u8]) -> Result<(), ()> { self.0.remove(path) }
            fn has_index_after(&self, seq: u64) -> Result<bool, ()> { self.0.has_index_after(seq) }
            // Intentionally uses default `for_each_file` returning `Err(())`!
        }

        let fs = NoDirFs(MemFs::new());
        let make_wav = |byte: u8| {
            let hdr = pcm16_header(16_000, 1, 16).unwrap();
            let mut w = Vec::from(&hdr[..]);
            w.extend(core::iter::repeat(byte).take(32));
            w
        };

        // Session 1 -> slot 1, Session 2 -> slot 2.
        for (sid_b, wav_b) in [(1u8, 0x10u8), (2u8, 0x20u8)] {
            let mut io = FsIndexIo::new(&fs);
            let mut c = segment_index::scan(&mut io, [sid_b; 16], |_, _| {}).unwrap();
            fs.0.files.borrow_mut().insert(String::from("1.wav"), make_wav(wav_b));
            record_sealed_segment(&fs, &mut c, 1, 0, 16, 16_000, 1, REASON_NORMAL).unwrap();
            rotate_previous_session(&fs).unwrap();
        }
        assert_eq!(pending_wav_count(&fs), 2);
        assert_eq!(next_archive_slot_after(&fs, 0), Some(1));
        assert_eq!(next_archive_slot_after(&fs, 1), Some(2));

        // Reclaim and clean slot 1, leaving a gap before slot 2.
        authorize_reclaim(&fs, 1, 1, 1);
        fs.remove(b"a1_1.wav\0").unwrap();
        cleanup_archive_slot_if_empty(&fs, 1);
        assert!(!fs.exists(b"a1_idx_1.bin\0"));

        // Fallback must still see slot 2 across the gap!
        assert_eq!(pending_wav_count(&fs), 1);
        assert_eq!(next_archive_slot_after(&fs, 0), Some(2));

        // Session 3 must rotate to slot 3 (> slot 2) to preserve oldest-first ordering!
        let mut io3 = FsIndexIo::new(&fs);
        let mut c3 = segment_index::scan(&mut io3, [3u8; 16], |_, _| {}).unwrap();
        fs.0.files.borrow_mut().insert(String::from("1.wav"), make_wav(0x30));
        record_sealed_segment(&fs, &mut c3, 1, 0, 16, 16_000, 1, REASON_NORMAL).unwrap();
        rotate_previous_session(&fs).unwrap();
        assert!(fs.exists(b"a3_1.wav\0"));
        assert!(!fs.exists(b"a1_1.wav\0"));
        assert_eq!(pending_wav_count(&fs), 2);
        assert_eq!(next_archive_slot_after(&fs, 0), Some(2));
        assert_eq!(next_archive_slot_after(&fs, 2), Some(3));
    }

    #[test]
    fn adpcm2_and_8k_session_meta_and_dri2_index_roundtrip() {
        let fs = MemFs::new();
        for sr in [8_000u32, 16_000u32] {
            let meta = SessionMeta {
                session_id: [0xAB; 16],
                active_segment: 1,
                first_frame: 0,
                verified_pcm_len: 136,
                sample_rate: sr,
                channels: 1,
            };
            assert_eq!(SessionMeta::decode(&meta.encode()).unwrap(), meta);
        }

        // Write a 2-block 0x5A32 ADPCM2 WAV (512 samples @ 8kHz = 64ms, 44 + 136 = 180 bytes).
        let mut wav = crate::adpcm2::adpcm2_wav_header(136).to_vec();
        wav.extend(core::iter::repeat(0u8).take(136));
        fs.files.borrow_mut().insert(String::from("1.wav"), wav.clone());

        let mut io = FsIndexIo::new(&fs);
        let mut cursor = segment_index::scan(&mut io, [0x42; 16], |_, _| {}).unwrap();
        record_sealed_segment(&fs, &mut cursor, 1, 0, 512, 8_000, 1, REASON_NORMAL).unwrap();

        let mut seen = 0usize;
        let scanned = scan_session_records(&fs, 0, true, |_, _, _, rec| {
            assert_eq!(rec.sample_rate, 8_000);
            assert_eq!(rec.frames, 512);
            assert_eq!(rec.bytes, wav.len() as u64);
            seen += 1;
            true
        });
        assert!(scanned.is_ok());
        assert_eq!(seen, 1);
    }

    #[test]
    fn list_and_delete_sealed_segments_preserves_index_and_cleans_archive() {
        let fs = MemFs::new();
        let make_wav = |byte: u8| {
            let hdr = pcm16_header(16_000, 1, 16).unwrap();
            let mut w = Vec::from(&hdr[..]);
            w.extend(core::iter::repeat(byte).take(32));
            w
        };
        // Archived slot 1 with 1 segment
        let mut io1 = FsIndexIo::new(&fs);
        let mut c1 = segment_index::scan(&mut io1, [1; 16], |_, _| {}).unwrap();
        fs.files.borrow_mut().insert(String::from("1.wav"), make_wav(0x11));
        record_sealed_segment(&fs, &mut c1, 1, 0, 16, 16_000, 1, REASON_NORMAL).unwrap();
        record_segment_time(&fs, 1, 1_700_000_001_000).unwrap();
        rotate_previous_session(&fs).unwrap();

        // Active session with 2 segments
        let mut io2 = FsIndexIo::new(&fs);
        let mut c2 = segment_index::scan(&mut io2, [2; 16], |_, _| {}).unwrap();
        fs.files.borrow_mut().insert(String::from("1.wav"), make_wav(0x22));
        record_sealed_segment(&fs, &mut c2, 1, 0, 16, 16_000, 1, REASON_NORMAL).unwrap();
        record_segment_time(&fs, 1, 1_700_000_002_000).unwrap();
        fs.files.borrow_mut().insert(String::from("2.wav"), make_wav(0x33));
        record_sealed_segment(&fs, &mut c2, 2, 16, 16, 16_000, 1, REASON_NORMAL).unwrap();
        record_segment_time(&fs, 2, 1_700_000_003_000).unwrap();

        let mut items = [SegmentItem::empty(); 8];
        let n = list_sealed_segments(&fs, &mut items);
        assert_eq!(n, 3);
        assert_eq!(items[0].archive_slot, 1);
        assert_eq!(items[0].start_ms, 1_700_000_001_000);
        assert_eq!(items[1].archive_slot, 0);
        assert_eq!(items[1].seg_ordinal, 1);
        assert_eq!(items[2].archive_slot, 0);
        assert_eq!(items[2].seg_ordinal, 2);

        // Delete archived segment and first active segment
        delete_sealed_segment(&fs, &items[0]).unwrap();
        delete_sealed_segment(&fs, &items[1]).unwrap();
        assert!(!fs.exists(b"a1_1.wav\0"));
        assert!(!fs.exists(b"a1_idx_1.bin\0")); // Empty archive slot cleaned up
        assert!(!fs.exists(b"1.wav\0"));
        assert!(fs.exists(b"2.wav\0"));
        assert_eq!(pending_wav_count(&fs), 1);

        // Remaining active segment still passes full DRI2 scan cleanly
        let n2 = list_sealed_segments(&fs, &mut items);
        assert_eq!(n2, 1);
        assert_eq!(items[0].seg_ordinal, 2);
        assert_eq!(items[0].archive_slot, 0);
    }
}
