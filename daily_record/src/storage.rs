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
const SESSION_MAGIC: [u8; 4] = *b"DRS1";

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
                if rc == 0 {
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
    let rest = name.strip_prefix(b"idx_")?.strip_suffix(b".bin")?;
    if rest.is_empty() {
        return None;
    }
    let mut val = 0u64;
    for &b in rest {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(u64::from(b - b'0'))?;
    }
    Some(val)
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
        if active_segment == 0 || sample_rate == 0 || channels == 0 {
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
    let fd = fs.open(path, FS_READ)?;
    let Ok(sz) = fs.size(fd) else {
        let _ = fs.close(fd);
        return Err(());
    };
    if sz != N as u64 {
        let _ = fs.close(fd);
        return Err(());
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
    Ok(buf)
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
            let _ = self.fs.close(fd);
            return Err(());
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
            if self.fs.size(fd)? != self.scratch_written {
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

/// Runs on module `activate`: if a prior session left `session.bin` (and optional `open.tmp`),
/// recovers any verified PCM prefix into `<active_segment>.wav`, commits it to `SegmentIndex`,
/// appends `End { REASON_INTERRUPTED }`, and cleans up `open.tmp` + `session.bin`.
pub fn recover_pending_session<F: FsOps>(fs: &F) -> Result<StartupRecovery, StorageError> {
    if !fs.exists(SESSION_FILE) {
        return Ok(StartupRecovery::Clean);
    }
    let raw = read_exact_file::<F, 80>(fs, SESSION_FILE).map_err(|_| StorageError::MetaCorrupt)?;
    let meta = SessionMeta::decode(&raw).map_err(|_| StorageError::MetaCorrupt)?;

    let mut idx_io = FsIndexIo::new(fs);
    let mut cursor =
        segment_index::scan(&mut idx_io, meta.session_id, |_, _| {}).map_err(StorageError::Index)?;

    let frame_bytes = u64::from(meta.channels) * 2;
    let outcome = if fs.exists(OPEN_TMP) && meta.verified_pcm_len >= frame_bytes {
        let mut rec_io = FsRecoveryIo::new(fs, meta.active_segment, 44, meta.verified_pcm_len);
        let Recovered {
            frames,
            discarded_tail_bytes,
            sha256,
        } = recover_pcm(&mut rec_io, meta.sample_rate, meta.channels)
            .map_err(StorageError::Recovery)?;

        if cursor.segment_count() < u64::from(meta.active_segment) {
            let record = SegmentRecord {
                first_frame: meta.first_frame,
                frames,
                sample_rate: meta.sample_rate,
                channels: meta.channels,
                bytes: 44 + frames * frame_bytes,
                sha256,
                reason: REASON_INTERRUPTED,
            };
            segment_index::append_segment(&mut idx_io, &mut cursor, &record)
                .map_err(StorageError::Index)?;
        }
        StartupRecovery::Recovered {
            segment: meta.active_segment,
            frames,
            discarded_tail_bytes,
        }
    } else {
        StartupRecovery::ClosedWithoutOpenTail
    };

    if cursor.end_reason().is_none() {
        segment_index::append_end(&mut idx_io, &mut cursor, REASON_INTERRUPTED)
            .map_err(StorageError::Index)?;
    }
    if fs.exists(OPEN_TMP) {
        fs.remove(OPEN_TMP).map_err(|_| StorageError::Io)?;
    }
    fs.remove(SESSION_FILE).map_err(|_| StorageError::Io)?;
    Ok(outcome)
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
    }

    impl MemFs {
        fn new() -> Self {
            Self {
                files: RefCell::new(BTreeMap::new()),
                fds: RefCell::new(BTreeMap::new()),
                next_fd: RefCell::new(3),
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
            self.fds.borrow_mut().remove(&fd).map(|_| ()).ok_or(())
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
}
