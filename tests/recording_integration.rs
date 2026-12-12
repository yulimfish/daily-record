use daily_record_core::{journal::{self, Gap, JournalIo, Manifest, Segment}, recording::{Recorder, Sink}, recovery::{self, RecoveryIo}};
use sha2::{Digest, Sha256};

#[derive(Default)]
struct Store { raw: Vec<u8>, scratch: Vec<u8>, wavs: Vec<Vec<u8>>, slots: [Option<Vec<u8>>;2], first: u64 }
impl RecoveryIo for Store {
    type Error = ();
    fn source_len(&mut self) -> Result<u64,()> { Ok(self.raw.len() as u64) }
    fn read_source(&mut self, offset: u64, out: &mut [u8]) -> Result<usize,()> {
        let source = &self.raw[offset as usize..]; let n = source.len().min(out.len()); out[..n].copy_from_slice(&source[..n]); Ok(n)
    }
    fn published_digest(&mut self) -> Result<Option<(u64,[u8;32])>,()> { Ok(None) }
    fn create_scratch(&mut self) -> Result<(),()> { self.scratch.clear(); Ok(()) }
    fn write_scratch(&mut self, bytes: &[u8]) -> Result<usize,()> { let n = bytes.len().min(13); self.scratch.extend_from_slice(&bytes[..n]); Ok(n) }
    fn sync_scratch(&mut self) -> Result<(),()> { Ok(()) }
    fn read_scratch(&mut self, offset: u64, out: &mut [u8]) -> Result<usize,()> {
        let b = &self.scratch[offset as usize..]; let n = b.len().min(out.len()); out[..n].copy_from_slice(&b[..n]); Ok(n)
    }
    fn publish_scratch(&mut self) -> Result<(),()> { self.wavs.push(self.scratch.clone()); Ok(()) }
}
impl JournalIo for Store {
    type Error = ();
    fn read_slot(&mut self, slot: usize) -> Result<Option<Vec<u8>>,()> { Ok(self.slots[slot].clone()) }
    fn write_slot(&mut self, slot: usize, bytes: &[u8]) -> Result<(),()> { self.slots[slot] = Some(bytes.to_vec()); Ok(()) }
    fn segment(&mut self, n: u32) -> Result<Option<(u64,[u8;32])>,()> {
        Ok(self.wavs.get(n as usize - 1).map(|b| (b.len() as u64, Sha256::digest(b).into())))
    }
}
impl Sink for Store {
    type Error = ();
    fn available(&mut self) -> Result<Option<u64>,()> { Ok(Some(1_000_000)) }
    fn begin(&mut self, _: u32, first: u64) -> Result<(),()> { self.raw.clear(); self.first = first; Ok(()) }
    fn append(&mut self, bytes: &[u8]) -> Result<usize,()> { let n = bytes.len().min(3); self.raw.extend_from_slice(&bytes[..n]); Ok(n) }
    fn seal(&mut self, segment: u32, first: u64, frames: u64) -> Result<(),()> {
        assert_eq!(first, self.first);
        let recovered = recovery::recover_pcm(self, 16000, 1).map_err(|_| ())?;
        assert_eq!(recovered.frames, frames);
        let mut m = journal::load_latest(self).map_err(|_| ())?.unwrap_or(Manifest { generation: 0, id: [1;16], start_ms: 42, reason: 0, frames: 0, gaps: Vec::<Gap>::new(), segments: Vec::new() });
        m.frames += frames;
        m.segments.push(Segment { number: segment, first, frames, sample_rate: 16000, channels: 1, bytes: frames * 2 + 44, sha256: recovered.sha256 });
        journal::commit(self, &m).map_err(|_| ())?;
        Ok(())
    }
}

#[test]
fn recorder_recovery_and_journal_preserve_all_samples() {
    let mut r = Recorder::new(Store::default(), 4, 2, 8, 2).unwrap();
    let bytes: Vec<u8> = (0..20).collect();
    r.accept(0, &bytes).unwrap();
    r.stop().unwrap();
    let mut store = r.into_inner();
    let manifest = journal::load_latest(&mut store).unwrap().unwrap();
    assert_eq!((manifest.frames, manifest.segments.len()), (10, 3));
    assert_eq!(store.wavs.iter().flat_map(|v| v[44..].iter().copied()).collect::<Vec<_>>(), bytes);
}
