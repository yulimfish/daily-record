use daily_record_core::recovery::{recover_pcm, RecoveryIo, RecoveryError};

#[derive(Default)]
struct Disk { source: Vec<u8>, scratch: Vec<u8>, published: Option<Vec<u8>>, max_write: usize, fail_sync: bool, corrupt_readback: bool, extra_byte: bool, fail_publish: bool }
impl RecoveryIo for Disk {
    type Error = ();
    fn source_len(&mut self) -> Result<u64, ()> { Ok(self.source.len() as u64) }
    fn read_source(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, ()> {
        let offset = offset as usize;
        let count = out.len().min(self.source.len() - offset);
        out[..count].copy_from_slice(&self.source[offset..offset+count]);
        Ok(count)
    }
    fn published_digest(&mut self) -> Result<Option<(u64, [u8;32])>, ()> {
        use sha2::{Digest, Sha256};
        Ok(self.published.as_ref().map(|v| (v.len() as u64, Sha256::digest(v).into())))
    }
    fn create_scratch(&mut self) -> Result<(), ()> { if !self.scratch.is_empty() { return Err(()); } Ok(()) }
    fn write_scratch(&mut self, bytes: &[u8]) -> Result<usize, ()> {
        let n = bytes.len().min(self.max_write); self.scratch.extend_from_slice(&bytes[..n]); Ok(n)
    }
    fn sync_scratch(&mut self) -> Result<(), ()> {
        if self.extra_byte { self.scratch.push(42); }
        if self.fail_sync { Err(()) } else { Ok(()) }
    }
    fn read_scratch(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, ()> {
        let offset = offset as usize;
        let n = out.len().min(self.scratch.len() - offset);
        out[..n].copy_from_slice(&self.scratch[offset..offset + n]);
        if self.corrupt_readback && n > 0 { out[0] ^= 1; }
        Ok(n)
    }
    fn publish_scratch(&mut self) -> Result<(), ()> {
        if self.fail_publish || self.published.is_some() { return Err(()); }
        self.published = Some(self.scratch.clone()); Ok(())
    }
}

#[test]
fn pcm_header_uses_actual_tail_frames_and_rejects_unrepresentable_sizes() {
    use daily_record_core::recovery::{pcm16_header, RecoveryError};
    let h = pcm16_header(16_000, 1, 27_150).unwrap();
    assert_eq!(&h[4..8], &54_336u32.to_le_bytes());
    assert_eq!(&h[40..], &54_300u32.to_le_bytes());
    assert_eq!(pcm16_header(16_000, 2, 1_073_741_815), Err(RecoveryError::TooLarge));
    assert_eq!(pcm16_header(16_000, 1, u64::MAX), Err(RecoveryError::TooLarge));
    assert_eq!(pcm16_header(16_000, 1, 0), Err(RecoveryError::InvalidFormat));
    assert_eq!(pcm16_header(u32::MAX, 2, 1), Err(RecoveryError::InvalidFormat));
}

#[test]
fn trailing_bytes_after_verified_wav_are_not_published() {
    let mut disk = Disk { source: vec![1, 2], max_write: 8, extra_byte: true, ..Default::default() };
    assert_eq!(recover_pcm(&mut disk, 16_000, 1), Err(RecoveryError::Verification));
    assert!(disk.published.is_none());
}

#[test]
fn corrupted_readback_is_not_published() {
    let mut disk = Disk { source: vec![1, 2, 3, 4], max_write: 2, corrupt_readback: true, ..Default::default() };
    assert_eq!(recover_pcm(&mut disk, 16_000, 1), Err(RecoveryError::Verification));
    assert_eq!(disk.source, [1, 2, 3, 4]);
    assert!(disk.published.is_none());
}

#[test]
fn rebuilds_only_complete_pcm_frames_preserving_source() {
    let original: Vec<u8> = (0..21).collect();
    let mut disk = Disk { source: original.clone(), max_write: 3, ..Default::default() };
    let result = recover_pcm(&mut disk, 16_000, 1).unwrap();
    assert_eq!(result.frames, 10);
    assert_eq!(result.discarded_tail_bytes, 1);
    let wav = disk.published.as_ref().unwrap();
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(&wav[44..], &original[..20]);
    assert_eq!(disk.source, original);
    assert_eq!(result.sha256, [0x76,0xc2,0x02,0x6b,0x8f,0x6b,0xef,0x58,0xd4,0x13,0x43,0x6d,0x17,0xcc,0x70,0x96,0x71,0xad,0x33,0xff,0x02,0x6b,0xf2,0x8d,0x5a,0x89,0xd7,0xea,0xac,0xd6,0x89,0x6d]);
    assert_eq!(recover_pcm(&mut disk, 16_000, 1).unwrap(), result);
}

#[test]
fn failed_sync_keeps_original_and_does_not_publish() {
    let mut disk = Disk { source: vec![1, 2, 3, 4], max_write: 2, fail_sync: true, ..Default::default() };
    assert_eq!(recover_pcm(&mut disk, 16_000, 1), Err(RecoveryError::Storage));
    assert_eq!(disk.source, [1, 2, 3, 4]);
    assert!(disk.published.is_none());
}

#[test]
fn failed_publish_retains_source_and_an_existing_published_copy() {
    let old_copy = vec![90, 91, 92];
    let mut disk = Disk { source: vec![1,2,3,4], published: Some(old_copy.clone()), max_write: 3, ..Default::default() };
    assert_eq!(recover_pcm(&mut disk, 16_000, 1), Err(RecoveryError::Verification));
    assert_eq!(disk.source, [1,2,3,4]);
    assert_eq!(disk.published, Some(old_copy));
}

#[test]
fn write_zero_keeps_the_original() {
    let mut disk = Disk { source: vec![1,2,3,4], ..Default::default() };
    assert_eq!(recover_pcm(&mut disk, 16_000, 1), Err(RecoveryError::WriteZero));
    assert_eq!(disk.source, [1,2,3,4]);
    assert!(disk.published.is_none());
}

#[test]
fn actual_files_survive_failed_publish_and_successful_retry() {
    use std::{fs::{self, File, OpenOptions}, io::{Read, Seek, SeekFrom, Write}, path::PathBuf};
    struct Files { dir: PathBuf, scratch: &'static str, fail_publish: bool }
    impl RecoveryIo for Files {
        type Error = std::io::Error;
        fn source_len(&mut self) -> Result<u64, Self::Error> { Ok(fs::metadata(self.dir.join("source.raw"))?.len()) }
        fn read_source(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, Self::Error> {
            let mut f = File::open(self.dir.join("source.raw"))?; f.seek(SeekFrom::Start(offset))?; f.read(out)
        }
        fn published_digest(&mut self) -> Result<Option<(u64, [u8;32])>, Self::Error> {
            use sha2::{Digest, Sha256};
            match fs::read(self.dir.join("recovered.wav")) {
                Ok(v) => Ok(Some((v.len() as u64, Sha256::digest(&v).into()))),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            }
        }
        fn create_scratch(&mut self) -> Result<(), Self::Error> { OpenOptions::new().write(true).create_new(true).open(self.dir.join(self.scratch)).map(|_| ()) }
        fn write_scratch(&mut self, bytes: &[u8]) -> Result<usize, Self::Error> { OpenOptions::new().append(true).open(self.dir.join(self.scratch))?.write(&bytes[..bytes.len().min(3)]) }
        fn sync_scratch(&mut self) -> Result<(), Self::Error> { File::open(self.dir.join(self.scratch))?.sync_all() }
        fn read_scratch(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, Self::Error> {
            let mut f = File::open(self.dir.join(self.scratch))?; f.seek(SeekFrom::Start(offset))?; f.read(out)
        }
        fn publish_scratch(&mut self) -> Result<(), Self::Error> {
            if self.fail_publish { return Err(std::io::Error::other("injected interruption")); }
            fs::hard_link(self.dir.join(self.scratch), self.dir.join("recovered.wav"))
        }
    }
    let dir = std::env::temp_dir().join(format!("recovery-fixture-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let source: Vec<u8> = (0..37).collect();
    fs::write(dir.join("source.raw"), &source).unwrap();
    fs::write(dir.join("previous.wav"), b"previous verified copy").unwrap();
    fs::write(dir.join("other.tmp"), b"another task").unwrap();
    let mut first = Files { dir: dir.clone(), scratch: "attempt1.tmp", fail_publish: true };
    assert_eq!(recover_pcm(&mut first, 16_000, 1), Err(RecoveryError::Storage));
    assert!(!dir.join("recovered.wav").exists());
    let mut second = Files { dir: dir.clone(), scratch: "attempt2.tmp", fail_publish: false };
    assert_eq!(recover_pcm(&mut second, 16_000, 1).unwrap().frames, 18);
    assert_eq!(fs::read(dir.join("source.raw")).unwrap(), source);
    assert_eq!(fs::read(dir.join("previous.wav")).unwrap(), b"previous verified copy");
    assert_eq!(fs::read(dir.join("other.tmp")).unwrap(), b"another task");
    assert_eq!(&fs::read(dir.join("recovered.wav")).unwrap()[44..], &source[..36]);
    assert_eq!(recover_pcm(&mut second, 16_000, 1).unwrap().frames, 18);
    for name in ["source.raw", "previous.wav", "other.tmp", "attempt1.tmp", "attempt2.tmp", "recovered.wav"] { fs::remove_file(dir.join(name)).unwrap(); }
    fs::remove_dir(dir).unwrap();
}
