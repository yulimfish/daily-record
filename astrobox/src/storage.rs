#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let mut r = [0u8; 4];
            let _ = getrandom::fill(&mut r);
            let path = std::env::temp_dir().join(format!(
                "daily-record-storage-{name}-{}-{:08x}",
                std::process::id(),
                u32::from_le_bytes(r)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn failed_hash_never_publishes_and_preserves_other_files() {
        let base = TempDir::new("hash");
        let unrelated = base.0.join("other");
        fs::write(&unrelated, b"untouched").unwrap();
        let mut segment = Segment::create(&base.0, [7; 16], 1, 3, [0; 32]).unwrap();
        segment.append(0, b"abc").unwrap();
        assert!(segment.finish().is_err());
        assert_eq!(fs::read(unrelated).unwrap(), b"untouched");
        assert!(!base.0.join("07070707070707070707070707070707-1.wav").exists());
    }

    #[test]
    fn duplicate_and_out_of_order_chunks_do_not_append() {
        let base = TempDir::new("order");
        let mut segment = Segment::create(&base.0, [8; 16], 1, 3, sha256(b"abc")).unwrap();
        segment.append(0, b"ab").unwrap();
        assert!(segment.append(0, b"ab").is_err());
        assert!(segment.append(3, b"c").is_err());
        segment.append(2, b"c").unwrap();
        let path = segment.finish().unwrap();
        assert_eq!(fs::read(path).unwrap(), b"abc");
    }

    #[test]
    fn segment_create_bounds_and_collision() {
        let base = TempDir::new("bounds");
        assert!(Segment::create(&base.0, [1; 16], 0, 10, sha256(b"")).is_err());
        assert!(Segment::create(&base.0, [1; 16], 1, 0, sha256(b"")).is_err());

        let mut first = Segment::create(&base.0, [1; 16], 1, 4, sha256(b"abcd")).unwrap();
        // Creating a second segment with the same (id, number) while .part exists fails.
        assert!(Segment::create(&base.0, [1; 16], 1, 4, sha256(b"abcd")).is_err());

        // Empty and oversized appends fail without advancing size.
        assert!(first.append(0, b"").is_err());
        assert!(first.append(0, b"abcde").is_err());
        first.append(0, b"ab").unwrap();
        assert!(first.append(2, b"cde").is_err());
        first.append(2, b"cd").unwrap();
        assert_eq!(fs::read(first.finish().unwrap()).unwrap(), b"abcd");
    }

    #[test]
    fn verify_prefix_and_poisoned_state_reject_all_further_ops() {
        let base = TempDir::new("prefix");
        let mut seg = Segment::create(&base.0, [2; 16], 1, 5, sha256(b"hello")).unwrap();
        seg.append(0, b"he").unwrap();
        seg.verify_prefix().unwrap();

        // Corrupt the on-disk .part file content (same length) -> poisons segment.
        let part_path = base.0.join("02020202020202020202020202020202-1.part");
        fs::write(&part_path, b"xx").unwrap();
        assert!(seg.verify_prefix().is_err());
        assert!(seg.append(2, b"llo").is_err());
        assert!(seg.verify_prefix().is_err());

        // Poisoned state blocks seal even when full size was written prior to corruption.
        let mut full_seg = Segment::create(&base.0, [3; 16], 1, 5, sha256(b"world")).unwrap();
        full_seg.append(0, b"world").unwrap();
        let full_part = base.0.join("03030303030303030303030303030303-1.part");
        fs::write(&full_part, b"worlx").unwrap();
        assert!(full_seg.verify_prefix().is_err());
        fs::write(&full_part, b"world").unwrap();
        assert!(full_seg.seal().is_err());

        // Size mismatch on disk is caught by verify_prefix.
        let mut size_seg = Segment::create(&base.0, [4; 16], 1, 5, sha256(b"abcde")).unwrap();
        size_seg.append(0, b"abc").unwrap();
        let size_part = base.0.join("04040404040404040404040404040404-1.part");
        fs::write(&size_part, b"ab").unwrap();
        assert!(size_seg.verify_prefix().is_err());
    }

    #[test]
    fn verify_final_checks_published_copy_and_detects_corruption() {
        let base = TempDir::new("final");
        let mut seg = Segment::create(&base.0, [5; 16], 1, 6, sha256(b"abcdef")).unwrap();
        seg.append(0, b"abcdef").unwrap();
        let verified = seg.seal().unwrap();
        verified.verify().unwrap();
        assert!(verified.verify_final().is_err());
        verified.publish().unwrap();
        verified.remove_temporary().unwrap();
        verified.verify_final().unwrap();

        let final_path = base.0.join("05050505050505050505050505050505-1.wav");
        fs::write(&final_path, b"abcdeg").unwrap();
        assert!(verified.verify_final().is_err());
        fs::write(&final_path, b"abc").unwrap();
        assert!(verified.verify_final().is_err());
    }

    #[test]
    fn cancel_and_publish_collision_preserve_existing_files() {
        let base = TempDir::new("cancel-collide");
        let existing = base.0.join("06060606060606060606060606060606-1.wav");
        fs::write(&existing, b"existing-final").unwrap();
        let unrelated = base.0.join("keep");
        fs::write(&unrelated, b"keep-data").unwrap();

        // Cancel deletes only the active .part file.
        let mut seg2 = Segment::create(&base.0, [6; 16], 2, 4, sha256(b"test")).unwrap();
        seg2.append(0, b"te").unwrap();
        seg2.cancel().unwrap();
        assert!(!base.0.join("06060606060606060606060606060606-2.part").exists());
        assert_eq!(fs::read(&existing).unwrap(), b"existing-final");
        assert_eq!(fs::read(&unrelated).unwrap(), b"keep-data");

        // Publish collision leaves existing final file untouched.
        let mut seg1 = Segment::create(&base.0, [6; 16], 1, 3, sha256(b"new")).unwrap();
        seg1.append(0, b"new").unwrap();
        let verified = seg1.seal().unwrap();
        assert!(verified.publish().is_err());
        assert_eq!(fs::read(&existing).unwrap(), b"existing-final");
        verified.remove_temporary().unwrap();
    }
}
use std::{fs::{self, File, OpenOptions}, io::{self, Read, Write}, path::{Path, PathBuf}};
use sha2::{Digest, Sha256};

pub fn sha256(bytes: &[u8]) -> [u8; 32] { Sha256::digest(bytes).into() }

/// Local staging primitive only; it does not establish host isolation or durability.
pub struct Segment { file: File, temporary: PathBuf, final_path: PathBuf, size: u64, limit: u64, hash: [u8;32], poisoned: bool, prefix: Sha256 }
pub struct VerifiedSegment { temporary: PathBuf, final_path: PathBuf, hash: [u8;32], size: u64 }
impl VerifiedSegment {
    pub fn verify(&self) -> io::Result<()> {
        self.verify_path(&self.temporary)
    }
    pub fn verify_final(&self) -> io::Result<()> { self.verify_path(&self.final_path) }
    fn verify_path(&self, path: &Path) -> io::Result<()> {
        let mut file = File::open(path)?;
        if file.metadata()?.len() != self.size { return Err(io::Error::other("size mismatch")); }
        let mut digest = Sha256::new(); let mut buf = [0;8192];
        loop { let n = file.read(&mut buf)?; if n == 0 { break; } digest.update(&buf[..n]); }
        if <[u8;32]>::from(digest.finalize()) != self.hash { return Err(io::Error::other("hash mismatch")); }
        Ok(())
    }
    pub fn publish(&self) -> io::Result<()> { fs::hard_link(&self.temporary, &self.final_path) }
    pub fn remove_temporary(&self) -> io::Result<()> { fs::remove_file(&self.temporary) }
}
impl Segment {
    pub fn create(root: &Path, id: [u8;16], number: u32, limit: u64, hash: [u8;32]) -> io::Result<Self> {
        if number == 0 || limit == 0 { return Err(io::Error::other("invalid segment")); }
        let id: String = id.iter().map(|b| format!("{b:02x}")).collect();
        let final_path = root.join(format!("{id}-{number}.wav"));
        let temporary = root.join(format!("{id}-{number}.part"));
        let file = OpenOptions::new().read(true).write(true).create_new(true).open(&temporary)?;
        Ok(Self { file, temporary, final_path, size: 0, limit, hash, poisoned: false, prefix: Sha256::new() })
    }
    pub fn append(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        if self.poisoned || offset != self.size || bytes.is_empty() || bytes.len() as u64 > self.limit - self.size { return Err(io::Error::other("invalid range")); }
        if let Err(error) = self.file.write_all(bytes).and_then(|_| self.file.sync_data()) { self.poisoned = true; return Err(error); }
        self.prefix.update(bytes); self.size += bytes.len() as u64; Ok(())
    }
    pub fn verify_prefix(&mut self) -> io::Result<()> {
        use std::io::{Seek, SeekFrom};
        if self.poisoned || self.file.metadata()?.len() != self.size { return Err(io::Error::other("prefix size mismatch")); }
        self.file.seek(SeekFrom::Start(0))?;
        let mut digest = Sha256::new(); let mut buffer = [0u8;8192];
        loop { let n = self.file.read(&mut buffer)?; if n == 0 { break; } digest.update(&buffer[..n]); }
        if digest.finalize() != self.prefix.clone().finalize() { self.poisoned = true; return Err(io::Error::other("prefix mismatch")); }
        self.file.seek(SeekFrom::End(0))?; Ok(())
    }
    pub fn cancel(self) -> io::Result<()> { drop(self.file); fs::remove_file(self.temporary) }
    pub fn seal(mut self) -> io::Result<VerifiedSegment> {
        if self.poisoned || self.size != self.limit { return Err(io::Error::other("incomplete")); }
        self.file.sync_all()?;
        use std::io::{Seek, SeekFrom};
        self.file.seek(SeekFrom::Start(0))?;
        let mut digest = Sha256::new(); let mut buf = [0u8; 8192];
        loop { let n = self.file.read(&mut buf)?; if n == 0 { break; } digest.update(&buf[..n]); }
        if <[u8;32]>::from(digest.finalize()) != self.hash { return Err(io::Error::other("hash mismatch")); }
        Ok(VerifiedSegment { temporary: self.temporary, final_path: self.final_path, hash: self.hash, size: self.size })
    }
    #[cfg(test)]
    pub fn finish(self) -> io::Result<PathBuf> {
        let verified = self.seal()?; verified.publish()?;
        let final_path = verified.final_path.clone(); verified.remove_temporary()?; Ok(final_path)
    }
}
