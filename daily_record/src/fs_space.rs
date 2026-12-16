//! Direct Q66CN 4.100.179 NuttX `statfs("/data")` free-space query.
//!
//! Implemented strictly inside `daily_record` without extending upstream Canopus FS v1.
//! Live-verified on Mirage Q66CN 4.100.179:
//! - `statfs` entry `0x0C33_DB00` (Thumb callable `0x0C33_DB01`), prologue `0x41F0_E92D`
//! - `sizeof(struct statfs) == 64`
//! - `/data` is LittleFS (`f_type = 0x5941_FF53`, `f_bsize = 131_072`, `f_blocks = 1024`)

use daily_record_core::recording::DEFAULT_SEGMENT_BUDGET_BYTES;

/// Experimental reserve `R` from `DESIGN.md` (8 MiB).
pub const DEFAULT_RESERVE_BYTES: u64 = 8 * 1024 * 1024;
/// Low-space warning threshold `8 * B` (2 MiB).
pub const LOW_SPACE_WARN_BYTES: u64 = 8 * DEFAULT_SEGMENT_BUDGET_BYTES;
/// Hard stop threshold `B` (256 KiB).
pub const STOP_THRESHOLD_BYTES: u64 = DEFAULT_SEGMENT_BUDGET_BYTES;

pub mod q66cn_179 {
    pub const TARGET_ID: &str = "xiaomi-band-11-4.100.179";
    pub const FLASH_DATA_DELTA: usize = 0x2000_0000;
    pub const STATFS_ENTRY: usize = 0x0C33_DB00;
    pub const STATFS_PROLOGUE: u32 = 0x41F0_E92D;
    pub const LITTLEFS_SUPER_MAGIC: u32 = 0x5941_FF53;
    pub const DATA_MOUNT: &[u8] = b"/data\0";
}

/// Verified 64-byte NuttX `struct statfs` layout on Q66CN 4.100.179.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NuttxStatFs {
    pub f_type: u32,
    pub f_namelen: u32,
    pub f_bsize: u32,
    pub _pad: u32,
    pub f_blocks: u64,
    pub f_bfree: u64,
    pub f_bavail: u64,
    pub f_files: u64,
    pub f_ffree: u64,
    pub _fsid: [u32; 2],
}

const _: () = assert!(core::mem::size_of::<NuttxStatFs>() == 64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpaceReport {
    pub block_size: u32,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub avail_bytes: u64,
}

impl SpaceReport {
    pub fn from_statfs(s: &NuttxStatFs) -> Option<Self> {
        if s.f_type != q66cn_179::LITTLEFS_SUPER_MAGIC || s.f_bsize == 0
            || s.f_blocks == 0 || s.f_bfree > s.f_blocks || s.f_bavail > s.f_bfree
        {
            return None;
        }
        let bsize = u64::from(s.f_bsize);
        Some(Self {
            block_size: s.f_bsize,
            total_bytes: s.f_blocks.checked_mul(bsize)?,
            free_bytes: s.f_bfree.checked_mul(bsize)?,
            avail_bytes: s.f_bavail.checked_mul(bsize)?,
        })
    }

    /// Net available budget `A = F - R - Q` (clamped at 0).
    pub fn net_available(&self, reserve_bytes: u64, queued_bytes: u64) -> u64 {
        self.avail_bytes
            .saturating_sub(reserve_bytes)
            .saturating_sub(queued_bytes)
    }

    pub fn is_low_space(&self, reserve_bytes: u64, queued_bytes: u64) -> bool {
        self.net_available(reserve_bytes, queued_bytes) <= LOW_SPACE_WARN_BYTES
    }

    pub fn can_accept_segment(&self, reserve_bytes: u64, queued_bytes: u64) -> bool {
        self.net_available(reserve_bytes, queued_bytes) >= STOP_THRESHOLD_BYTES
    }
}

pub trait SpaceQuery {
    fn query_data_space(&self) -> Option<SpaceReport>;
}

pub struct Q66cn179SpaceQuery;

impl Q66cn179SpaceQuery {
    pub const fn new() -> Self {
        Self
    }

    #[cfg(all(target_arch = "arm", target_os = "none"))]
    #[inline]
    fn target_matches() -> bool {
        match option_env!("CANOPUS_TARGET_ID") {
            Some(id) => id.as_bytes() == q66cn_179::TARGET_ID.as_bytes(),
            None => false,
        }
    }
}

#[cfg(all(target_arch = "arm", target_os = "none"))]
impl SpaceQuery for Q66cn179SpaceQuery {
    fn query_data_space(&self) -> Option<SpaceReport> {
        if !Self::target_matches() {
            return None;
        }
        unsafe {
            let prologue = core::ptr::read_volatile(
                (q66cn_179::STATFS_ENTRY + q66cn_179::FLASH_DATA_DELTA) as *const u32,
            );
            if prologue != q66cn_179::STATFS_PROLOGUE {
                return None;
            }
            type StatfsFn = unsafe extern "C" fn(*const core::ffi::c_char, *mut NuttxStatFs) -> i32;
            let statfs_fn: StatfsFn = core::mem::transmute(q66cn_179::STATFS_ENTRY | 1);
            let mut buf = NuttxStatFs::default();
            if statfs_fn(q66cn_179::DATA_MOUNT.as_ptr().cast(), &mut buf) != 0 {
                return None;
            }
            SpaceReport::from_statfs(&buf)
        }
    }
}

#[cfg(not(all(target_arch = "arm", target_os = "none")))]
impl SpaceQuery for Q66cn179SpaceQuery {
    fn query_data_space(&self) -> Option<SpaceReport> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_verified_q66cn_179_littlefs_statfs() {
        let raw = NuttxStatFs {
            f_type: q66cn_179::LITTLEFS_SUPER_MAGIC,
            f_namelen: 255,
            f_bsize: 131_072,
            _pad: 0,
            f_blocks: 1024,
            f_bfree: 997,
            f_bavail: 997,
            f_files: 0,
            f_ffree: 0,
            _fsid: [0, 0],
        };
        let rep = SpaceReport::from_statfs(&raw).unwrap();
        assert_eq!(rep.total_bytes, 128 * 1024 * 1024);
        assert_eq!(rep.avail_bytes, 997 * 131_072);
        assert!(!rep.is_low_space(DEFAULT_RESERVE_BYTES, 0));
        assert!(rep.can_accept_segment(DEFAULT_RESERVE_BYTES, 0));
    }

    #[test]
    fn enforces_low_space_and_stop_thresholds_fail_closed() {
        let mut raw = NuttxStatFs {
            f_type: q66cn_179::LITTLEFS_SUPER_MAGIC,
            f_namelen: 255,
            f_bsize: 131_072,
            _pad: 0,
            f_blocks: 1024,
            f_bfree: 80, // 10 MiB -> net = 2 MiB == 8B -> low space warning, still can accept
            f_bavail: 80,
            f_files: 0,
            f_ffree: 0,
            _fsid: [0, 0],
        };
        let rep = SpaceReport::from_statfs(&raw).unwrap();
        assert!(rep.is_low_space(DEFAULT_RESERVE_BYTES, 0));
        assert!(rep.can_accept_segment(DEFAULT_RESERVE_BYTES, 0));

        // 65 blocks = 8.125 MiB -> net = 128 KiB < 256 KiB -> must stop
        raw.f_bavail = 65;
        let rep2 = SpaceReport::from_statfs(&raw).unwrap();
        assert!(!rep2.can_accept_segment(DEFAULT_RESERVE_BYTES, 0));

        // Non-LittleFS magic must be rejected
        raw.f_type = 0x9FA0;
        assert!(SpaceReport::from_statfs(&raw).is_none());
    }

    #[test]
    fn rejects_inconsistent_free_space_and_unknown_sentinel() {
        for (blocks, free, available) in [(0, 0, 0), (1024, 1025, 1), (1024, 1, 1024), (1024, u32::MAX as u64, u32::MAX as u64)] {
            let raw = NuttxStatFs {
                f_type: q66cn_179::LITTLEFS_SUPER_MAGIC, f_bsize: 131_072,
                f_blocks: blocks, f_bfree: free, f_bavail: available, ..Default::default()
            };
            assert!(SpaceReport::from_statfs(&raw).is_none());
        }
    }

    #[test]
    fn host_space_query_fails_closed() {
        assert!(Q66cn179SpaceQuery::new().query_data_space().is_none());
    }
}
