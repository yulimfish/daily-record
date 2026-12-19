//! Crash-safe persistent Watch configuration (`config.bin`) over Canopus FS v1.
//!
//! Binary layout (16 bytes, little-endian):
//! - `[0..4]`  : magic `b"DRC1"`
//! - `[4]`     : format version (`1`)
//! - `[5]`     : flags bitmask (sleep = 1, reclaim = 2, explicit opt-in = 4)
//! - `[6..12]` : reserved zero bytes
//! - `[12..16]`: IEEE 802.3 CRC32 over `[0..12]`

use crate::storage::{read_exact_file, write_atomic_replace, FsOps};

pub const CONFIG_FILE: &[u8] = b"config.bin\0";
pub const CONFIG_TMP: &[u8] = b"config.tmp\0";
pub const CONFIG_MAGIC: [u8; 4] = *b"DRC1";
pub const CONFIG_VERSION: u8 = 1;
pub const CONFIG_LEN: usize = 16;

pub const BIT_SLEEP_PAUSE_EXP: u8 = 1 << 0;
pub const BIT_AUTO_FREE: u8 = 1 << 1;
// Older builds wrote BIT_AUTO_FREE when saving unrelated settings by default.
const BIT_AUTO_FREE_CONFIRMED: u8 = 1 << 2;
/// Set when user explicitly disables firmware update space reservation (ON by default).
pub const BIT_OTA_RESERVE_DISABLED: u8 = 1 << 3;
/// Set when user selects 8 kHz standard/eco recording quality (16 kHz high by default).
pub const BIT_QUALITY_8K: u8 = 1 << 4;
/// Set when user selects 8 kHz long-duration 2-bit ADPCM (~8.2h per 60 MiB).
pub const BIT_QUALITY_LONG: u8 = 1 << 5;
/// Set when user selects 16 kHz long-duration 2-bit ADPCM (~4.1h per 60 MiB).
pub const BIT_QUALITY_LONG16: u8 = 1 << 6;
const RECLAIM_FLAGS: u8 = BIT_AUTO_FREE | BIT_AUTO_FREE_CONFIRMED;
const KNOWN_FLAGS_MASK: u8 = BIT_SLEEP_PAUSE_EXP
    | RECLAIM_FLAGS
    | BIT_OTA_RESERVE_DISABLED
    | BIT_QUALITY_8K
    | BIT_QUALITY_LONG
    | BIT_QUALITY_LONG16;

/// Recording audio quality preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RecordingQuality {
    /// 16 kHz mono PCM16 (~32 KB/s, clear voice, default).
    High16k = 0,
    /// 8 kHz mono PCM16 (~16 KB/s, 2x longer storage).
    Standard8k = 1,
    /// 8 kHz mono 2-bit ADPCM (~2.125 KB/s, ~8.2h per 60 MiB).
    Long8k = 2,
    /// 16 kHz mono 2-bit ADPCM (~4.25 KB/s, ~4.1h per 60 MiB).
    Long16k = 3,
}

impl RecordingQuality {
    pub const fn sample_rate_hz(self) -> u16 {
        match self {
            Self::High16k | Self::Long16k => 16_000,
            Self::Standard8k | Self::Long8k => 8_000,
        }
    }

    pub const fn bytes_per_sec(self) -> u64 {
        match self {
            Self::High16k => 32_000,
            Self::Standard8k => 16_000,
            Self::Long8k => crate::adpcm2::ADPCM2_BYTES_PER_SEC as u64,
            Self::Long16k => crate::adpcm2::ADPCM2_16K_BYTES_PER_SEC as u64,
        }
    }

    pub const fn is_compressed(self) -> bool {
        matches!(self, Self::Long8k | Self::Long16k)
    }

    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Standard8k,
            2 => Self::Long8k,
            3 => Self::Long16k,
            _ => Self::High16k,
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::High16k => Self::Long16k,
            Self::Long16k => Self::Standard8k,
            Self::Standard8k => Self::Long8k,
            Self::Long8k => Self::High16k,
        }
    }
}

/// Persistent Watch runtime configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchConfig {
    /// Experimental: pause recording while firmware reports sleeping. OFF by default.
    pub sleep_pause_experimental: bool,
    /// Reclaim a segment after verified plugin commit only with explicit opt-in.
    pub auto_free_after_sync: bool,
    /// Reserve ~2.5x Q66 firmware package size for OTA updates. ON by default.
    pub ota_reserve_enabled: bool,
    /// Recording sample rate / quality preset. 16 kHz by default.
    pub recording_quality: RecordingQuality,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self::default_config()
    }
}

impl WatchConfig {
    pub const fn default_config() -> Self {
        Self {
            sleep_pause_experimental: false,
            auto_free_after_sync: true,
            ota_reserve_enabled: true,
            recording_quality: RecordingQuality::High16k,
        }
    }

    pub fn encode(&self) -> [u8; CONFIG_LEN] {
        let mut buf = [0u8; CONFIG_LEN];
        buf[0..4].copy_from_slice(&CONFIG_MAGIC);
        buf[4] = CONFIG_VERSION;
        let mut flags = 0u8;
        if self.sleep_pause_experimental {
            flags |= BIT_SLEEP_PAUSE_EXP;
        }
        if self.auto_free_after_sync {
            flags |= RECLAIM_FLAGS;
        }
        if !self.ota_reserve_enabled {
            flags |= BIT_OTA_RESERVE_DISABLED;
        }
        match self.recording_quality {
            RecordingQuality::High16k => {}
            RecordingQuality::Standard8k => flags |= BIT_QUALITY_8K,
            RecordingQuality::Long8k => flags |= BIT_QUALITY_LONG,
            RecordingQuality::Long16k => flags |= BIT_QUALITY_LONG16,
        }
        buf[5] = flags;
        // buf[6..12] remain 0 (reserved)
        let crc = crc32_ieee(&buf[0..12]);
        buf[12..16].copy_from_slice(&crc.to_le_bytes());
        buf
    }

    pub fn decode(buf: &[u8; CONFIG_LEN]) -> Result<Self, ()> {
        if buf[0..4] != CONFIG_MAGIC {
            return Err(());
        }
        if buf[4] != CONFIG_VERSION {
            return Err(());
        }
        let flags = buf[5];
        if flags & !KNOWN_FLAGS_MASK != 0 {
            return Err(());
        }
        if buf[6..12] != [0u8; 6] {
            return Err(());
        }
        let expected_crc = crc32_ieee(&buf[0..12]);
        let stored_crc = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]);
        if stored_crc != expected_crc {
            return Err(());
        }
        Ok(Self {
            sleep_pause_experimental: (flags & BIT_SLEEP_PAUSE_EXP) != 0,
            auto_free_after_sync: (flags & RECLAIM_FLAGS) == RECLAIM_FLAGS,
            ota_reserve_enabled: (flags & BIT_OTA_RESERVE_DISABLED) == 0,
            recording_quality: if (flags & BIT_QUALITY_LONG16) != 0 {
                RecordingQuality::Long16k
            } else if (flags & BIT_QUALITY_LONG) != 0 {
                RecordingQuality::Long8k
            } else if (flags & BIT_QUALITY_8K) != 0 {
                RecordingQuality::Standard8k
            } else {
                RecordingQuality::High16k
            },
        })
    }

    /// Loads `config.bin`, safely returning `WatchConfig::default()` if missing or corrupt.
    pub fn load<F: FsOps>(fs: &F) -> Self {
        if !fs.exists(CONFIG_FILE) {
            return Self::default();
        }
        let Ok(raw) = read_exact_file::<F, CONFIG_LEN>(fs, CONFIG_FILE) else {
            return Self::default();
        };
        Self::decode(&raw).unwrap_or_default()
    }

    /// Atomically persists configuration via `config.tmp` -> `config.bin`.
    pub fn save<F: FsOps>(&self, fs: &F) -> Result<(), ()> {
        let encoded = self.encode();
        write_atomic_replace(fs, CONFIG_TMP, CONFIG_FILE, &encoded)
    }
}

/// Computes IEEE 802.3 CRC-32 (polynomial `0xEDB88320`, reflected).
pub fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use canopus_abi::{FS_CREATE, FS_TRUNC};
    use core::cell::RefCell;
    use std::collections::BTreeMap;
    use std::string::String;
    use std::vec::Vec;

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

        fn put_raw(&self, path: &[u8], bytes: &[u8]) {
            self.files.borrow_mut().insert(Self::key(path), bytes.to_vec());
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

        fn sync(&self, _fd: i32) -> Result<(), ()> {
            Ok(())
        }

        fn close(&self, fd: i32) -> Result<(), ()> {
            self.fds.borrow_mut().remove(&fd).map(|_| ()).ok_or(())
        }

        fn rename(&self, old: &[u8], new: &[u8]) -> Result<(), ()> {
            let mut files = self.files.borrow_mut();
            let data = files.remove(&Self::key(old)).ok_or(())?;
            files.insert(Self::key(new), data);
            Ok(())
        }

        fn remove(&self, path: &[u8]) -> Result<(), ()> {
            self.files.borrow_mut().remove(&Self::key(path)).map(|_| ()).ok_or(())
        }

        fn has_index_after(&self, _seq: u64) -> Result<bool, ()> {
            Ok(false)
        }
    }

    #[test]
    fn crc32_ieee_matches_standard_vectors() {
        assert_eq!(crc32_ieee(b""), 0x0000_0000);
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn default_config_values_match_requirements() {
        let def = WatchConfig::default();
        assert!(!def.sleep_pause_experimental);
        assert!(def.auto_free_after_sync);
        assert!(def.ota_reserve_enabled);
    }

    #[test]
    fn legacy_default_does_not_authorize_reclamation() {
        let mut raw = WatchConfig::default().encode();
        raw[5] = BIT_SLEEP_PAUSE_EXP | BIT_AUTO_FREE;
        let crc = crc32_ieee(&raw[..12]);
        raw[12..].copy_from_slice(&crc.to_le_bytes());
        let decoded = WatchConfig::decode(&raw).unwrap();
        assert!(decoded.sleep_pause_experimental);
        assert!(!decoded.auto_free_after_sync);
    }

    #[test]
    fn encode_decode_roundtrip_all_combinations() {
        for sleep_pause in [false, true] {
            for auto_free in [false, true] {
                for ota_reserve in [false, true] {
                    for quality in [
                        RecordingQuality::High16k,
                        RecordingQuality::Standard8k,
                        RecordingQuality::Long8k,
                    ] {
                        let cfg = WatchConfig {
                            sleep_pause_experimental: sleep_pause,
                            auto_free_after_sync: auto_free,
                            ota_reserve_enabled: ota_reserve,
                            recording_quality: quality,
                        };
                        let raw = cfg.encode();
                        assert_eq!(&raw[0..4], b"DRC1");
                        assert_eq!(raw[4], 1);
                        assert_eq!(&raw[6..12], &[0u8; 6]);
                        assert_eq!(WatchConfig::decode(&raw), Ok(cfg));
                    }
                }
            }
        }
    }

    #[test]
    fn decode_rejects_corrupt_fields_and_crc() {
        let base = WatchConfig {
            sleep_pause_experimental: true,
            auto_free_after_sync: false,
            ota_reserve_enabled: true,
            recording_quality: RecordingQuality::High16k,
        }
        .encode();

        // Corrupt CRC
        let mut bad_crc = base;
        bad_crc[15] ^= 0x01;
        assert_eq!(WatchConfig::decode(&bad_crc), Err(()));

        // Corrupt payload byte without updating CRC
        let mut bad_payload = base;
        bad_payload[5] ^= BIT_AUTO_FREE;
        assert_eq!(WatchConfig::decode(&bad_payload), Err(()));

        // Bad magic with valid CRC
        let mut bad_magic = base;
        bad_magic[0] = b'X';
        let c = crc32_ieee(&bad_magic[0..12]);
        bad_magic[12..16].copy_from_slice(&c.to_le_bytes());
        assert_eq!(WatchConfig::decode(&bad_magic), Err(()));

        // Bad version with valid CRC
        let mut bad_ver = base;
        bad_ver[4] = 2;
        let c = crc32_ieee(&bad_ver[0..12]);
        bad_ver[12..16].copy_from_slice(&c.to_le_bytes());
        assert_eq!(WatchConfig::decode(&bad_ver), Err(()));

        // Unknown flag bit with valid CRC
        let mut bad_flag = base;
        bad_flag[5] |= 0x80;
        let c = crc32_ieee(&bad_flag[0..12]);
        bad_flag[12..16].copy_from_slice(&c.to_le_bytes());
        assert_eq!(WatchConfig::decode(&bad_flag), Err(()));

        // Non-zero reserved byte with valid CRC
        let mut bad_res = base;
        bad_res[8] = 1;
        let c = crc32_ieee(&bad_res[0..12]);
        bad_res[12..16].copy_from_slice(&c.to_le_bytes());
        assert_eq!(WatchConfig::decode(&bad_res), Err(()));
    }

    #[test]
    fn fs_save_load_roundtrip_and_corrupt_fallback() {
        let fs = MemFs::new();

        // Missing file -> default
        assert_eq!(WatchConfig::load(&fs), WatchConfig::default());

        // Save custom config and reload
        let custom = WatchConfig {
            sleep_pause_experimental: true,
            auto_free_after_sync: false,
            ota_reserve_enabled: false,
            recording_quality: RecordingQuality::Standard8k,
        };
        custom.save(&fs).unwrap();
        assert!(fs.exists(CONFIG_FILE));
        assert!(!fs.exists(CONFIG_TMP));
        assert_eq!(WatchConfig::load(&fs), custom);

        // Overwrite with stale config.tmp present
        fs.put_raw(CONFIG_TMP, b"stale");
        let updated = WatchConfig {
            sleep_pause_experimental: false,
            auto_free_after_sync: false,
            ota_reserve_enabled: true,
            recording_quality: RecordingQuality::High16k,
        };
        updated.save(&fs).unwrap();
        assert!(!fs.exists(CONFIG_TMP));
        assert_eq!(WatchConfig::load(&fs), updated);

        // Corrupt CRC on disk -> safely returns default without panicking
        let mut corrupt = updated.encode();
        corrupt[12] ^= 0xFF;
        fs.put_raw(CONFIG_FILE, &corrupt);
        assert_eq!(WatchConfig::load(&fs), WatchConfig::default());

        // Truncated file -> safely returns default
        fs.put_raw(CONFIG_FILE, &corrupt[..7]);
        assert_eq!(WatchConfig::load(&fs), WatchConfig::default());

        // Oversized file -> safely returns default
        fs.put_raw(CONFIG_FILE, &[0u8; 32]);
        assert_eq!(WatchConfig::load(&fs), WatchConfig::default());

        // Empty 0-byte file -> safely returns default
        fs.put_raw(CONFIG_FILE, &[]);
        assert_eq!(WatchConfig::load(&fs), WatchConfig::default());
    }

    #[test]
    fn failed_save_does_not_corrupt_existing_config() {
        struct FailRenameFs {
            inner: MemFs,
            fail_rename: RefCell<bool>,
        }
        impl FsOps for FailRenameFs {
            fn exists(&self, path: &[u8]) -> bool { self.inner.exists(path) }
            fn open(&self, path: &[u8], flags: u32) -> Result<i32, ()> { self.inner.open(path, flags) }
            fn read(&self, fd: i32, out: &mut [u8]) -> Result<usize, ()> { self.inner.read(fd, out) }
            fn write(&self, fd: i32, data: &[u8]) -> Result<usize, ()> { self.inner.write(fd, data) }
            fn seek(&self, fd: i32, offset: u64) -> Result<u64, ()> { self.inner.seek(fd, offset) }
            fn size(&self, fd: i32) -> Result<u64, ()> { self.inner.size(fd) }
            fn sync(&self, fd: i32) -> Result<(), ()> { self.inner.sync(fd) }
            fn close(&self, fd: i32) -> Result<(), ()> { self.inner.close(fd) }
            fn rename(&self, old: &[u8], new: &[u8]) -> Result<(), ()> {
                if *self.fail_rename.borrow() {
                    return Err(());
                }
                self.inner.rename(old, new)
            }
            fn remove(&self, path: &[u8]) -> Result<(), ()> { self.inner.remove(path) }
            fn has_index_after(&self, seq: u64) -> Result<bool, ()> { self.inner.has_index_after(seq) }
        }

        let fs = FailRenameFs {
            inner: MemFs::new(),
            fail_rename: RefCell::new(false),
        };
        let initial = WatchConfig {
            sleep_pause_experimental: true,
            auto_free_after_sync: false,
            ota_reserve_enabled: true,
            recording_quality: RecordingQuality::High16k,
        };
        initial.save(&fs).unwrap();
        assert_eq!(WatchConfig::load(&fs), initial);

        // Simulate crash/IO error before rename completes: existing config.bin remains intact.
        *fs.fail_rename.borrow_mut() = true;
        let next = WatchConfig {
            sleep_pause_experimental: false,
            auto_free_after_sync: true,
            ota_reserve_enabled: false,
            recording_quality: RecordingQuality::Standard8k,
        };
        assert!(next.save(&fs).is_err());
        assert_eq!(WatchConfig::load(&fs), initial);
    }
}
