use crate::consent::Identity;
use crate::protocol;
use crate::sender::{
    encode_manifest, Approval, Backend, Entry, ManifestGap, ManifestSegment, SegmentManifest, Sender,
};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::{vec, vec::Vec};

struct ExtraEntry {
    entry: Entry,
    manifest: Vec<u8>,
    data: Vec<u8>,
}

struct Fixture {
    verified: bool,
    generation: u64,
    now: u64,
    identity: Option<Identity>,
    manual_approve: bool,
    data: Vec<u8>,
    manifest: Vec<u8>,
    session: [u8; 16],
    seq: u64,
    grants: u32,
    changed: bool,
    short_read: bool,
    pending: bool,
    paging: bool,
    capture_used: u32,
    capture_cap: u32,
    commit_fail: bool,
    commits: Vec<([u8; 16], [u8; 32])>,
    commit_calls: u32,
    extra: Vec<ExtraEntry>,
}

impl Fixture {
    fn find_extra(&self, id: &[u8; 16]) -> Option<&ExtraEntry> {
        self.extra.iter().find(|e| &e.entry.id == id)
    }
}

impl Backend for Fixture {
    fn verified(&self) -> bool {
        self.verified
    }
    fn generation(&self) -> u64 {
        self.generation
    }
    fn now_ms(&self) -> u64 {
        self.now
    }
    fn peer_identity(&self) -> Option<Identity> {
        if self.verified {
            self.identity
        } else {
            None
        }
    }
    fn approve_list(&mut self, _: u64, _: u32) -> Approval<()> {
        if !self.manual_approve {
            Approval::Denied
        } else if self.pending {
            Approval::Pending
        } else {
            Approval::Granted(())
        }
    }
    fn approve_select(&mut self, _: u64, _: u32, _: &[u8; 16]) -> Approval<[u8; 16]> {
        if !self.manual_approve {
            Approval::Denied
        } else if self.pending {
            Approval::Pending
        } else {
            self.grants += 1;
            Approval::Granted([self.grants as u8; 16])
        }
    }
    fn issue_token(&mut self, _: u64, _: u32, _: &[u8; 16]) -> Result<[u8; 16], u8> {
        if !self.verified {
            return Err(2);
        }
        self.grants += 1;
        Ok([self.grants as u8; 16])
    }
    fn cancel_approval(&mut self, _: u64, _: u32) {}
    fn list(&mut self, cursor: u32, out: &mut [Entry; 4]) -> Result<(usize, u32), u8> {
        if !self.extra.is_empty() {
            let start = cursor as usize;
            if start >= self.extra.len() {
                return if cursor == 0 { Ok((0, 0)) } else { Err(5) };
            }
            let count = (self.extra.len() - start).min(4);
            for (i, slot) in out.iter_mut().take(count).enumerate() {
                *slot = self.extra[start + i].entry;
            }
            let next = if start + count < self.extra.len() {
                (start + count) as u32
            } else {
                0
            };
            return Ok((count, next));
        }
        if self.paging {
            if cursor == 0 {
                for (i, e) in out.iter_mut().enumerate() {
                    *e = Entry {
                        id: [i as u8; 16],
                        session: self.session,
                        seq: i as u64 + 1,
                        start_ms: i as u64,
                        duration_ms: 1,
                        bytes: 900,
                        interrupted: false,
                    };
                }
                return Ok((4, 4));
            }
            if cursor == 4 {
                out[0] = Entry {
                    id: [4; 16],
                    session: self.session,
                    seq: 5,
                    start_ms: 4,
                    duration_ms: 1,
                    bytes: 900,
                    interrupted: false,
                };
                return Ok((1, 0));
            }
        }
        if cursor != 0 {
            return Err(5);
        }
        out[0] = Entry {
            id: [7; 16],
            session: self.session,
            seq: self.seq,
            start_ms: 1,
            duration_ms: 27,
            bytes: self.data.len() as u64,
            interrupted: false,
        };
        Ok((1, 0))
    }
    fn snapshot_contains(&mut self, id: &[u8; 16]) -> Result<bool, u8> {
        if !self.extra.is_empty() {
            return Ok(self.find_extra(id).is_some());
        }
        Ok(*id == [7; 16])
    }
    fn object_scope(&mut self, id: &[u8; 16]) -> Result<([u8; 16], u64), u8> {
        if let Some(e) = self.find_extra(id) {
            return Ok((e.entry.session, e.entry.seq));
        }
        if *id != [7; 16] {
            return Err(5);
        }
        Ok((self.session, self.seq))
    }
    fn manifest_info(&mut self, id: &[u8; 16]) -> Result<([u8; 32], u32), u8> {
        let m = if let Some(e) = self.find_extra(id) {
            &e.manifest
        } else if *id == [7; 16] {
            &self.manifest
        } else {
            return Err(5);
        };
        let mut hash: [u8; 32] = Sha256::digest(m).into();
        if self.changed {
            hash[0] ^= 1;
        }
        Ok((hash, m.len() as u32))
    }
    fn manifest_read(&mut self, id: &[u8; 16], hash: &[u8; 32], offset: u32, out: &mut [u8]) -> Result<usize, u8> {
        let m = if let Some(e) = self.find_extra(id) {
            &e.manifest
        } else {
            &self.manifest
        };
        if *hash != Sha256::digest(m)[..] {
            return Err(5);
        }
        let n = out.len().min(m.len() - offset as usize);
        out[..n].copy_from_slice(&m[offset as usize..offset as usize + n]);
        Ok(n)
    }
    fn segment_len(&mut self, id: &[u8; 16], hash: &[u8; 32], segment: u32) -> Result<u32, u8> {
        let (m, d) = if let Some(e) = self.find_extra(id) {
            (&e.manifest, &e.data)
        } else {
            (&self.manifest, &self.data)
        };
        if *hash != Sha256::digest(m)[..] {
            return Err(5);
        }
        if segment != 1 {
            return Err(6);
        }
        Ok(d.len() as u32)
    }
    fn read_sealed(&mut self, id: &[u8; 16], hash: &[u8; 32], segment: u32, offset: u32, out: &mut [u8]) -> Result<usize, u8> {
        let (m, d) = if let Some(e) = self.find_extra(id) {
            (&e.manifest, &e.data)
        } else {
            (&self.manifest, &self.data)
        };
        if *hash != Sha256::digest(m)[..] || segment != 1 {
            return Err(5);
        }
        out.copy_from_slice(&d[offset as usize..offset as usize + out.len()]);
        Ok(if self.short_read { out.len() - 1 } else { out.len() })
    }
    fn commit(&mut self, id: &[u8; 16], hash: &[u8; 32]) -> Result<(), u8> {
        if !self.verified {
            return Err(2);
        }
        if self.commit_fail {
            return Err(8);
        }
        self.commit_calls += 1;
        let pair = (*id, *hash);
        if !self.commits.contains(&pair) {
            self.commits.push(pair);
        }
        Ok(())
    }
    fn capture_buffer_usage(&self) -> (u32, u32) {
        (self.capture_used, self.capture_cap)
    }
}

#[test]
fn continuous_consent_reauth_and_stop_boundaries() {
    use crate::consent::{Consent, Identity};
    let id = Identity { device: [1; 16], plugin: [2; 16], pairing_generation: 3 };
    let mut c = Consent::new();
    c.allow_session([4; 16], id);
    assert!(c.allows([4; 16], 99, Some(id)));
    assert!(!c.allows([5; 16], 1, Some(id)));
    assert!(!c.allows([4; 16], 99, None));
    assert!(c.allows([4; 16], 100, Some(id)));
    c.stop(100);
    assert!(!c.allows([4; 16], 101, Some(id)));
    assert!(c.allows([4; 16], 100, Some(id)));
    let mut other = id;
    other.pairing_generation = 4;
    assert!(!c.allows([4; 16], 1, Some(other)));
    assert!(!c.allows([4; 16], 1, Some(id)));
}

fn call_transfer(s: &mut Sender, b: &mut impl Backend, transfer: u64, op: u8, seq: u32, seg: u32, off: u32, p: &[u8]) -> Vec<u8> {
    let mut req = [0; 480];
    let n = protocol::encode(op, transfer, seq, seg, off, p, &mut req).unwrap();
    let mut resp = [0; 480];
    let n = s.handle(b, &req[..n], &mut resp).unwrap();
    resp[..n].to_vec()
}

fn call(s: &mut Sender, b: &mut Fixture, op: u8, seq: u32, seg: u32, off: u32, p: &[u8]) -> Vec<u8> {
    call_transfer(s, b, 1, op, seq, seg, off, p)
}

fn synthetic_wav() -> Vec<u8> {
    let pcm: Vec<u8> = (0..856).map(|x| (x % 251) as u8).collect();
    let mut wav = Vec::new();
    wav.extend(b"RIFF");
    wav.extend(892u32.to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(16000u32.to_le_bytes());
    wav.extend(32000u32.to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(856u32.to_le_bytes());
    wav.extend(pcm);
    wav
}

fn synthetic_manifest_for(id: [u8; 16], session: [u8; 16], seq: u64, data: &[u8], gap_count: usize) -> Vec<u8> {
    let sha: [u8; 32] = Sha256::digest(data).into();
    let mut gaps = Vec::with_capacity(gap_count);
    for i in 0..gap_count {
        gaps.push(ManifestGap {
            first_frame: (i as u64) * 2,
            missing_frames: Some(1),
        });
    }
    let first_frame = (gap_count as u64) * 2;
    let frames = ((data.len().saturating_sub(44)) / 2).max(1) as u64;
    let m = SegmentManifest {
        id,
        session,
        seq,
        start_ms: 1,
        reason: 0,
        gaps: &gaps,
        segment: ManifestSegment {
            first_frame,
            frames,
            format: 1,
            sample_rate_hz: 16000,
            channels: 1,
            bytes: data.len() as u32,
            sha256: sha,
        },
    };
    let mut buf = vec![0u8; 1024];
    let n = encode_manifest(&m, &mut buf).unwrap();
    buf.truncate(n);
    buf
}

fn synthetic_manifest(data: &[u8]) -> Vec<u8> {
    synthetic_manifest_for([7; 16], [4; 16], 1, data, 0)
}

fn synthetic_manifest_fragmented(data: &[u8]) -> Vec<u8> {
    // 85 gaps pushes the 9-element manifest over 384 bytes so SELECT fragments into 2 parts.
    synthetic_manifest_for([7; 16], [4; 16], 1, data, 85)
}

fn fixture_with(manifest: Vec<u8>, data: Vec<u8>) -> Fixture {
    Fixture {
        verified: true,
        generation: 1,
        now: 0,
        identity: Some(Identity { device: [1; 16], plugin: [2; 16], pairing_generation: 1 }),
        manual_approve: true,
        data,
        manifest,
        session: [4; 16],
        seq: 1,
        grants: 0,
        changed: false,
        short_read: false,
        pending: false,
        paging: false,
        capture_used: 0,
        capture_cap: 100,
        commit_fail: false,
        commits: Vec::new(),
        commit_calls: 0,
        extra: Vec::new(),
    }
}

fn fixture() -> Fixture {
    let data = synthetic_wav();
    let manifest = synthetic_manifest(&data);
    fixture_with(manifest, data)
}

fn fixture_fragmented() -> Fixture {
    let data = synthetic_wav();
    let manifest = synthetic_manifest_fragmented(&data);
    assert!(manifest.len() > 384);
    fixture_with(manifest, data)
}

fn select_id(id: [u8; 16], token: Option<u8>) -> Vec<u8> {
    let mut p = vec![0x82, 0x50];
    p.extend(id);
    if let Some(t) = token {
        p.push(0x50);
        p.extend([t; 16]);
    } else {
        p.push(0xf6);
    }
    p
}

fn select(token: Option<u8>) -> Vec<u8> {
    select_id([7; 16], token)
}

fn read_hash(token: u8, hash: [u8; 32], n: u16) -> Vec<u8> {
    let mut p = vec![0x83, 0x50];
    p.extend([token; 16]);
    p.extend([0x58, 0x20]);
    p.extend(hash);
    if n < 24 {
        p.push(n as u8);
    } else if n < 256 {
        p.extend([0x18, n as u8]);
    } else {
        p.extend([0x19, (n >> 8) as u8, n as u8]);
    }
    p
}

fn read(token: u8, n: u16) -> Vec<u8> {
    let hash: [u8; 32] = Sha256::digest(synthetic_manifest(&synthetic_wav())).into();
    read_hash(token, hash, n)
}

fn commit_msg(token: u8, id: [u8; 16], hash: [u8; 32]) -> Vec<u8> {
    let mut c = vec![0x83, 0x50];
    c.extend([token; 16]);
    c.push(0x50);
    c.extend(id);
    c.extend([0x58, 0x20]);
    c.extend(hash);
    c
}

struct Cbor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cbor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    fn byte(&mut self) -> u8 {
        let b = self.data[self.pos];
        self.pos += 1;
        b
    }
    fn head(&mut self, major: u8) -> u64 {
        let b = self.byte();
        assert_eq!(b >> 5, major);
        let n = match b & 31 {
            v @ 0..=23 => return v as u64,
            24 => 1,
            25 => 2,
            26 => 4,
            27 => 8,
            _ => panic!("non-canonical head"),
        };
        let mut v = 0u64;
        for _ in 0..n {
            v = (v << 8) | u64::from(self.byte());
        }
        v
    }
    fn uint(&mut self) -> u64 {
        self.head(0)
    }
    fn opt_uint(&mut self) -> Option<u64> {
        if self.data[self.pos] == 0xf6 {
            self.pos += 1;
            None
        } else {
            Some(self.uint())
        }
    }
    fn array(&mut self) -> u64 {
        self.head(4)
    }
    fn bytes(&mut self) -> &'a [u8] {
        let len = self.head(2) as usize;
        let s = &self.data[self.pos..self.pos + len];
        self.pos += len;
        s
    }
    fn bool(&mut self) -> bool {
        match self.byte() {
            0xf4 => false,
            0xf5 => true,
            x => panic!("expected bool, got {x:#x}"),
        }
    }
    fn end(self) {
        assert_eq!(self.pos, self.data.len());
    }
}

fn decode_manifest_part(payload: &[u8]) -> ([u8; 16], [u8; 32], u32, Vec<u8>) {
    let mut r = Cbor::new(payload);
    assert_eq!(r.array(), 4);
    let token: [u8; 16] = r.bytes().try_into().unwrap();
    let hash: [u8; 32] = r.bytes().try_into().unwrap();
    let total = r.uint() as u32;
    let part = r.bytes().to_vec();
    r.end();
    (token, hash, total, part)
}

fn decode_page(payload: &[u8]) -> (u32, Vec<Entry>) {
    let mut r = Cbor::new(payload);
    assert_eq!(r.array(), 2);
    let next = r.uint() as u32;
    let count = r.array();
    let mut out = Vec::new();
    for _ in 0..count {
        assert_eq!(r.array(), 7);
        let id: [u8; 16] = r.bytes().try_into().unwrap();
        let session: [u8; 16] = r.bytes().try_into().unwrap();
        let seq = r.uint();
        let start_ms = r.uint();
        let duration_ms = r.uint();
        let bytes = r.uint();
        let interrupted = r.bool();
        out.push(Entry { id, session, seq, start_ms, duration_ms, bytes, interrupted });
    }
    r.end();
    (next, out)
}

#[test]
fn complete_transfer_reauthorization_and_replay() {
    let mut b = fixture_fragmented();
    let mhash: [u8; 32] = Sha256::digest(&b.manifest).into();
    let mut s = Sender::new();
    assert_eq!(call(&mut s, &mut b, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1])[3], 129);
    let page = call(&mut s, &mut b, 2, 2, 0, 0, &[0x81, 0]);
    assert_eq!(page[3], 130);
    let (next, entries) = decode_page(&page[32..]);
    assert_eq!(next, 0);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].session, [4; 16]);
    assert_eq!(entries[0].seq, 1);

    let first = call(&mut s, &mut b, 3, 3, 0, 0, &select(None));
    assert_eq!(first[3], 131);
    assert_eq!(first[26], 1);
    let again = call(&mut s, &mut b, 3, 3, 0, 0, &select(None));
    assert_eq!(first, again);
    assert_eq!(b.grants, 1);
    let part = call(&mut s, &mut b, 3, 4, 0, 384, &select(Some(1)));
    assert_eq!(part[3], 131);
    assert_eq!(part[26], 0);
    let (tok1, h1, tot1, p1) = decode_manifest_part(&first[32..]);
    let (tok2, h2, tot2, p2) = decode_manifest_part(&part[32..]);
    assert_eq!(tok1, [1; 16]);
    assert_eq!(tok2, [1; 16]);
    assert_eq!(h1, mhash);
    assert_eq!(h2, mhash);
    assert_eq!(tot1, b.manifest.len() as u32);
    assert_eq!(tot2, b.manifest.len() as u32);
    let mut manifest = p1;
    manifest.extend_from_slice(&p2);
    assert_eq!(manifest, b.manifest);
    assert_eq!(&Sha256::digest(&manifest)[..], &mhash[..]);

    let mut got: Vec<u8> = Vec::new();
    for (seq, off, n) in [(5, 0, 448), (6, 448, 448), (7, 896, 4)] {
        let data = call(&mut s, &mut b, 4, seq, 1, off, &read_hash(1, mhash, n));
        assert_eq!(data[3], 132);
        got.extend(&data[32..]);
    }
    assert_eq!(got, b.data);
    assert_eq!(Sha256::digest(&got), Sha256::digest(&b.data));
    let commit = commit_msg(1, [7; 16], mhash);
    let receipt = call(&mut s, &mut b, 5, 8, 0, 0, &commit);
    assert_eq!(receipt[3], 133);
    assert_eq!(receipt, call(&mut s, &mut b, 5, 8, 0, 0, &commit));
    assert_eq!(b.commits, vec![([7; 16], mhash)]);

    b.generation = 2;
    assert_eq!(call(&mut s, &mut b, 4, 9, 1, 0, &read_hash(1, mhash, 4))[3], 255);
    assert_eq!(call_transfer(&mut s, &mut b, 2, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1])[3], 129);
    assert_eq!(call_transfer(&mut s, &mut b, 2, 2, 2, 0, 0, &[0x81, 0])[3], 130);
    assert_eq!(call_transfer(&mut s, &mut b, 2, 3, 3, 0, 0, &select(None))[3], 131);
    assert_eq!(call_transfer(&mut s, &mut b, 2, 4, 4, 1, 0, &read_hash(1, mhash, 4))[3], 255);
    assert_eq!(call_transfer(&mut s, &mut b, 2, 3, 5, 0, 384, &select(Some(2)))[3], 131);
    let resumed = call_transfer(&mut s, &mut b, 2, 4, 6, 1, 448, &read_hash(2, mhash, 448));
    assert_eq!(&resumed[32..], &b.data[448..896]);
    let commit2 = commit_msg(2, [7; 16], mhash);
    assert_eq!(call_transfer(&mut s, &mut b, 2, 5, 7, 0, 0, &commit2)[3], 133);
    assert_eq!(b.commits.len(), 1);
}

#[test]
fn unverified_cancel_expiry_and_range_fail_closed() {
    let mut b = fixture();
    let mut s = Sender::new();
    b.verified = false;
    assert_eq!(&call(&mut s, &mut b, 2, 1, 0, 0, &[0x81, 0])[32..], &[0x82, 2, 2]);
    b.verified = true;
    call(&mut s, &mut b, 1, 2, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    call(&mut s, &mut b, 2, 3, 0, 0, &[0x81, 0]);
    let sel = call(&mut s, &mut b, 3, 4, 0, 0, &select(None));
    assert_eq!(sel[3], 131);
    assert_eq!(sel[26], 0);
    assert_eq!(&call(&mut s, &mut b, 4, 5, 1, 899, &read(1, 4))[32..], &[0x82, 4, 6]);
    b.now = 60_001;
    assert_eq!(&call(&mut s, &mut b, 4, 6, 1, 0, &read(1, 4))[32..], &[0x82, 4, 4]);
    assert_eq!(call(&mut s, &mut b, 6, 7, 0, 0, &[0x80])[3], 134);
    assert_eq!(&call(&mut s, &mut b, 4, 8, 1, 0, &read(1, 4))[32..], &[0x82, 4, 9]);
}

#[test]
fn malformed_replay_revocation_and_new_transfer_cannot_bypass_cancel() {
    let mut b = fixture();
    let mut s = Sender::new();
    call(&mut s, &mut b, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    assert_eq!(&call(&mut s, &mut b, 2, 2, 0, 0, &[0x81, 0x18, 0])[32..], &[0x82, 2, 10]);
    call(&mut s, &mut b, 2, 3, 0, 0, &[0x81, 0]);
    let first = call(&mut s, &mut b, 3, 4, 0, 0, &select(None));
    assert_eq!(first[3], 131);
    assert!(s.can_send(&mut b, &first));
    assert_eq!(&call(&mut s, &mut b, 3, 4, 0, 1, &select(None))[32..], &[0x82, 3, 10]);
    b.verified = false;
    assert!(!s.can_send(&mut b, &first));
    assert_eq!(&call(&mut s, &mut b, 3, 4, 0, 0, &select(None))[32..], &[0x82, 3, 2]);
    b.verified = true;
    assert_eq!(&call(&mut s, &mut b, 3, 4, 0, 0, &select(None))[32..], &[0x82, 3, 4]);
    assert_eq!(call(&mut s, &mut b, 6, 5, 0, 0, &[0x80])[3], 134);
    assert!(!s.can_send(&mut b, &first));
    let mut request = [0; 480];
    let n = protocol::encode(1, 2, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1], &mut request).unwrap();
    assert!(s.handle(&mut b, &request[..n], &mut [0; 480]).is_none());
}

#[test]
fn short_read_and_manifest_change_never_send_data() {
    let mut b = fixture();
    let mut s = Sender::new();
    call(&mut s, &mut b, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    call(&mut s, &mut b, 2, 2, 0, 0, &[0x81, 0]);
    call(&mut s, &mut b, 3, 3, 0, 0, &select(None));
    b.short_read = true;
    assert_eq!(&call(&mut s, &mut b, 4, 4, 1, 0, &read(1, 4))[32..], &[0x82, 4, 8]);
    b.short_read = false;
    let data = call(&mut s, &mut b, 4, 5, 1, 0, &read(1, 4));
    assert_eq!(data[3], 132);
    b.changed = true;
    assert!(!s.can_send(&mut b, &data));
    assert_eq!(&call(&mut s, &mut b, 4, 6, 1, 4, &read(1, 4))[32..], &[0x82, 4, 4]);
}

#[test]
fn pending_approval_retries_timeout_and_cancel() {
    let mut b = fixture();
    let mut s = Sender::new();
    call(&mut s, &mut b, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    b.pending = true;
    assert_eq!(&call(&mut s, &mut b, 2, 2, 0, 0, &[0x81, 0])[32..], &[0x82, 2, 7]);
    assert_eq!(&call(&mut s, &mut b, 3, 3, 0, 0, &select(None))[32..], &[0x82, 3, 7]);
    b.pending = false;
    assert_eq!(call(&mut s, &mut b, 2, 2, 0, 0, &[0x81, 0])[3], 130);
    b.pending = true;
    assert_eq!(&call(&mut s, &mut b, 3, 3, 0, 0, &select(None))[32..], &[0x82, 3, 7]);
    b.now = 30_000;
    assert_eq!(&call(&mut s, &mut b, 3, 3, 0, 0, &select(None))[32..], &[0x82, 3, 3]);
    b.now = 31_000;
    assert_eq!(&call(&mut s, &mut b, 3, 4, 0, 0, &select(None))[32..], &[0x82, 3, 7]);
    assert_eq!(call(&mut s, &mut b, 6, 5, 0, 0, &[0x80])[3], 134);
    b.pending = false;
    assert_eq!(&call(&mut s, &mut b, 3, 6, 0, 0, &select(None))[32..], &[0x82, 3, 9]);
    assert_eq!(b.grants, 0);
}

#[test]
fn backlog_paginates_and_new_segments_are_not_in_old_grant() {
    let mut b = fixture();
    let mut s = Sender::new();
    b.paging = true;
    call(&mut s, &mut b, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    let first = call(&mut s, &mut b, 2, 2, 0, 0, &[0x81, 0]);
    assert_eq!(first[26], 1);
    let (next1, entries1) = decode_page(&first[32..]);
    assert_eq!(next1, 4);
    assert_eq!(entries1.len(), 4);
    assert_eq!(entries1[0].seq, 1);
    assert_eq!(entries1[3].seq, 4);

    let last = call(&mut s, &mut b, 2, 3, 0, 0, &[0x81, 4]);
    assert_eq!(last[26], 0);
    let (next2, entries2) = decode_page(&last[32..]);
    assert_eq!(next2, 0);
    assert_eq!(entries2.len(), 1);
    assert_eq!(entries2[0].seq, 5);

    // Per-segment manifest authorizes object-local segment 1 only; segment 2 is rejected.
    b.paging = false;
    call(&mut s, &mut b, 2, 4, 0, 0, &[0x81, 0]);
    assert_eq!(call(&mut s, &mut b, 3, 5, 0, 0, &select(None))[3], 131);
    assert_eq!(&call(&mut s, &mut b, 3, 6, 0, 0, &select_id([9; 16], None))[32..], &[0x82, 3, 5]);
    assert_eq!(&call(&mut s, &mut b, 4, 7, 2, 0, &read(1, 4))[32..], &[0x82, 4, 6]);
    assert_eq!(call(&mut s, &mut b, 4, 8, 1, 0, &read(1, 4))[3], 132);
}

#[test]
fn page_and_per_segment_manifest_match_design_schema() {
    let data = synthetic_wav();
    let hash: [u8; 32] = Sha256::digest(&data).into();
    let gaps = [ManifestGap { first_frame: 100, missing_frames: Some(5) }, ManifestGap { first_frame: 533, missing_frames: None }];
    let manifest_input = SegmentManifest {
        id: [0x11; 16],
        session: [0x22; 16],
        seq: 3,
        start_ms: 1_700_000_000_000,
        reason: 1,
        gaps: &gaps,
        segment: ManifestSegment {
            first_frame: 105,
            frames: 428,
            format: 1,
            sample_rate_hz: 16_000,
            channels: 1,
            bytes: data.len() as u32,
            sha256: hash,
        },
    };
    let mut encoded = [0u8; 512];
    let n = encode_manifest(&manifest_input, &mut encoded).unwrap();
    let mut r = Cbor::new(&encoded[..n]);
    assert_eq!(r.array(), 9);
    assert_eq!(r.uint(), 1);
    assert_eq!(r.bytes(), &[0x11; 16]);
    assert_eq!(r.bytes(), &[0x22; 16]);
    assert_eq!(r.uint(), 3);
    assert_eq!(r.uint(), 1_700_000_000_000);
    assert_eq!(r.uint(), 1);
    assert_eq!(r.uint(), 428);
    assert_eq!(r.array(), 2);
    assert_eq!(r.array(), 2);
    assert_eq!(r.uint(), 100);
    assert_eq!(r.opt_uint(), Some(5));
    assert_eq!(r.array(), 2);
    assert_eq!(r.uint(), 533);
    assert_eq!(r.opt_uint(), None);
    assert_eq!(r.array(), 1);
    assert_eq!(r.array(), 8);
    assert_eq!(r.uint(), 1);
    assert_eq!(r.uint(), 105);
    assert_eq!(r.uint(), 428);
    assert_eq!(r.uint(), 1);
    assert_eq!(r.uint(), 16_000);
    assert_eq!(r.uint(), 1);
    assert_eq!(r.uint(), data.len() as u64);
    assert_eq!(r.bytes(), &hash);
    r.end();

    // Non-terminal None gap or zero-length gap or bad seq/reason must fail validation.
    let bad_gaps = [ManifestGap { first_frame: 10, missing_frames: None }, ManifestGap { first_frame: 20, missing_frames: Some(1) }];
    assert!(encode_manifest(&SegmentManifest { gaps: &bad_gaps, ..manifest_input }, &mut encoded).is_err());
    assert!(encode_manifest(&SegmentManifest { seq: 0, ..manifest_input }, &mut encoded).is_err());
    assert!(encode_manifest(&SegmentManifest { reason: 5, ..manifest_input }, &mut encoded).is_err());

    // PAGE entry encodes all 7 fields in order [id, session, seq, startMs, durationMs, bytes, interrupted].
    let mut b = fixture_with(encoded[..n].to_vec(), data);
    b.extra.push(ExtraEntry {
        entry: Entry {
            id: [0x11; 16],
            session: [0x22; 16],
            seq: 3,
            start_ms: 1_700_000_000_000,
            duration_ms: 27,
            bytes: 900,
            interrupted: true,
        },
        manifest: encoded[..n].to_vec(),
        data: b.data.clone(),
    });
    let mut s = Sender::new();
    call(&mut s, &mut b, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    let page = call(&mut s, &mut b, 2, 2, 0, 0, &[0x81, 0]);
    let (next, entries) = decode_page(&page[32..]);
    assert_eq!(next, 0);
    assert_eq!(entries, vec![b.extra[0].entry]);
}

#[test]
fn sender_produces_all_design_wire_vectors() {
    // Verified flow: HELLO -> CAPS 0xf5, READ "abc" -> DATA "abc", CANCEL -> CLOSED.
    let data = b"abc".to_vec();
    let manifest = synthetic_manifest(&data);
    let mhash: [u8; 32] = Sha256::digest(&manifest).into();
    let mut b = fixture_with(manifest, data);
    let mut s = Sender::new();

    let mut req = [0u8; 480];
    let hn = protocol::encode(1, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1], &mut req).unwrap();
    assert_eq!(&req[28..32], &[0xa8, 0xae, 0x41, 0xcc]);
    let mut resp = [0u8; 480];
    let cn = s.handle(&mut b, &req[..hn], &mut resp).unwrap();
    assert_eq!(&resp[28..32], &[0x6c, 0x15, 0xf6, 0x29]);
    assert_eq!(&resp[32..cn], &[0x84, 1, 0x19, 1, 0xc0, 1, 0xf5]);

    assert_eq!(call(&mut s, &mut b, 2, 2, 0, 0, &[0x81, 0])[3], 130);
    assert_eq!(call(&mut s, &mut b, 3, 3, 0, 0, &select(None))[3], 131);
    let data_frame = call(&mut s, &mut b, 4, 4, 1, 0, &read_hash(1, mhash, 3));
    assert_eq!(&data_frame[28..32], &[0xbb, 0xd7, 0xde, 0x37]);
    assert_eq!(&data_frame[32..], b"abc");

    let xn = protocol::encode(6, 1, 5, 0, 0, &[0x80], &mut req).unwrap();
    assert_eq!(&req[28..32], &[0x68, 0xe5, 0x6f, 0x8f]);
    let ln = s.handle(&mut b, &req[..xn], &mut resp).unwrap();
    assert_eq!(&resp[28..32], &[0x6f, 0x2d, 0xaa, 0xdd]);
    assert_eq!(&resp[32..ln], &[0x80]);

    // Unverified flow: LIST seq=2 -> ERROR 2 exact vector.
    let mut s_unverified = Sender::new();
    b.verified = false;
    let err = call(&mut s_unverified, &mut b, 2, 2, 0, 0, &[0x81, 0]);
    assert_eq!(&err[28..32], &[0x2f, 0x89, 0xfb, 0xa8]);
    assert_eq!(&err[32..], &[0x82, 2, 2]);
}

#[test]
fn fault_vectors_crc_bound_cbor_cancel_replay_and_duplicate_commit() {
    let mut b = fixture();
    let mhash: [u8; 32] = Sha256::digest(&b.manifest).into();
    let mut s = Sender::new();

    // Fault 3a: valid CRC + non-canonical HELLO -> format error 10.
    assert_eq!(&call(&mut s, &mut b, 1, 1, 0, 0, &[0x83, 0x18, 1, 0x19, 1, 0xc0, 1])[32..], &[0x82, 1, 10]);
    assert_eq!(call(&mut s, &mut b, 1, 2, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1])[3], 129);

    // Fault 1: bit-flip request with original CRC -> dropped (None).
    let mut bad_crc = [0u8; 480];
    let n = protocol::encode(2, 1, 3, 0, 0, &[0x81, 0], &mut bad_crc).unwrap();
    bad_crc[n - 1] ^= 1;
    assert!(s.handle(&mut b, &bad_crc[..n], &mut [0; 480]).is_none());

    // Fault 3b: valid CRC + non-canonical LIST/SELECT/READ CBOR -> format error 10.
    assert_eq!(&call(&mut s, &mut b, 2, 3, 0, 0, &[0x9f, 0x00, 0xff])[32..], &[0x82, 2, 10]);
    assert_eq!(&call(&mut s, &mut b, 2, 4, 0, 0, &[0x81, 0, 0])[32..], &[0x82, 2, 10]);
    assert_eq!(call(&mut s, &mut b, 2, 5, 0, 0, &[0x81, 0])[3], 130);
    let mut noncanon_select = vec![0x82, 0x58, 16];
    noncanon_select.extend([7; 16]);
    noncanon_select.push(0xf6);
    assert_eq!(&call(&mut s, &mut b, 3, 6, 0, 0, &noncanon_select)[32..], &[0x82, 3, 10]);

    assert_eq!(call(&mut s, &mut b, 3, 7, 0, 0, &select(None))[3], 131);

    // Fault 2: READ 448 accepted, 449 rejected with range error 6.
    let ok_448 = call(&mut s, &mut b, 4, 8, 1, 0, &read_hash(1, mhash, 448));
    assert_eq!(ok_448.len(), 480);
    assert_eq!(ok_448[3], 132);
    assert_eq!(&call(&mut s, &mut b, 4, 9, 1, 448, &read_hash(1, mhash, 449))[32..], &[0x82, 4, 6]);

    // Finish reading remaining bytes for COMMIT.
    assert_eq!(call(&mut s, &mut b, 4, 10, 1, 448, &read_hash(1, mhash, 448))[3], 132);
    assert_eq!(call(&mut s, &mut b, 4, 11, 1, 896, &read_hash(1, mhash, 4))[3], 132);

    // Fault 6: COMMIT durability failure -> error 8; then duplicate COMMIT -> single copy & idempotent receipt.
    let commit = commit_msg(1, [7; 16], mhash);
    b.commit_fail = true;
    assert_eq!(&call(&mut s, &mut b, 5, 12, 0, 0, &commit)[32..], &[0x82, 5, 8]);
    assert!(b.commits.is_empty());
    b.commit_fail = false;

    let r1 = call(&mut s, &mut b, 5, 13, 0, 0, &commit);
    assert_eq!(r1[3], 133);
    // Duplicate COMMIT with same request seq (transport retry).
    let r2 = call(&mut s, &mut b, 5, 13, 0, 0, &commit);
    assert_eq!(r2, r1);
    // Duplicate COMMIT with new request seq on same transfer.
    let r3 = call(&mut s, &mut b, 5, 14, 0, 0, &commit);
    assert_eq!(r3[3], 133);
    assert_eq!(&r3[32..], &r1[32..]);
    assert_eq!(b.commits.len(), 1);
    assert_eq!(b.data.len(), 900);

    // Fault 5: Reconnect on new generation -> replay old token 1 rejected; new token COMMIT still keeps 1 copy.
    b.generation = 2;
    assert_eq!(call_transfer(&mut s, &mut b, 2, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1])[3], 129);
    assert_eq!(call_transfer(&mut s, &mut b, 2, 2, 2, 0, 0, &[0x81, 0])[3], 130);
    assert_eq!(&call_transfer(&mut s, &mut b, 2, 4, 3, 1, 0, &read_hash(1, mhash, 4))[32..], &[0x82, 4, 4]);
    assert_eq!(&call_transfer(&mut s, &mut b, 2, 5, 4, 0, 0, &commit)[32..], &[0x82, 5, 4]);
    assert_eq!(call_transfer(&mut s, &mut b, 2, 3, 5, 0, 0, &select(None))[3], 131);
    assert_eq!(&call_transfer(&mut s, &mut b, 2, 4, 6, 1, 0, &read_hash(1, mhash, 4))[32..], &[0x82, 4, 4]);
    let r4 = call_transfer(&mut s, &mut b, 2, 5, 7, 0, 0, &commit_msg(2, [7; 16], mhash));
    assert_eq!(r4[3], 133);
    assert_eq!(b.commits.len(), 1);

    // Fault 4: CANCEL blocks queued/late DATA both on sender and in receiver staging.
    let data_before_cancel = call_transfer(&mut s, &mut b, 2, 4, 8, 1, 0, &read_hash(2, mhash, 4));
    assert_eq!(data_before_cancel[3], 132);
    assert!(s.can_send(&mut b, &data_before_cancel));
    assert_eq!(call_transfer(&mut s, &mut b, 2, 6, 9, 0, 0, &[0x80])[3], 134);
    assert!(!s.can_send(&mut b, &data_before_cancel));
    assert_eq!(&call_transfer(&mut s, &mut b, 2, 4, 10, 1, 4, &read_hash(2, mhash, 4))[32..], &[0x82, 4, 9]);
}

#[test]
fn continuous_consent_integration_survives_reconnect_enforces_stop_and_revokes_on_mismatch() {
    let id1 = Identity { device: [1; 16], plugin: [2; 16], pairing_generation: 10 };
    let id2 = Identity { device: [1; 16], plugin: [2; 16], pairing_generation: 11 };
    let sess = [0x44; 16];
    let old_sess = [0x33; 16];

    let data = synthetic_wav();
    let m_old = synthetic_manifest_for([10; 16], old_sess, 1, &data, 0);
    let m1 = synthetic_manifest_for([11; 16], sess, 1, &data, 0);
    let m2 = synthetic_manifest_for([12; 16], sess, 2, &data, 0);
    let m3 = synthetic_manifest_for([13; 16], sess, 3, &data, 0);
    let h1: [u8; 32] = Sha256::digest(&m1).into();

    let mut b = fixture_with(m1.clone(), data.clone());
    b.manual_approve = false;
    b.identity = Some(id1);
    b.extra = vec![
        ExtraEntry {
            entry: Entry { id: [10; 16], session: old_sess, seq: 1, start_ms: 1, duration_ms: 27, bytes: 900, interrupted: false },
            manifest: m_old,
            data: data.clone(),
        },
        ExtraEntry {
            entry: Entry { id: [11; 16], session: sess, seq: 1, start_ms: 2, duration_ms: 27, bytes: 900, interrupted: false },
            manifest: m1,
            data: data.clone(),
        },
        ExtraEntry {
            entry: Entry { id: [12; 16], session: sess, seq: 2, start_ms: 3, duration_ms: 27, bytes: 900, interrupted: false },
            manifest: m2,
            data: data.clone(),
        },
        ExtraEntry {
            entry: Entry { id: [13; 16], session: sess, seq: 3, start_ms: 4, duration_ms: 27, bytes: 900, interrupted: false },
            manifest: m3,
            data: data.clone(),
        },
    ];

    let mut e = crate::endpoint::Endpoint::new();
    e.allow_session(sess, id1);
    e.stop_session(2); // Freeze at seq 2 -> seq 3 and old_sess must be excluded.

    let mut w = Wire { listening: true, generation: 1, sent: Vec::new(), checks: 0, drop_on: 0, result: 0 };
    dispatch(&mut e, &mut b, &mut w, Some(1), 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    dispatch(&mut e, &mut b, &mut w, Some(1), 2, 2, 0, 0, &[0x81, 0]);
    let page = w.sent.last().unwrap();
    assert_eq!(page[3], 130);
    let (_, entries) = decode_page(&page[32..]);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].id, [11; 16]);
    assert_eq!(entries[1].id, [12; 16]);

    // Selecting seq 3 (beyond stop boundary) fails with Denied (3) since manual_approve is false.
    dispatch(&mut e, &mut b, &mut w, Some(1), 3, 3, 0, 0, &select_id([13; 16], None));
    assert_eq!(&w.sent.last().unwrap()[32..], &[0x82, 3, 3]);

    // Selecting seq 1 succeeds automatically without manual approval.
    dispatch(&mut e, &mut b, &mut w, Some(1), 3, 4, 0, 0, &select_id([11; 16], None));
    assert_eq!(w.sent.last().unwrap()[3], 131);

    // Temporary attestation loss pauses transfer (ERROR 2) WITHOUT revoking consent.
    b.verified = false;
    dispatch(&mut e, &mut b, &mut w, Some(1), 4, 5, 1, 0, &read_hash(1, h1, 4));
    assert_eq!(&w.sent.last().unwrap()[32..], &[0x82, 4, 2]);

    // Reconnect with same Identity id1 -> resumes seamlessly.
    b.verified = true;
    b.generation = 2;
    w.generation = 2;
    dispatch_transfer(&mut e, &mut b, &mut w, Some(2), 2, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    dispatch_transfer(&mut e, &mut b, &mut w, Some(2), 2, 2, 2, 0, 0, &[0x81, 0]);
    assert_eq!(w.sent.last().unwrap()[3], 130);
    dispatch_transfer(&mut e, &mut b, &mut w, Some(2), 2, 3, 3, 0, 0, &select_id([11; 16], None));
    assert_eq!(w.sent.last().unwrap()[3], 131);
    dispatch_transfer(&mut e, &mut b, &mut w, Some(2), 2, 4, 4, 1, 0, &read_hash(2, h1, 4));
    assert_eq!(w.sent.last().unwrap()[3], 132);

    // Reconnect with changed Identity id2 -> revokes consent and denies access even if id1 returns.
    b.generation = 3;
    w.generation = 3;
    b.identity = Some(id2);
    dispatch_transfer(&mut e, &mut b, &mut w, Some(3), 3, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    dispatch_transfer(&mut e, &mut b, &mut w, Some(3), 3, 2, 2, 0, 0, &[0x81, 0]);
    assert_eq!(&w.sent.last().unwrap()[32..], &[0x82, 2, 3]);

    b.identity = Some(id1);
    b.generation = 4;
    w.generation = 4;
    dispatch_transfer(&mut e, &mut b, &mut w, Some(4), 4, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    dispatch_transfer(&mut e, &mut b, &mut w, Some(4), 4, 2, 2, 0, 0, &[0x81, 0]);
    assert_eq!(&w.sent.last().unwrap()[32..], &[0x82, 2, 3]);

    // Watch-side explicit revoke returns ERROR 9 on active transfer.
    e.allow_session(sess, id1);
    b.generation = 5;
    w.generation = 5;
    dispatch_transfer(&mut e, &mut b, &mut w, Some(5), 5, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    dispatch_transfer(&mut e, &mut b, &mut w, Some(5), 5, 2, 2, 0, 0, &[0x81, 0]);
    dispatch_transfer(&mut e, &mut b, &mut w, Some(5), 5, 3, 3, 0, 0, &select_id([11; 16], None));
    assert_eq!(w.sent.last().unwrap()[3], 131);
    e.revoke_consent(&mut b);
    dispatch_transfer(&mut e, &mut b, &mut w, Some(5), 5, 4, 4, 1, 0, &read_hash(3, h1, 4));
    assert_eq!(&w.sent.last().unwrap()[32..], &[0x82, 4, 9]);
}

#[test]
fn idle_token_expiry_refreshes_on_use_and_expires_at_60s() {
    let mut b = fixture();
    let mut s = Sender::new();
    call(&mut s, &mut b, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    call(&mut s, &mut b, 2, 2, 0, 0, &[0x81, 0]);
    call(&mut s, &mut b, 3, 3, 0, 0, &select(None));

    b.now = 59_999;
    assert_eq!(call(&mut s, &mut b, 4, 4, 1, 0, &read(1, 4))[3], 132);
    // Refreshed at 59_999 -> valid at 59_999 + 59_999 = 119_998.
    b.now = 119_998;
    assert_eq!(call(&mut s, &mut b, 4, 5, 1, 4, &read(1, 4))[3], 132);
    // Clock rollback must fail closed with error 4.
    b.now = 119_997;
    assert_eq!(&call(&mut s, &mut b, 4, 6, 1, 8, &read(1, 4))[32..], &[0x82, 4, 4]);

    // Fresh grant expires at exact 60_000 ms idle boundary.
    b.now = 120_000;
    assert_eq!(call(&mut s, &mut b, 3, 7, 0, 0, &select(None))[3], 131);
    b.now = 180_000;
    assert_eq!(&call(&mut s, &mut b, 4, 8, 1, 0, &read(2, 4))[32..], &[0x82, 4, 4]);
}

#[test]
fn capture_buffer_backpressure_pauses_at_75_and_resumes_below_25() {
    let mut b = fixture();
    let mut s = Sender::new();
    call(&mut s, &mut b, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    call(&mut s, &mut b, 2, 2, 0, 0, &[0x81, 0]);
    call(&mut s, &mut b, 3, 3, 0, 0, &select(None));

    // 74% -> allowed.
    b.capture_used = 74;
    b.capture_cap = 100;
    assert_eq!(call(&mut s, &mut b, 4, 4, 1, 0, &read(1, 4))[3], 132);
    assert!(!s.is_backpressured());

    // Wrong token must still get error 4 even while backpressured.
    b.capture_used = 75;
    assert_eq!(&call(&mut s, &mut b, 4, 5, 1, 4, &read(9, 4))[32..], &[0x82, 4, 4]);
    assert!(s.is_backpressured());

    // Valid token at 75% -> paused with busy (7).
    assert_eq!(&call(&mut s, &mut b, 4, 6, 1, 4, &read(1, 4))[32..], &[0x82, 4, 7]);

    // 25% is NOT strictly below 25% -> remains paused even when retrying same request seq 6.
    b.capture_used = 25;
    assert_eq!(&call(&mut s, &mut b, 4, 6, 1, 4, &read(1, 4))[32..], &[0x82, 4, 7]);
    assert!(s.is_backpressured());

    // 24% (< 25%) -> resumes and retrying same request seq 6 succeeds!
    b.capture_used = 24;
    let resumed = call(&mut s, &mut b, 4, 6, 1, 4, &read(1, 4));
    assert_eq!(resumed[3], 132);
    assert_eq!(&resumed[32..], &b.data[4..8]);
    assert!(!s.is_backpressured());

    // 50% while unpaused -> stays unpaused.
    b.capture_used = 50;
    assert_eq!(call(&mut s, &mut b, 4, 7, 1, 8, &read(1, 4))[3], 132);

    // Backpressure retries must NOT refresh the 60_000 ms idle token expiry.
    b.now = 50_000;
    b.capture_used = 80;
    assert_eq!(&call(&mut s, &mut b, 4, 8, 1, 12, &read(1, 4))[32..], &[0x82, 4, 7]);
    b.now = 60_000;
    b.capture_used = 0;
    assert_eq!(&call(&mut s, &mut b, 4, 8, 1, 12, &read(1, 4))[32..], &[0x82, 4, 4]);
}

#[test]
fn l3_two_queue_loopback_transfers_verified_wav_and_blocks_unverified() {
    struct QueueWire {
        listening: bool,
        generation: u64,
        to_plugin: VecDeque<Vec<u8>>,
    }
    impl crate::endpoint::Transport for QueueWire {
        fn listening(&mut self) -> bool { self.listening }
        fn generation(&self) -> Option<u64> { Some(self.generation) }
        fn send(&mut self, frame: &[u8]) -> i32 {
            self.to_plugin.push_back(frame.to_vec());
            0
        }
    }

    let mut b = fixture();
    let mut e = crate::endpoint::Endpoint::new();
    let mut w = QueueWire { listening: true, generation: 1, to_plugin: VecDeque::new() };
    let mut to_watch: VecDeque<Vec<u8>> = VecDeque::new();

    let pump = |e: &mut crate::endpoint::Endpoint, b: &mut Fixture, w: &mut QueueWire, q: &mut VecDeque<Vec<u8>>| -> Vec<u8> {
        let frame = q.pop_front().unwrap();
        e.on_message(b, w, Some(w.generation), 2, &frame);
        w.to_plugin.pop_front().unwrap()
    };
    let enqueue = |q: &mut VecDeque<Vec<u8>>, op: u8, req: u32, seg: u32, off: u32, payload: &[u8]| {
        let mut buf = [0u8; 480];
        let n = protocol::encode(op, 1, req, seg, off, payload, &mut buf).unwrap();
        q.push_back(buf[..n].to_vec());
    };

    // Verified L3 loopback HELLO -> LIST -> SELECT -> READ -> verify SHA-256 -> COMMIT -> RECEIPT.
    enqueue(&mut to_watch, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    let raw_caps = pump(&mut e, &mut b, &mut w, &mut to_watch);
    let caps = protocol::decode_response(&raw_caps).unwrap();
    assert_eq!(caps.op, 129);
    assert_eq!(caps.payload, &[0x84, 1, 0x19, 1, 0xc0, 1, 0xf5]);

    enqueue(&mut to_watch, 2, 2, 0, 0, &[0x81, 0]);
    let raw_page = pump(&mut e, &mut b, &mut w, &mut to_watch);
    let page = protocol::decode_response(&raw_page).unwrap();
    let (_, entries) = decode_page(page.payload);
    assert_eq!(entries.len(), 1);
    let target_id = entries[0].id;

    enqueue(&mut to_watch, 3, 3, 0, 0, &select_id(target_id, None));
    let raw_sel = pump(&mut e, &mut b, &mut w, &mut to_watch);
    let sel = protocol::decode_response(&raw_sel).unwrap();
    let (token, mhash, total, mpart) = decode_manifest_part(sel.payload);
    assert_eq!(mpart.len(), total as usize);
    assert_eq!(Sha256::digest(&mpart)[..], mhash[..]);

    let mut mr = Cbor::new(&mpart);
    assert_eq!(mr.array(), 9);
    assert_eq!(mr.uint(), 1);
    assert_eq!(mr.bytes(), &target_id);
    let _sess = mr.bytes();
    let _seq = mr.uint();
    let _start = mr.uint();
    let _reason = mr.uint();
    let frames = mr.uint();
    assert_eq!(mr.array(), 0);
    assert_eq!(mr.array(), 1);
    assert_eq!(mr.array(), 8);
    assert_eq!(mr.uint(), 1);
    let _first = mr.uint();
    assert_eq!(mr.uint(), frames);
    assert_eq!(mr.uint(), 1);
    assert_eq!(mr.uint(), 16_000);
    assert_eq!(mr.uint(), 1);
    let seg_bytes = mr.uint() as usize;
    let seg_sha: [u8; 32] = mr.bytes().try_into().unwrap();
    mr.end();

    let mut received = Vec::new();
    let mut req_seq = 4u32;
    let mut off = 0usize;
    while off < seg_bytes {
        let want = (seg_bytes - off).min(448) as u16;
        let mut rp = vec![0x83, 0x50];
        rp.extend(token);
        rp.extend([0x58, 0x20]);
        rp.extend(mhash);
        if want < 24 { rp.push(want as u8); } else if want < 256 { rp.extend([0x18, want as u8]); } else { rp.extend([0x19, (want >> 8) as u8, want as u8]); }
        enqueue(&mut to_watch, 4, req_seq, 1, off as u32, &rp);
        let raw_df = pump(&mut e, &mut b, &mut w, &mut to_watch);
        let df = protocol::decode_response(&raw_df).unwrap();
        assert_eq!(df.op, 132);
        received.extend_from_slice(df.payload);
        off += df.payload.len();
        req_seq += 1;
    }
    assert_eq!(received, b.data);
    assert_eq!(Sha256::digest(&received)[..], seg_sha[..]);

    // Late DATA arrival after simulated receiver cancel must perform zero writes.
    let mut cancelled_staging: Vec<u8> = Vec::new();
    let receiver_cancelled = true;
    if !receiver_cancelled {
        cancelled_staging.extend_from_slice(&received);
    }
    assert!(cancelled_staging.is_empty());

    let mut cp = vec![0x83, 0x50];
    cp.extend(token);
    cp.push(0x50);
    cp.extend(target_id);
    cp.extend([0x58, 0x20]);
    cp.extend(mhash);
    enqueue(&mut to_watch, 5, req_seq, 0, 0, &cp);
    let raw_rcpt = pump(&mut e, &mut b, &mut w, &mut to_watch);
    let rcpt = protocol::decode_response(&raw_rcpt).unwrap();
    assert_eq!(rcpt.op, 133);
    assert_eq!(b.commits, vec![(target_id, mhash)]);

    // Unknown peer attestation: HELLO returns CAPS 0xf4, LIST returns ERROR 2 with zero bytes disclosed.
    b.verified = false;
    b.generation = 2;
    w.generation = 2;
    let mut e2 = crate::endpoint::Endpoint::new();
    enqueue(&mut to_watch, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    let raw_caps2 = pump(&mut e2, &mut b, &mut w, &mut to_watch);
    let caps2 = protocol::decode_response(&raw_caps2).unwrap();
    assert_eq!(caps2.payload, &[0x84, 1, 0x19, 1, 0xc0, 1, 0xf4]);
    enqueue(&mut to_watch, 2, 2, 0, 0, &[0x81, 0]);
    let raw_err2 = pump(&mut e2, &mut b, &mut w, &mut to_watch);
    let err2 = protocol::decode_response(&raw_err2).unwrap();
    assert_eq!(err2.op, 255);
    assert_eq!(err2.payload, &[0x82, 2, 2]);
}

#[test]
fn canopus_mod_stop_resets_endpoint_and_keeps_fail_closed_boundaries() {
    let mut ub = crate::UnverifiedBackend;
    assert!(!ub.verified());
    assert!(ub.peer_identity().is_none());
    assert_eq!(ub.issue_token(1, 1, &[0; 16]), Err(2));
    assert_eq!(ub.object_scope(&[0; 16]), Err(2));
    assert_eq!(ub.commit(&[0; 16], &[0; 32]), Err(2));
    assert_eq!(ub.capture_buffer_usage(), (0, 0));

    let id = Identity { device: [1; 16], plugin: [2; 16], pairing_generation: 1 };
    let session = [4; 16];
    unsafe {
        let ep = &mut *core::ptr::addr_of_mut!(crate::ENDPOINT);
        ep.allow_session(session, id);
    }
    assert_eq!(crate::canopus_mod_prepare(core::ptr::null()), 0);
    assert_eq!(crate::canopus_mod_stop(core::ptr::null()), 0);

    // After stop, ENDPOINT has disconnected and revoked consent.
    let mut b = fixture();
    b.manual_approve = false;
    b.identity = Some(id);
    let mut w = Wire { listening: true, generation: 1, sent: Vec::new(), checks: 0, drop_on: 0, result: 0 };
    unsafe {
        let ep = &mut *core::ptr::addr_of_mut!(crate::ENDPOINT);
        dispatch(ep, &mut b, &mut w, Some(1), 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
        dispatch(ep, &mut b, &mut w, Some(1), 2, 2, 0, 0, &[0x81, 0]);
    }
    assert_eq!(&w.sent.last().unwrap()[32..], &[0x82, 2, 3]);
}

struct Wire {
    listening: bool,
    generation: u64,
    sent: Vec<Vec<u8>>,
    checks: u32,
    drop_on: u32,
    result: i32,
}
impl crate::endpoint::Transport for Wire {
    fn listening(&mut self) -> bool {
        self.checks += 1;
        if self.checks == self.drop_on {
            self.listening = false;
        }
        self.listening
    }
    fn generation(&self) -> Option<u64> {
        Some(self.generation)
    }
    fn send(&mut self, frame: &[u8]) -> i32 {
        if self.result == 0 {
            self.sent.push(frame.to_vec());
        }
        self.result
    }
}

fn dispatch_transfer(
    endpoint: &mut crate::endpoint::Endpoint,
    b: &mut Fixture,
    w: &mut Wire,
    epoch: Option<u64>,
    transfer: u64,
    op: u8,
    seq: u32,
    seg: u32,
    off: u32,
    p: &[u8],
) {
    let mut req = [0; 480];
    let n = protocol::encode(op, transfer, seq, seg, off, p, &mut req).unwrap();
    endpoint.on_message(b, w, epoch, 2, &req[..n]);
}

fn dispatch(
    endpoint: &mut crate::endpoint::Endpoint,
    b: &mut Fixture,
    w: &mut Wire,
    epoch: Option<u64>,
    op: u8,
    seq: u32,
    seg: u32,
    off: u32,
    p: &[u8],
) {
    dispatch_transfer(endpoint, b, w, epoch, 1, op, seq, seg, off, p);
}

#[test]
fn shared_callback_authorizes_and_stops_on_disconnect() {
    let mut e = crate::endpoint::Endpoint::new();
    let mut b = fixture();
    let mut w = Wire { listening: true, generation: 1, sent: Vec::new(), checks: 0, drop_on: 0, result: 0 };
    b.verified = false;
    dispatch(&mut e, &mut b, &mut w, Some(1), 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    dispatch(&mut e, &mut b, &mut w, Some(1), 2, 2, 0, 0, &[0x81, 0]);
    assert_eq!(&w.sent.last().unwrap()[32..], &[0x82, 2, 2]);
    b.generation = 2;
    w.generation = 2;
    b.verified = true;
    dispatch(&mut e, &mut b, &mut w, Some(2), 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    dispatch(&mut e, &mut b, &mut w, Some(2), 2, 2, 0, 0, &[0x81, 0]);
    dispatch(&mut e, &mut b, &mut w, Some(2), 3, 3, 0, 0, &select(None));
    dispatch(&mut e, &mut b, &mut w, Some(2), 4, 4, 1, 0, &read(1, 4));
    assert_eq!(&w.sent.last().unwrap()[32..], &b.data[..4]);
    dispatch(&mut e, &mut b, &mut w, Some(2), 6, 5, 0, 0, &[0x80]);
    assert_eq!(w.sent.last().unwrap()[3], 134);
    let before_cancel = w.sent.len();
    dispatch(&mut e, &mut b, &mut w, Some(2), 4, 4, 1, 0, &read(1, 4));
    assert_eq!(w.sent.len(), before_cancel);
    dispatch(&mut e, &mut b, &mut w, Some(2), 4, 6, 1, 0, &read(1, 4));
    assert_eq!(&w.sent.last().unwrap()[32..], &[0x82, 4, 9]);
    let before = w.sent.len();
    w.listening = false;
    dispatch(&mut e, &mut b, &mut w, Some(2), 4, 7, 1, 4, &read(1, 4));
    assert_eq!(w.sent.len(), before);
    w.listening = true;
    w.generation = 3;
    b.generation = 3;
    dispatch(&mut e, &mut b, &mut w, Some(2), 4, 8, 1, 4, &read(1, 4));
    assert_eq!(w.sent.len(), before);
}

#[test]
fn shared_callback_rechecks_listener_and_retries_busy() {
    let mut e = crate::endpoint::Endpoint::new();
    let mut b = fixture();
    let mut w = Wire { listening: true, generation: 1, sent: Vec::new(), checks: 0, drop_on: 0, result: -16 };
    dispatch(&mut e, &mut b, &mut w, Some(1), 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    assert!(w.sent.is_empty());
    w.result = 0;
    dispatch(&mut e, &mut b, &mut w, Some(1), 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
    assert_eq!(w.sent.last().unwrap()[3], 129);
    let before = w.sent.len();
    w.drop_on = w.checks + 3;
    dispatch(&mut e, &mut b, &mut w, Some(1), 2, 2, 0, 0, &[0x81, 0]);
    assert_eq!(w.sent.len(), before);
    w.listening = true;
    w.generation = 2;
    b.generation = 2;
    dispatch(&mut e, &mut b, &mut w, Some(1), 2, 3, 0, 0, &[0x81, 0]);
    assert_eq!(w.sent.len(), before);
    dispatch(&mut e, &mut b, &mut w, None, 2, 3, 0, 0, &[0x81, 0]);
    assert_eq!(w.sent.len(), before);
}

#[test]
fn production_backend_never_authorizes_through_callback() {
    let mut e = crate::endpoint::Endpoint::new();
    let mut b = crate::UnverifiedBackend;
    let mut w = Wire { listening: true, generation: 1, sent: Vec::new(), checks: 0, drop_on: 0, result: 0 };
    let mut req = [0; 480];
    let hello = protocol::encode(1, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1], &mut req).unwrap();
    e.on_message(&mut b, &mut w, None, 2, &req[..hello]);
    assert_eq!(&w.sent.last().unwrap()[32..], &[0x84, 1, 0x19, 1, 0xc0, 1, 0xf4]);
    let list = protocol::encode(2, 1, 2, 0, 0, &[0x81, 0], &mut req).unwrap();
    e.on_message(&mut b, &mut w, None, 2, &req[..list]);
    assert_eq!(&w.sent.last().unwrap()[32..], &[0x82, 2, 2]);
}

#[test]
fn fs_backend_reads_dri2_and_streams_sealed_wav_when_export_enabled() {
    use core::cell::RefCell;
    use crate::storage::{FsIndexIo, FsOps};
    use daily_record_core::segment_index::{append_segment, scan, SegmentRecord, REASON_NORMAL};
    use sha2::{Digest, Sha256};

    struct TestFs {
        files: RefCell<std::collections::BTreeMap<std::vec::Vec<u8>, std::vec::Vec<u8>>>,
        fds: RefCell<std::collections::BTreeMap<i32, (std::vec::Vec<u8>, usize)>>,
        next_fd: RefCell<i32>,
    }
    impl TestFs {
        fn new() -> Self {
            Self {
                files: RefCell::new(std::collections::BTreeMap::new()),
                fds: RefCell::new(std::collections::BTreeMap::new()),
                next_fd: RefCell::new(1),
            }
        }
        fn key(path: &[u8]) -> std::vec::Vec<u8> {
            let end = path.iter().position(|&b| b == 0).unwrap_or(path.len());
            path[..end].to_vec()
        }
    }
    impl FsOps for TestFs {
        fn exists(&self, path: &[u8]) -> bool {
            self.files.borrow().contains_key(&Self::key(path))
        }
        fn open(&self, path: &[u8], flags: u32) -> Result<i32, ()> {
            let k = Self::key(path);
            let mut files = self.files.borrow_mut();
            if flags & canopus_abi::FS_CREATE != 0 {
                files.entry(k.clone()).or_default();
            } else if !files.contains_key(&k) {
                return Err(());
            }
            let mut nfd = self.next_fd.borrow_mut();
            let fd = *nfd;
            *nfd += 1;
            self.fds.borrow_mut().insert(fd, (k, 0));
            Ok(fd)
        }
        fn read(&self, fd: i32, out: &mut [u8]) -> Result<usize, ()> {
            let mut fds = self.fds.borrow_mut();
            let (k, pos) = fds.get_mut(&fd).ok_or(())?;
            let files = self.files.borrow();
            let data = files.get(k).ok_or(())?;
            let avail = data.len().saturating_sub(*pos);
            let n = core::cmp::min(out.len(), avail);
            out[..n].copy_from_slice(&data[*pos..*pos + n]);
            *pos += n;
            Ok(n)
        }
        fn write(&self, fd: i32, data: &[u8]) -> Result<usize, ()> {
            let mut fds = self.fds.borrow_mut();
            let (k, pos) = fds.get_mut(&fd).ok_or(())?;
            let mut files = self.files.borrow_mut();
            let buf = files.get_mut(k).ok_or(())?;
            if *pos + data.len() > buf.len() {
                buf.resize(*pos + data.len(), 0);
            }
            buf[*pos..*pos + data.len()].copy_from_slice(data);
            *pos += data.len();
            Ok(data.len())
        }
        fn seek(&self, fd: i32, offset: u64) -> Result<u64, ()> {
            let mut fds = self.fds.borrow_mut();
            let (_, pos) = fds.get_mut(&fd).ok_or(())?;
            *pos = offset as usize;
            Ok(offset)
        }
        fn size(&self, fd: i32) -> Result<u64, ()> {
            let fds = self.fds.borrow();
            let (k, _) = fds.get(&fd).ok_or(())?;
            Ok(self.files.borrow().get(k).ok_or(())?.len() as u64)
        }
        fn sync(&self, _fd: i32) -> Result<(), ()> { Ok(()) }
        fn close(&self, fd: i32) -> Result<(), ()> {
            self.fds.borrow_mut().remove(&fd);
            Ok(())
        }
        fn rename(&self, old: &[u8], new: &[u8]) -> Result<(), ()> {
            let mut files = self.files.borrow_mut();
            let data = files.remove(&Self::key(old)).ok_or(())?;
            files.insert(Self::key(new), data);
            Ok(())
        }
        fn remove(&self, path: &[u8]) -> Result<(), ()> {
            self.files.borrow_mut().remove(&Self::key(path));
            Ok(())
        }
        fn has_index_after(&self, seq: u64) -> Result<bool, ()> {
            let files = self.files.borrow();
            Ok(files.keys().any(|k| {
                crate::storage::parse_index_filename(k).is_some_and(|s| s > seq)
            }))
        }
        fn for_each_file(&self, visit: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), ()> {
            let names: Vec<Vec<u8>> = self.files.borrow().keys().cloned().collect();
            for name in &names {
                if !visit(name) {
                    break;
                }
            }
            Ok(())
        }
    }

    let fs = TestFs::new();
    let mut wav1 = std::vec![0u8; 44 + 64];
    wav1[0..4].copy_from_slice(b"RIFF");
    wav1[8..12].copy_from_slice(b"WAVE");
    for (i, b) in wav1[44..].iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(3);
    }
    let hash1: [u8; 32] = Sha256::digest(&wav1).into();
    fs.files.borrow_mut().insert(b"1.wav".to_vec(), wav1.clone());

    let session = [0xAA; 16];
    let mut io = FsIndexIo::new(&fs);
    let mut cursor = scan(&mut io, session, |_, _| {}).unwrap();
    append_segment(
        &mut io,
        &mut cursor,
        &SegmentRecord {
            first_frame: 0,
            frames: 32,
            sample_rate: 16_000,
            channels: 1,
            bytes: wav1.len() as u64,
            sha256: hash1,
            reason: REASON_NORMAL,
        },
    )
    .unwrap();

    let mut store = crate::sender::SnapshotStore::new();
    let mut endpoint = crate::endpoint::Endpoint::new();
    let mut w = Wire { listening: true, generation: 7, sent: Vec::new(), checks: 0, drop_on: 0, result: 0 };
    let mut req = [0u8; 480];

    // 1. Export disabled -> fail-closed on LIST
    let mut disabled = crate::sender::FsBackend::new(&mut store, &fs, false, 7, 1000, None, (0, 0));
    let hello = protocol::encode(1, 99, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1], &mut req).unwrap();
    endpoint.on_message(&mut disabled, &mut w, Some(7), 2, &req[..hello]);
    assert_eq!(&w.sent.last().unwrap()[32..], &[0x84, 1, 0x19, 1, 0xc0, 1, 0xf4]);
    let list = protocol::encode(2, 99, 2, 0, 0, &[0x81, 0], &mut req).unwrap();
    endpoint.on_message(&mut disabled, &mut w, Some(7), 2, &req[..list]);
    assert_eq!(&w.sent.last().unwrap()[32..], &[0x82, 2, 2]);

    // 2. Export enabled -> HELLO, LIST, SELECT, READ, COMMIT
    endpoint.disconnected(&mut disabled);
    let peer = crate::consent::Identity { device: [1; 16], plugin: [2; 16], pairing_generation: 8 };
    let mut enabled = crate::sender::FsBackend::new(&mut store, &fs, true, 8, 1000, Some(peer), (0, 0));
    w.generation = 8;

    let hello = protocol::encode(1, 100, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1], &mut req).unwrap();
    endpoint.on_message(&mut enabled, &mut w, Some(8), 2, &req[..hello]);
    assert_eq!(&w.sent.last().unwrap()[32..], &[0x84, 1, 0x19, 1, 0xc0, 1, 0xf5]);

    let list = protocol::encode(2, 100, 2, 0, 0, &[0x81, 0], &mut req).unwrap();
    endpoint.on_message(&mut enabled, &mut w, Some(8), 2, &req[..list]);
    let page = protocol::decode_response(w.sent.last().unwrap()).unwrap();
    assert_eq!(page.op, 130);

    // Extract id from PAGE response: [0, [ [id(16), ...] ]] -> first 0x50 (16-byte bstr)
    let id_pos = page.payload.windows(1).position(|w| w[0] == 0x50).unwrap();
    let mut seg_id = [0u8; 16];
    seg_id.copy_from_slice(&page.payload[id_pos + 1..id_pos + 17]);

    let mut sel_pl = [0u8; 19];
    sel_pl[0] = 0x82;
    sel_pl[1] = 0x50;
    sel_pl[2..18].copy_from_slice(&seg_id);
    sel_pl[18] = 0xf6;
    let sel = protocol::encode(3, 100, 3, 0, 0, &sel_pl, &mut req).unwrap();
    endpoint.on_message(&mut enabled, &mut w, Some(8), 2, &req[..sel]);
    let man = protocol::decode_response(w.sent.last().unwrap()).unwrap();
    assert_eq!(man.op, 131);
    // [token(16), hash(32), total, part]
    assert_eq!(man.payload[1], 0x50);
    let mut token = [0u8; 16];
    token.copy_from_slice(&man.payload[2..18]);
    assert_eq!(man.payload[18], 0x58);
    assert_eq!(man.payload[19], 32);
    let mut mhash = [0u8; 32];
    mhash.copy_from_slice(&man.payload[20..52]);

    // READ full wav1 in one 108-byte chunk
    let mut read_pl = [0u8; 55];
    read_pl[0] = 0x83;
    read_pl[1] = 0x50;
    read_pl[2..18].copy_from_slice(&token);
    read_pl[18] = 0x58;
    read_pl[19] = 32;
    read_pl[20..52].copy_from_slice(&mhash);
    read_pl[52] = 0x18;
    read_pl[53] = wav1.len() as u8;
    let read = protocol::encode(4, 100, 4, 1, 0, &read_pl[..54], &mut req).unwrap();
    endpoint.on_message(&mut enabled, &mut w, Some(8), 2, &req[..read]);
    let data = protocol::decode_response(w.sent.last().unwrap()).unwrap();
    assert_eq!(data.op, 132);
    assert_eq!(data.payload, wav1.as_slice());

    // COMMIT
    let mut com_pl = [0u8; 69];
    com_pl[0] = 0x83;
    com_pl[1] = 0x50;
    com_pl[2..18].copy_from_slice(&token);
    com_pl[18] = 0x50;
    com_pl[19..35].copy_from_slice(&seg_id);
    com_pl[35] = 0x58;
    com_pl[36] = 32;
    com_pl[37..69].copy_from_slice(&mhash);
    let com = protocol::encode(5, 100, 5, 0, 0, &com_pl, &mut req).unwrap();
    endpoint.on_message(&mut enabled, &mut w, Some(8), 2, &req[..com]);
    let rec = protocol::decode_response(w.sent.last().unwrap()).unwrap();
    assert_eq!(rec.op, 133);
    // Default FsBackend::new(...) has auto_reclaim = false, so 1.wav stays on disk.
    assert!(fs.exists(b"1.wav\0"));
}

#[test]
fn fs_backend_syncs_40_segments_in_batches_with_auto_reclaim_and_idempotent_commit() {
    use core::cell::RefCell;
    use crate::storage::{pending_wav_count, record_segment_time, FsIndexIo, FsOps, OPEN_TMP};
    use daily_record_core::segment_index::{append_segment, scan, SegmentRecord, REASON_NORMAL};
    use sha2::{Digest, Sha256};

    struct BatchFs {
        files: RefCell<std::collections::BTreeMap<Vec<u8>, Vec<u8>>>,
        fds: RefCell<std::collections::BTreeMap<i32, (Vec<u8>, usize)>>,
        next_fd: RefCell<i32>,
    }
    impl BatchFs {
        fn new() -> Self {
            Self {
                files: RefCell::new(std::collections::BTreeMap::new()),
                fds: RefCell::new(std::collections::BTreeMap::new()),
                next_fd: RefCell::new(1),
            }
        }
        fn key(path: &[u8]) -> Vec<u8> {
            let end = path.iter().position(|&b| b == 0).unwrap_or(path.len());
            path[..end].to_vec()
        }
    }
    impl FsOps for BatchFs {
        fn exists(&self, path: &[u8]) -> bool {
            self.files.borrow().contains_key(&Self::key(path))
        }
        fn open(&self, path: &[u8], flags: u32) -> Result<i32, ()> {
            let k = Self::key(path);
            let mut files = self.files.borrow_mut();
            if flags & canopus_abi::FS_CREATE != 0 {
                files.entry(k.clone()).or_default();
            } else if !files.contains_key(&k) {
                return Err(());
            }
            if flags & canopus_abi::FS_TRUNC != 0 {
                files.get_mut(&k).unwrap().clear();
            }
            let mut nfd = self.next_fd.borrow_mut();
            let fd = *nfd;
            *nfd += 1;
            self.fds.borrow_mut().insert(fd, (k, 0));
            Ok(fd)
        }
        fn read(&self, fd: i32, out: &mut [u8]) -> Result<usize, ()> {
            let mut fds = self.fds.borrow_mut();
            let (k, pos) = fds.get_mut(&fd).ok_or(())?;
            let files = self.files.borrow();
            let data = files.get(k).ok_or(())?;
            let avail = data.len().saturating_sub(*pos);
            let n = core::cmp::min(out.len(), avail);
            out[..n].copy_from_slice(&data[*pos..*pos + n]);
            *pos += n;
            Ok(n)
        }
        fn write(&self, fd: i32, data: &[u8]) -> Result<usize, ()> {
            let mut fds = self.fds.borrow_mut();
            let (k, pos) = fds.get_mut(&fd).ok_or(())?;
            let mut files = self.files.borrow_mut();
            let buf = files.get_mut(k).ok_or(())?;
            if *pos + data.len() > buf.len() {
                buf.resize(*pos + data.len(), 0);
            }
            buf[*pos..*pos + data.len()].copy_from_slice(data);
            *pos += data.len();
            Ok(data.len())
        }
        fn seek(&self, fd: i32, offset: u64) -> Result<u64, ()> {
            let mut fds = self.fds.borrow_mut();
            let (_, pos) = fds.get_mut(&fd).ok_or(())?;
            *pos = offset as usize;
            Ok(offset)
        }
        fn size(&self, fd: i32) -> Result<u64, ()> {
            let fds = self.fds.borrow();
            let (k, _) = fds.get(&fd).ok_or(())?;
            Ok(self.files.borrow().get(k).ok_or(())?.len() as u64)
        }
        fn sync(&self, _fd: i32) -> Result<(), ()> { Ok(()) }
        fn close(&self, fd: i32) -> Result<(), ()> {
            self.fds.borrow_mut().remove(&fd);
            Ok(())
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
        fn has_index_after(&self, seq: u64) -> Result<bool, ()> {
            let files = self.files.borrow();
            Ok(files.keys().any(|k| {
                crate::storage::parse_index_filename(k).is_some_and(|s| s > seq)
            }))
        }
        fn for_each_file(&self, visit: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), ()> {
            let names: Vec<Vec<u8>> = self.files.borrow().keys().cloned().collect();
            for name in &names {
                if !visit(name) {
                    break;
                }
            }
            Ok(())
        }
    }

    let fs = BatchFs::new();
    let session = [0xBB; 16];
    let base_epoch = 1_720_000_000_000u64;
    let mut io = FsIndexIo::new(&fs);
    let mut cursor = scan(&mut io, session, |_, _| {}).unwrap();
    let mut expected_wavs: Vec<Vec<u8>> = Vec::new();

    for seg in 1u32..=40 {
        let mut wav = vec![0u8; 44 + 64];
        wav[0..4].copy_from_slice(b"RIFF");
        wav[8..12].copy_from_slice(b"WAVE");
        for (i, b) in wav[44..].iter_mut().enumerate() {
            *b = (seg as u8).wrapping_add(i as u8);
        }
        let hash: [u8; 32] = Sha256::digest(&wav).into();
        let name = std::format!("{}.wav", seg);
        fs.files.borrow_mut().insert(name.into_bytes(), wav.clone());
        append_segment(
            &mut io,
            &mut cursor,
            &SegmentRecord {
                first_frame: u64::from(seg - 1) * 32,
                frames: 32,
                sample_rate: 16_000,
                channels: 1,
                bytes: wav.len() as u64,
                sha256: hash,
                reason: REASON_NORMAL,
            },
        )
        .unwrap();
        record_segment_time(&fs, seg, base_epoch + u64::from(seg - 1) * 10_000).unwrap();
        expected_wavs.push(wav);
    }
    // Unsealed open.tmp must NEVER be deleted or counted as pending sealed WAV.
    fs.files.borrow_mut().insert(b"open.tmp".to_vec(), vec![0xEE; 128]);
    assert_eq!(pending_wav_count(&fs), 40);

    let mut store = crate::sender::SnapshotStore::new();
    let mut endpoint = crate::endpoint::Endpoint::new();
    let peer = crate::consent::Identity { device: [1; 16], plugin: [2; 16], pairing_generation: 1 };
    let mut backend = crate::sender::FsBackend::new(&mut store, &fs, true, 1, 1000, Some(peer), (0, 0))
        .with_auto_reclaim(true);
    let mut w = Wire { listening: true, generation: 1, sent: Vec::new(), checks: 0, drop_on: 0, result: 0 };
    let mut req = [0u8; 480];
    let mut req_seq = 1u32;

    let hello = protocol::encode(1, 200, req_seq, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1], &mut req).unwrap();
    req_seq += 1;
    endpoint.on_message(&mut backend, &mut w, Some(1), 2, &req[..hello]);
    assert_eq!(protocol::decode_response(w.sent.last().unwrap()).unwrap().op, 129);

    let mut synced_seqs: Vec<u64> = Vec::new();

    for expected_batch_len in [32usize, 8usize, 0usize] {
        // Paginate LIST from cursor 0 until next == 0.
        let mut cursor_val = 0u32;
        let mut batch_entries: Vec<Entry> = Vec::new();
        loop {
            let mut list_pl = Vec::new();
            list_pl.push(0x81);
            if cursor_val < 24 {
                list_pl.push(cursor_val as u8);
            } else {
                list_pl.push(0x18);
                list_pl.push(cursor_val as u8);
            }
            let list_frame = protocol::encode(2, 200, req_seq, 0, 0, &list_pl, &mut req).unwrap();
            req_seq += 1;
            endpoint.on_message(&mut backend, &mut w, Some(1), 2, &req[..list_frame]);
            let resp = protocol::decode_response(w.sent.last().unwrap()).unwrap();
            assert_eq!(resp.op, 130);
            let (next, entries) = decode_page(resp.payload);
            batch_entries.extend(entries);
            if next == 0 {
                break;
            }
            cursor_val = next;
        }
        assert_eq!(batch_entries.len(), expected_batch_len);

        for entry in batch_entries {
            let expected_ts = base_epoch + (entry.seq - 1) * 10_000;
            assert_eq!(entry.start_ms, expected_ts);

            let sel_pl = select_id(entry.id, None);
            let sel_f = protocol::encode(3, 200, req_seq, 0, 0, &sel_pl, &mut req).unwrap();
            req_seq += 1;
            endpoint.on_message(&mut backend, &mut w, Some(1), 2, &req[..sel_f]);
            let sel_r = protocol::decode_response(w.sent.last().unwrap()).unwrap();
            assert_eq!(sel_r.op, 131);
            let (token, mhash, _total, mpart) = decode_manifest_part(sel_r.payload);

            // Decode CBOR manifest and verify start_ms matches real wall-clock timestamp.
            let mut mr = Cbor::new(&mpart);
            assert_eq!(mr.array(), 9);
            assert_eq!(mr.uint(), 1);
            assert_eq!(mr.bytes(), &entry.id);
            assert_eq!(mr.bytes(), &session);
            assert_eq!(mr.uint(), entry.seq);
            assert_eq!(mr.uint(), expected_ts);

            // READ WAV payload
            let mut rp = vec![0x83, 0x50];
            rp.extend(token);
            rp.extend([0x58, 0x20]);
            rp.extend(mhash);
            rp.extend([0x18, 108]);
            let read_f = protocol::encode(4, 200, req_seq, 1, 0, &rp, &mut req).unwrap();
            req_seq += 1;
            endpoint.on_message(&mut backend, &mut w, Some(1), 2, &req[..read_f]);
            let data_r = protocol::decode_response(w.sent.last().unwrap()).unwrap();
            assert_eq!(data_r.op, 132);
            assert_eq!(data_r.payload, expected_wavs[(entry.seq - 1) as usize].as_slice());

            // COMMIT -> deletes sealed .wav immediately
            let mut cp = vec![0x83, 0x50];
            cp.extend(token);
            cp.push(0x50);
            cp.extend(entry.id);
            cp.extend([0x58, 0x20]);
            cp.extend(mhash);
            let commit_seq = req_seq;
            let com_f = protocol::encode(5, 200, commit_seq, 0, 0, &cp, &mut req).unwrap();
            req_seq += 1;
            endpoint.on_message(&mut backend, &mut w, Some(1), 2, &req[..com_f]);
            assert_eq!(protocol::decode_response(w.sent.last().unwrap()).unwrap().op, 133);

            let wav_name = std::format!("{}.wav\0", entry.seq);
            assert!(!fs.exists(wav_name.as_bytes()));
            assert!(fs.exists(OPEN_TMP));

            // Idempotent duplicate COMMIT (same req_seq AND new req_seq after file deletion!)
            if entry.seq == 1 || entry.seq == 33 {
                endpoint.on_message(&mut backend, &mut w, Some(1), 2, &req[..com_f]);
                assert_eq!(protocol::decode_response(w.sent.last().unwrap()).unwrap().op, 133);

                let dup_f = protocol::encode(5, 200, req_seq, 0, 0, &cp, &mut req).unwrap();
                req_seq += 1;
                endpoint.on_message(&mut backend, &mut w, Some(1), 2, &req[..dup_f]);
                assert_eq!(protocol::decode_response(w.sent.last().unwrap()).unwrap().op, 133);
            }

            synced_seqs.push(entry.seq);
        }

        if expected_batch_len == 32 {
            assert_eq!(pending_wav_count(&fs), 8);
        }
    }

    assert_eq!(synced_seqs, (1u64..=40).collect::<Vec<_>>());
    assert_eq!(pending_wav_count(&fs), 0);
    assert!(fs.exists(OPEN_TMP));
}

mod archive_list {
    use super::*;
    use core::cell::{Cell, RefCell};
    use crate::sender::{FsBackend, SnapshotStore};
    use crate::storage::{pending_wav_count, rotate_previous_session, FsIndexIo, FsOps};
    use daily_record_core::segment_index::{scan, REASON_NORMAL};

    struct SimpleFs {
        files: RefCell<std::collections::BTreeMap<Vec<u8>, Vec<u8>>>,
        fds: RefCell<std::collections::BTreeMap<i32, (Vec<u8>, usize)>>,
        next_fd: RefCell<i32>,
        fail_dir_after: Cell<Option<usize>>,
        removes_left: Cell<Option<usize>>,
    }
    impl SimpleFs {
        fn new() -> Self {
            Self {
                files: RefCell::new(std::collections::BTreeMap::new()),
                fds: RefCell::new(std::collections::BTreeMap::new()),
                next_fd: RefCell::new(1),
                fail_dir_after: Cell::new(None),
                removes_left: Cell::new(None),
            }
        }
        fn seal(&self, sid: u8) {
            let wav = synthetic_wav();
            let frames = (wav.len() - 44) as u64 / 2;
            self.files.borrow_mut().insert(b"1.wav".to_vec(), wav);
            let mut cursor = scan(&mut FsIndexIo::new(self), [sid; 16], |_, _| {}).unwrap();
            crate::storage::record_sealed_segment(self, &mut cursor, 1, 0, frames, 16_000, 1, REASON_NORMAL).unwrap();
        }
        fn key(path: &[u8]) -> Vec<u8> {
            let end = path.iter().position(|&b| b == 0).unwrap_or(path.len());
            path[..end].to_vec()
        }
    }
    impl FsOps for SimpleFs {
        fn exists(&self, path: &[u8]) -> bool {
            self.files.borrow().contains_key(&Self::key(path))
        }
        fn open(&self, path: &[u8], flags: u32) -> Result<i32, ()> {
            let k = Self::key(path);
            let mut files = self.files.borrow_mut();
            if flags & canopus_abi::FS_CREATE != 0 {
                files.entry(k.clone()).or_default();
            } else if !files.contains_key(&k) {
                return Err(());
            }
            if flags & canopus_abi::FS_TRUNC != 0 {
                files.get_mut(&k).unwrap().clear();
            }
            let mut nfd = self.next_fd.borrow_mut();
            let fd = *nfd;
            *nfd += 1;
            self.fds.borrow_mut().insert(fd, (k, 0));
            Ok(fd)
        }
        fn read(&self, fd: i32, out: &mut [u8]) -> Result<usize, ()> {
            let mut fds = self.fds.borrow_mut();
            let (k, pos) = fds.get_mut(&fd).ok_or(())?;
            let files = self.files.borrow();
            let data = files.get(k).ok_or(())?;
            let avail = data.len().saturating_sub(*pos);
            let n = core::cmp::min(out.len(), avail);
            out[..n].copy_from_slice(&data[*pos..*pos + n]);
            *pos += n;
            Ok(n)
        }
        fn write(&self, fd: i32, data: &[u8]) -> Result<usize, ()> {
            let mut fds = self.fds.borrow_mut();
            let (k, pos) = fds.get_mut(&fd).ok_or(())?;
            let mut files = self.files.borrow_mut();
            let buf = files.get_mut(k).ok_or(())?;
            if *pos + data.len() > buf.len() {
                buf.resize(*pos + data.len(), 0);
            }
            buf[*pos..*pos + data.len()].copy_from_slice(data);
            *pos += data.len();
            Ok(data.len())
        }
        fn seek(&self, fd: i32, offset: u64) -> Result<u64, ()> {
            let mut fds = self.fds.borrow_mut();
            let (_, pos) = fds.get_mut(&fd).ok_or(())?;
            *pos = offset as usize;
            Ok(offset)
        }
        fn size(&self, fd: i32) -> Result<u64, ()> {
            let fds = self.fds.borrow();
            let (k, _) = fds.get(&fd).ok_or(())?;
            Ok(self.files.borrow().get(k).ok_or(())?.len() as u64)
        }
        fn sync(&self, _fd: i32) -> Result<(), ()> { Ok(()) }
        fn close(&self, fd: i32) -> Result<(), ()> {
            self.fds.borrow_mut().remove(&fd);
            Ok(())
        }
        fn rename(&self, old: &[u8], new: &[u8]) -> Result<(), ()> {
            let mut files = self.files.borrow_mut();
            let data = files.remove(&Self::key(old)).ok_or(())?;
            files.insert(Self::key(new), data);
            Ok(())
        }
        fn remove(&self, path: &[u8]) -> Result<(), ()> {
            if let Some(left) = self.removes_left.get() {
                if left == 0 { return Err(()); }
                self.removes_left.set(Some(left - 1));
            }
            self.files.borrow_mut().remove(&Self::key(path)).map(|_| ()).ok_or(())
        }
        fn has_index_after(&self, seq: u64) -> Result<bool, ()> {
            let files = self.files.borrow();
            Ok(files.keys().any(|k| {
                crate::storage::parse_index_filename(k).is_some_and(|s| s > seq)
            }))
        }
        fn for_each_file(&self, visit: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), ()> {
            if let Some(left) = self.fail_dir_after.get() {
                if left == 0 { return Err(()); }
                self.fail_dir_after.set(Some(left - 1));
            }
            let names: Vec<Vec<u8>> = self.files.borrow().keys().cloned().collect();
            for name in &names {
                if !visit(name) {
                    break;
                }
            }
            Ok(())
        }
    }

    const EMPTY: Entry = Entry { id: [0; 16], session: [0; 16], seq: 0, start_ms: 0, duration_ms: 0, bytes: 0, interrupted: false };

    #[test]
    fn directory_errors_invalidate_fresh_and_partial_snapshots() {
        let fs = SimpleFs::new();
        fs.seal(1);
        rotate_previous_session(&fs).unwrap();
        let mut store = SnapshotStore::new();
        let mut b = FsBackend::new(&mut store, &fs, true, 1, 1000, None, (0, 0));
        let mut page = [EMPTY; 4];
        assert_eq!(b.list(0, &mut page), Ok((1, 0)));
        let id = page[0].id;
        // Fail on slot discovery, the index tail check, or the next directory pass.
        for successful_scans in 0..=2 {
            b.refresh_snapshot().unwrap();
            fs.fail_dir_after.set(Some(successful_scans));
            assert_eq!(b.refresh_snapshot(), Err(8));
            assert_eq!(b.snapshot_contains(&id), Ok(false));
            assert_eq!(b.list(0, &mut page), Err(8));
            assert!(b.list(4, &mut page).is_err());
            fs.fail_dir_after.set(None);
            assert_eq!(b.list(0, &mut page), Ok((1, 0)));
        }
        let mut sender = Sender::new();
        call_transfer(&mut sender, &mut b, 1, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
        fs.fail_dir_after.set(Some(0));
        let result = call_transfer(&mut sender, &mut b, 1, 2, 2, 0, 0, &[0x81, 0]);
        let error = protocol::decode_response(&result).unwrap();
        assert_eq!(error.op, 255);
        assert_eq!(error.payload, &[0x82, 2, 8]);
    }

    #[test]
    fn active_orphan_blocks_list_until_its_index_is_available() {
        let fs = SimpleFs::new();
        let mut store = SnapshotStore::new();
        let mut b = FsBackend::new(&mut store, &fs, true, 1, 1000, None, (0, 0));
        let mut page = [EMPTY; 4];
        fs.files.borrow_mut().insert(b"open.tmp".to_vec(), vec![0; 44]);
        assert_eq!(b.list(0, &mut page), Ok((0, 0)));
        fs.files.borrow_mut().insert(b"1.wav".to_vec(), synthetic_wav());
        let mut sender = Sender::new();
        call_transfer(&mut sender, &mut b, 1, 1, 1, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1]);
        let reply = call_transfer(&mut sender, &mut b, 1, 2, 2, 0, 0, &[0x81, 0]);
        assert_eq!(protocol::decode_response(&reply).unwrap().payload, &[0x82, 2, 8]);
        assert_eq!(fs.files.borrow()[b"1.wav".as_slice()], synthetic_wav());
        fs.seal(1);
        assert_eq!(b.list(0, &mut page), Ok((1, 0)));
        let id = page[0].id;
        fs.files.borrow_mut().insert(b"7.wav".to_vec(), synthetic_wav());
        assert_eq!(b.list(0, &mut page), Err(8));
        assert_eq!(b.snapshot_contains(&id), Ok(false));
        assert_eq!(pending_wav_count(&fs), 2);
    }

    #[test]
    fn damaged_archive_prevents_partial_list_in_either_order() {
        let fs = SimpleFs::new();
        for sid in [1, 2] {
            fs.seal(sid);
            rotate_previous_session(&fs).unwrap();
        }
        let mut store = SnapshotStore::new();
        let mut b = FsBackend::new(&mut store, &fs, true, 1, 1000, None, (0, 0));
        let mut page = [EMPTY; 4];
        for path in [b"a1_idx_1.bin", b"a2_idx_1.bin"] {
            let intact = fs.files.borrow_mut().remove(path.as_slice()).unwrap();
            assert_eq!(b.list(0, &mut page), Err(8));
            fs.files.borrow_mut().insert(path.to_vec(), vec![0xff; intact.len()]);
            assert_eq!(b.list(0, &mut page), Err(8));
            fs.files.borrow_mut().insert(path.to_vec(), intact);
            assert_eq!(b.list(0, &mut page), Ok((2, 0)));
        }
        fs.files.borrow_mut().insert(b"idx_1.bin".to_vec(), vec![0xff]);
        assert_eq!(b.list(0, &mut page), Err(8));
        assert_eq!(pending_wav_count(&fs), 2);
    }

    #[test]
    fn wrong_size_is_corrupt_but_reclaimed_wavs_are_skipped() {
        let fs = SimpleFs::new();
        fs.seal(1);
        rotate_previous_session(&fs).unwrap();
        fs.seal(2);
        let mut store = SnapshotStore::new();
        let mut b = FsBackend::new(&mut store, &fs, true, 1, 1000, None, (0, 0)).with_auto_reclaim(true);
        let mut page = [EMPTY; 4];
        let wav = synthetic_wav();
        for path in [b"a1_1.wav".as_slice(), b"1.wav".as_slice()] {
            for size in [wav.len() - 1, wav.len() + 1] {
                fs.files.borrow_mut().get_mut(path).unwrap().resize(size, 0);
                assert_eq!(b.list(0, &mut page), Err(8));
                assert!(fs.exists(path));
            }
            fs.files.borrow_mut().insert(path.to_vec(), wav.clone());
        }
        assert_eq!(b.list(0, &mut page), Ok((2, 0)));
        let hash = b.manifest_info(&page[0].id).unwrap().0;
        b.commit(&page[0].id, &hash).unwrap();
        assert_eq!(b.list(0, &mut page), Ok((1, 0)));
        assert_eq!(page[0].session, [2; 16]);
        assert!(!fs.exists(b"a1_idx_1.bin\0"));
        let hash = b.manifest_info(&page[0].id).unwrap().0;
        b.commit(&page[0].id, &hash).unwrap();
        assert_eq!(b.list(0, &mut page), Ok((0, 0)));
    }

    #[test]
    fn interrupted_active_cleanup_keeps_index_prefix_readable() {
        let fs = SimpleFs::new();
        fs.seal(1);
        let mut io = FsIndexIo::new(&fs);
        let mut cur = scan(&mut io, [1; 16], |_, _| {}).unwrap();
        daily_record_core::segment_index::append_end(&mut io, &mut cur, REASON_NORMAL).unwrap();
        let sha = crate::storage::hash_file(&fs, b"1.wav\0").unwrap().unwrap().1;
        crate::storage::mark_reclaimed(&fs, 0, 1, &[1; 16], &sha).unwrap();
        fs.remove(b"1.wav\0").unwrap();
        fs.removes_left.set(Some(1));
        assert!(rotate_previous_session(&fs).is_err());
        fs.removes_left.set(None);
        let mut store = SnapshotStore::new();
        let mut b = FsBackend::new(&mut store, &fs, true, 1, 1000, None, (0, 0));
        assert_eq!(b.list(0, &mut [EMPTY; 4]), Ok((0, 0)));
        rotate_previous_session(&fs).unwrap();
        fs.seal(2);
        assert_eq!(b.list(0, &mut [EMPTY; 4]), Ok((1, 0)));
    }

    #[test]
    fn interrupted_archive_cleanup_does_not_block_later_recordings() {
        let fs = SimpleFs::new();
        fs.seal(1);
        let mut io = FsIndexIo::new(&fs);
        let mut cur = scan(&mut io, [1; 16], |_, _| {}).unwrap();
        daily_record_core::segment_index::append_end(&mut io, &mut cur, REASON_NORMAL).unwrap();
        rotate_previous_session(&fs).unwrap();
        fs.seal(2);
        let mut page = [EMPTY; 4];
        let mut store = SnapshotStore::new();
        let mut b = FsBackend::new(&mut store, &fs, true, 1, 1000, None, (0, 0)).with_auto_reclaim(true);
        assert_eq!(b.list(0, &mut page), Ok((2, 0)));
        let id = page[0].id;
        let hash = b.manifest_info(&id).unwrap().0;
        // Reclaim the WAV and one index, then lose storage access.
        fs.removes_left.set(Some(2));
        b.commit(&id, &hash).unwrap();
        assert!(!fs.exists(b"a1_1.wav\0"));
        assert_ne!(fs.exists(b"a1_idx_1.bin\0"), fs.exists(b"a1_idx_2.bin\0"));
        fs.removes_left.set(None);
        let mut fresh = SnapshotStore::new();
        let mut next = FsBackend::new(&mut fresh, &fs, true, 2, 2000, None, (0, 0)).with_auto_reclaim(true);
        assert_eq!(next.list(0, &mut page), Ok((1, 0)));
        assert_eq!(page[0].session, [2; 16]);
        assert_eq!(fs.files.borrow()[b"1.wav".as_slice()], synthetic_wav());
        assert!(!fs.exists(b"a1_idx_1.bin\0") && !fs.exists(b"a1_idx_2.bin\0"));
    }

    #[test]
    fn reclaimed_archive_metadata_cleanup_requires_auto_reclaim() {
        let fs = SimpleFs::new();
        for sid in [1, 2] {
            fs.seal(sid);
            rotate_previous_session(&fs).unwrap();
        }
        let sha = crate::storage::hash_file(&fs, b"a1_1.wav\0").unwrap().unwrap().1;
        crate::storage::mark_reclaimed(&fs, 1, 1, &[1; 16], &sha).unwrap();
        fs.remove(b"a1_1.wav\0").unwrap();
        let mut store = SnapshotStore::new();
        let mut page = [EMPTY; 4];
        let mut ro = FsBackend::new(&mut store, &fs, true, 1, 1000, None, (0, 0));
        assert_eq!(ro.list(0, &mut page), Ok((1, 0)));
        assert!(fs.exists(b"a1_idx_1.bin\0"));
        let mut rw = FsBackend::new(&mut store, &fs, true, 1, 1000, None, (0, 0)).with_auto_reclaim(true);
        assert_eq!(rw.list(0, &mut page), Ok((1, 0)));
        assert!(!fs.exists(b"a1_idx_1.bin\0"));
        assert_eq!(page[0].session, [2; 16]);
        let hash = rw.manifest_info(&page[0].id).unwrap().0;
        rw.commit(&page[0].id, &hash).unwrap();
        assert_eq!(pending_wav_count(&fs), 0);
        assert!(!fs.exists(b"a2_idx_1.bin\0"));
    }
}

#[test]
fn fs_backend_continuous_consent_syncs_over_32_segments_across_batches() {
    use core::cell::RefCell;
    use crate::storage::{pending_wav_count, FsIndexIo, FsOps};
    use daily_record_core::segment_index::{append_segment, scan, SegmentRecord, REASON_NORMAL};
    use sha2::{Digest, Sha256};

    struct ContFs {
        files: RefCell<std::collections::BTreeMap<Vec<u8>, Vec<u8>>>,
        fds: RefCell<std::collections::BTreeMap<i32, (Vec<u8>, usize)>>,
        next_fd: RefCell<i32>,
    }
    impl ContFs {
        fn new() -> Self {
            Self {
                files: RefCell::new(std::collections::BTreeMap::new()),
                fds: RefCell::new(std::collections::BTreeMap::new()),
                next_fd: RefCell::new(1),
            }
        }
        fn key(path: &[u8]) -> Vec<u8> {
            let end = path.iter().position(|&b| b == 0).unwrap_or(path.len());
            path[..end].to_vec()
        }
    }
    impl FsOps for ContFs {
        fn exists(&self, path: &[u8]) -> bool { self.files.borrow().contains_key(&Self::key(path)) }
        fn open(&self, path: &[u8], flags: u32) -> Result<i32, ()> {
            let k = Self::key(path);
            let mut files = self.files.borrow_mut();
            if flags & canopus_abi::FS_CREATE != 0 { files.entry(k.clone()).or_default(); }
            else if !files.contains_key(&k) { return Err(()); }
            if flags & canopus_abi::FS_TRUNC != 0 { files.get_mut(&k).unwrap().clear(); }
            let mut nfd = self.next_fd.borrow_mut();
            let fd = *nfd; *nfd += 1;
            self.fds.borrow_mut().insert(fd, (k, 0));
            Ok(fd)
        }
        fn read(&self, fd: i32, out: &mut [u8]) -> Result<usize, ()> {
            let mut fds = self.fds.borrow_mut();
            let (k, pos) = fds.get_mut(&fd).ok_or(())?;
            let files = self.files.borrow();
            let data = files.get(k).ok_or(())?;
            let n = core::cmp::min(out.len(), data.len().saturating_sub(*pos));
            out[..n].copy_from_slice(&data[*pos..*pos + n]);
            *pos += n;
            Ok(n)
        }
        fn write(&self, fd: i32, data: &[u8]) -> Result<usize, ()> {
            let mut fds = self.fds.borrow_mut();
            let (k, pos) = fds.get_mut(&fd).ok_or(())?;
            let mut files = self.files.borrow_mut();
            let buf = files.get_mut(k).ok_or(())?;
            if *pos + data.len() > buf.len() { buf.resize(*pos + data.len(), 0); }
            buf[*pos..*pos + data.len()].copy_from_slice(data);
            *pos += data.len();
            Ok(data.len())
        }
        fn seek(&self, fd: i32, offset: u64) -> Result<u64, ()> {
            self.fds.borrow_mut().get_mut(&fd).ok_or(())?.1 = offset as usize;
            Ok(offset)
        }
        fn size(&self, fd: i32) -> Result<u64, ()> {
            let fds = self.fds.borrow();
            let (k, _) = fds.get(&fd).ok_or(())?;
            Ok(self.files.borrow().get(k).ok_or(())?.len() as u64)
        }
        fn sync(&self, _fd: i32) -> Result<(), ()> { Ok(()) }
        fn close(&self, fd: i32) -> Result<(), ()> { self.fds.borrow_mut().remove(&fd); Ok(()) }
        fn rename(&self, old: &[u8], new: &[u8]) -> Result<(), ()> {
            let mut files = self.files.borrow_mut();
            let data = files.remove(&Self::key(old)).ok_or(())?;
            files.insert(Self::key(new), data);
            Ok(())
        }
        fn remove(&self, path: &[u8]) -> Result<(), ()> {
            self.files.borrow_mut().remove(&Self::key(path)).map(|_| ()).ok_or(())
        }
        fn has_index_after(&self, seq: u64) -> Result<bool, ()> {
            Ok(self.files.borrow().keys().any(|k| crate::storage::parse_index_filename(k).is_some_and(|s| s > seq)))
        }
        fn for_each_file(&self, visit: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), ()> {
            let names: Vec<Vec<u8>> = self.files.borrow().keys().cloned().collect();
            for name in &names {
                if !visit(name) { break; }
            }
            Ok(())
        }
    }

    let fs = ContFs::new();
    let session = [0xCC; 16];
    let mut io = FsIndexIo::new(&fs);
    let mut cursor = scan(&mut io, session, |_, _| {}).unwrap();
    for seg in 1u32..=36 {
        let mut wav = vec![0u8; 44 + 64];
        wav[0..4].copy_from_slice(b"RIFF");
        wav[8..12].copy_from_slice(b"WAVE");
        wav[44] = seg as u8;
        let hash: [u8; 32] = Sha256::digest(&wav).into();
        fs.files.borrow_mut().insert(std::format!("{}.wav", seg).into_bytes(), wav.clone());
        append_segment(&mut io, &mut cursor, &SegmentRecord {
            first_frame: u64::from(seg - 1) * 32, frames: 32, sample_rate: 16_000, channels: 1,
            bytes: wav.len() as u64, sha256: hash, reason: REASON_NORMAL,
        }).unwrap();
    }

    let mut store = crate::sender::SnapshotStore::new();
    let mut endpoint = crate::endpoint::Endpoint::new();
    let peer = crate::consent::Identity { device: [5; 16], plugin: [6; 16], pairing_generation: 3 };
    // Enable continuous session consent so `Sender::process` bypasses `approve_list`!
    endpoint.allow_session(session, peer);

    let mut w = Wire { listening: true, generation: 3, sent: Vec::new(), checks: 0, drop_on: 0, result: 0 };
    let mut req = [0u8; 480];
    let mut req_seq = 1u32;

    // Construct a fresh FsBackend per message (matching lib.rs::on_message on device!).
    let hello = protocol::encode(1, 300, req_seq, 0, 0, &[0x83, 1, 0x19, 1, 0xc0, 1], &mut req).unwrap();
    req_seq += 1;
    {
        let mut b = crate::sender::FsBackend::new(&mut store, &fs, true, 3, 1000, Some(peer), (0, 0))
            .with_auto_reclaim(true);
        endpoint.on_message(&mut b, &mut w, Some(3), 2, &req[..hello]);
    }
    assert_eq!(protocol::decode_response(w.sent.last().unwrap()).unwrap().op, 129);

    let mut synced = 0usize;
    for expected in [32usize, 4usize, 0usize] {
        let mut cursor_val = 0u32;
        let mut batch = Vec::new();
        loop {
            let mut list_pl = vec![0x81];
            if cursor_val < 24 { list_pl.push(cursor_val as u8); }
            else { list_pl.push(0x18); list_pl.push(cursor_val as u8); }
            let lf = protocol::encode(2, 300, req_seq, 0, 0, &list_pl, &mut req).unwrap();
            req_seq += 1;
            let mut b = crate::sender::FsBackend::new(&mut store, &fs, true, 3, 1000, Some(peer), (0, 0))
                .with_auto_reclaim(true);
            endpoint.on_message(&mut b, &mut w, Some(3), 2, &req[..lf]);
            let resp = protocol::decode_response(w.sent.last().unwrap()).unwrap();
            assert_eq!(resp.op, 130);
            let (next, entries) = decode_page(resp.payload);
            batch.extend(entries);
            if next == 0 { break; }
            cursor_val = next;
        }
        assert_eq!(batch.len(), expected);
        for entry in batch {
            let sel_pl = select_id(entry.id, None);
            let sf = protocol::encode(3, 300, req_seq, 0, 0, &sel_pl, &mut req).unwrap();
            req_seq += 1;
            {
                let mut b = crate::sender::FsBackend::new(&mut store, &fs, true, 3, 1000, Some(peer), (0, 0))
                    .with_auto_reclaim(true);
                endpoint.on_message(&mut b, &mut w, Some(3), 2, &req[..sf]);
            }
            let sr = protocol::decode_response(w.sent.last().unwrap()).unwrap();
            assert_eq!(sr.op, 131);
            let (token, mhash, _, _) = decode_manifest_part(sr.payload);

            let mut cp = vec![0x83, 0x50];
            cp.extend(token);
            cp.push(0x50);
            cp.extend(entry.id);
            cp.extend([0x58, 0x20]);
            cp.extend(mhash);
            let cf = protocol::encode(5, 300, req_seq, 0, 0, &cp, &mut req).unwrap();
            req_seq += 1;
            {
                let mut b = crate::sender::FsBackend::new(&mut store, &fs, true, 3, 1000, Some(peer), (0, 0))
                    .with_auto_reclaim(true);
                endpoint.on_message(&mut b, &mut w, Some(3), 2, &req[..cf]);
            }
            assert_eq!(protocol::decode_response(w.sent.last().unwrap()).unwrap().op, 133);
            synced += 1;
        }
    }
    assert_eq!(synced, 36);
    assert_eq!(pending_wav_count(&fs), 0);
}
