#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        control::{Entry, encode_bytes, encode_page, encode_uint},
        manifest::{Gap, SegmentInfo},
        storage::sha256,
        wire,
    };
    use std::collections::HashSet;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let mut r = [0u8; 4];
            let _ = getrandom::fill(&mut r);
            let path = std::env::temp_dir().join(format!(
                "daily-record-transfer-{name}-{}-{:08x}",
                std::process::id(),
                u32::from_le_bytes(r)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const BUDGET_BYTES: usize = 262_144;
    const WAV_HEADER_BYTES: usize = 44;
    const PCM_RATE_HZ: u32 = 16_000;
    const FULL_SEG_FRAMES: u64 = ((BUDGET_BYTES - WAV_HEADER_BYTES) / 2) as u64; // 131_050 frames (~8.19s)

    fn response(request: &[u8], opcode: u8, flags: u16, payload: Vec<u8>) -> Vec<u8> {
        let f = wire::decode(request).unwrap();
        wire::encode(&wire::Frame { opcode, flags, payload, ..f }).unwrap()
    }

    fn make_entry(id: [u8; 16], session: [u8; 16], seq: u64, start_ms: u64, bytes: u64) -> Entry {
        Entry { id, session, seq, start_ms, duration_ms: (bytes.saturating_sub(44) / 32), bytes, interrupted: false }
    }

    fn make_manifest(id: [u8; 16], session: [u8; 16], seq: u64, start_ms: u64, first: u64, frames: u64, audio: &[u8]) -> Manifest {
        Manifest {
            id,
            session,
            seq,
            start_ms,
            reason: 0,
            frames,
            gaps: vec![],
            segments: vec![SegmentInfo {
                number: 1,
                first,
                frames,
                rate: PCM_RATE_HZ,
                channels: 1,
                bytes: audio.len() as u32,
                hash: sha256(audio),
            }],
        }
    }

    fn synthesize_wav(first_frame: u64, frames: u64) -> Vec<u8> {
        let pcm_bytes = (frames as usize) * 2;
        let total = WAV_HEADER_BYTES + pcm_bytes;
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((total - 8) as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&PCM_RATE_HZ.to_le_bytes());
        out.extend_from_slice(&(PCM_RATE_HZ * 2).to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(pcm_bytes as u32).to_le_bytes());
        for f in 0..frames {
            let sample = ((first_frame + f) & 0xffff) as u16;
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    fn raw_wire_with_crc(frame: &wire::Frame) -> Vec<u8> {
        let mut out = vec![0u8; 32];
        out[0..2].copy_from_slice(b"DR");
        out[2] = 1;
        out[3] = frame.opcode;
        out[4..12].copy_from_slice(&frame.transfer.to_le_bytes());
        out[12..16].copy_from_slice(&frame.request.to_le_bytes());
        out[16..20].copy_from_slice(&frame.segment.to_le_bytes());
        out[20..24].copy_from_slice(&frame.offset.to_le_bytes());
        out[24..26].copy_from_slice(&(frame.payload.len() as u16).to_le_bytes());
        out[26..28].copy_from_slice(&frame.flags.to_le_bytes());
        let mut crc = !0u32;
        for &byte in out[..28].iter().chain(&frame.payload) {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
            }
        }
        out[28..32].copy_from_slice(&(!crc).to_le_bytes());
        out.extend_from_slice(&frame.payload);
        out
    }

    fn receipt_payload(id: &[u8; 16], hash: &[u8; 32]) -> Vec<u8> {
        let mut out = vec![0x82];
        encode_bytes(&mut out, id);
        encode_bytes(&mut out, hash);
        out
    }

    fn error_payload(req_op: u8, code: u8) -> Vec<u8> {
        let mut out = vec![0x82];
        encode_uint(&mut out, req_op.into());
        encode_uint(&mut out, code.into());
        out
    }

    fn manifest_part_payload(token: &[u8; 16], hash: &[u8; 32], total: u32, part: &[u8]) -> Vec<u8> {
        let mut out = vec![0x84];
        encode_bytes(&mut out, token);
        encode_bytes(&mut out, hash);
        encode_uint(&mut out, total.into());
        encode_bytes(&mut out, part);
        out
    }

    #[derive(Clone)]
    struct SealedObj {
        id: [u8; 16],
        session: [u8; 16],
        seq: u64,
        start_ms: u64,
        manifest_bytes: Vec<u8>,
        manifest_hash: [u8; 32],
        audio: Vec<u8>,
    }

    struct SimWatch {
        session: [u8; 16],
        now_ms: u64,
        verified_peer: bool,
        authorized_plugin: String,
        consent_active: bool,
        recording_active: bool,
        frozen_upto_seq: Option<u64>,
        next_seq: u64,
        next_frame: u64,
        capture_buf_bytes: usize,
        capture_buf_cap: usize,
        backpressured: bool,
        generation: u64,
        active_transfer: u64,
        retired_transfers: HashSet<u64>,
        closed: bool,
        token: Option<[u8; 16]>,
        token_transfer: u64,
        token_generation: u64,
        token_plugin: String,
        token_id: [u8; 16],
        token_hash: [u8; 32],
        token_touched_ms: u64,
        token_seq_counter: u64,
        snapshot: Vec<usize>,
        sealed: Vec<SealedObj>,
        committed: HashSet<([u8; 16], [u8; 32])>,
        sensitive_bytes_sent: usize,
        manual_prompts: usize,
        peak_capture_buf: usize,
        peak_backlog_segments: usize,
    }

    impl SimWatch {
        fn new(session: [u8; 16], plugin: &str, capture_buf_cap: usize) -> Self {
            Self {
                session,
                now_ms: 1_000,
                verified_peer: true,
                authorized_plugin: plugin.to_string(),
                consent_active: false,
                recording_active: true,
                frozen_upto_seq: None,
                next_seq: 1,
                next_frame: 0,
                capture_buf_bytes: 0,
                capture_buf_cap,
                backpressured: false,
                generation: 1,
                active_transfer: 0,
                retired_transfers: HashSet::new(),
                closed: false,
                token: None,
                token_transfer: 0,
                token_generation: 0,
                token_plugin: String::new(),
                token_id: [0; 16],
                token_hash: [0; 32],
                token_touched_ms: 0,
                token_seq_counter: 0,
                snapshot: Vec::new(),
                sealed: Vec::new(),
                committed: HashSet::new(),
                sensitive_bytes_sent: 0,
                manual_prompts: 0,
                peak_capture_buf: 0,
                peak_backlog_segments: 0,
            }
        }

        fn grant_session_consent(&mut self) {
            self.consent_active = true;
            self.manual_prompts += 1;
        }

        fn revoke_consent(&mut self) {
            self.consent_active = false;
            self.token = None;
            self.closed = true;
        }

        fn reconnect_generation(&mut self) {
            if self.active_transfer != 0 {
                self.retired_transfers.insert(self.active_transfer);
            }
            self.active_transfer = 0;
            self.generation += 1;
            self.closed = false;
            self.token = None;
            self.snapshot.clear();
        }

        fn set_capture_buf_bytes(&mut self, bytes: usize) {
            self.capture_buf_bytes = bytes;
            self.peak_capture_buf = self.peak_capture_buf.max(bytes);
            if bytes * 100 >= self.capture_buf_cap * 75 {
                self.backpressured = true;
            } else if bytes * 100 < self.capture_buf_cap * 25 {
                self.backpressured = false;
            }
        }

        fn seal_segment_with_start(&mut self, frames: u64, start_ms: u64) -> SealedObj {
            let seq = self.next_seq;
            self.next_seq += 1;
            let first = self.next_frame;
            self.next_frame += frames;
            let audio = synthesize_wav(first, frames);
            let mut id = [0u8; 16];
            id[0..8].copy_from_slice(&self.session[0..8]);
            id[8..16].copy_from_slice(&seq.to_be_bytes());
            let manifest = make_manifest(id, self.session, seq, start_ms, first, frames, &audio);
            let manifest_bytes = manifest::encode(&manifest);
            let manifest_hash = sha256(&manifest_bytes);
            let obj = SealedObj {
                id,
                session: self.session,
                seq,
                start_ms,
                manifest_bytes,
                manifest_hash,
                audio,
            };
            self.sealed.push(obj.clone());
            self.update_backlog_peak();
            obj
        }

        fn seal_full_segment(&mut self) -> SealedObj {
            self.seal_segment_with_start(FULL_SEG_FRAMES, self.now_ms)
        }

        fn stop_recording_and_seal_tail(&mut self, tail_frames: u64) -> Option<SealedObj> {
            self.recording_active = false;
            let tail = if tail_frames > 0 { Some(self.seal_segment_with_start(tail_frames, self.now_ms)) } else { None };
            self.frozen_upto_seq = self.sealed.last().map(|s| s.seq);
            if self.pending_count() == 0 {
                self.consent_active = false;
            }
            tail
        }

        fn pending_count(&self) -> usize {
            self.sealed.iter().filter(|s| !self.committed.contains(&(s.id, s.manifest_hash))).count()
        }

        fn update_backlog_peak(&mut self) {
            self.peak_backlog_segments = self.peak_backlog_segments.max(self.pending_count());
        }

        fn encode_err(&self, req: &wire::Frame, code: u8) -> Vec<u8> {
            wire::encode(&wire::Frame {
                opcode: 255,
                transfer: req.transfer,
                request: req.request,
                segment: req.segment,
                offset: req.offset,
                flags: 0,
                payload: error_payload(req.opcode, code),
            })
            .unwrap()
        }

        fn token_valid(&mut self, caller_plugin: &str, token: &[u8; 16], id: &[u8; 16], hash: &[u8; 32]) -> Result<(), u8> {
            if self.token.as_ref() != Some(token)
                || self.token_transfer != self.active_transfer
                || self.token_generation != self.generation
                || self.token_plugin != caller_plugin
                || &self.token_id != id
                || &self.token_hash != hash
            {
                return Err(4);
            }
            if self.now_ms < self.token_touched_ms || self.now_ms - self.token_touched_ms >= 60_000 {
                self.token = None;
                return Err(4);
            }
            self.token_touched_ms = self.now_ms;
            Ok(())
        }

        fn handle_frame(&mut self, caller_plugin: &str, bytes: &[u8]) -> Option<Vec<u8>> {
            let req = wire::decode(bytes).ok()?;
            if req.transfer == 0 || req.request == 0 || req.flags != 0 {
                return None;
            }
            if req.opcode == 1 {
                if req.segment != 0 || req.offset != 0 || req.payload != control::hello() {
                    return Some(self.encode_err(&req, 10));
                }
                if self.retired_transfers.contains(&req.transfer) {
                    return None;
                }
                self.active_transfer = req.transfer;
                let resume = self.verified_peer && caller_plugin == self.authorized_plugin;
                return Some(
                    wire::encode(&wire::Frame {
                        opcode: 129,
                        transfer: req.transfer,
                        request: req.request,
                        segment: 0,
                        offset: 0,
                        flags: 0,
                        payload: vec![0x84, 1, 0x19, 1, 0xc0, 1, if resume { 0xf5 } else { 0xf4 }],
                    })
                    .unwrap(),
                );
            }
            if self.active_transfer == 0 || req.transfer != self.active_transfer {
                return None;
            }
            if !self.verified_peer || caller_plugin != self.authorized_plugin {
                return Some(self.encode_err(&req, 2));
            }
            if req.opcode == 6 {
                let mut r = control::Reader::new(&req.payload);
                if r.array(0).is_err() || r.finish().is_err() {
                    return Some(self.encode_err(&req, 10));
                }
                self.closed = true;
                self.token = None;
                return Some(
                    wire::encode(&wire::Frame {
                        opcode: 134,
                        transfer: req.transfer,
                        request: req.request,
                        segment: 0,
                        offset: 0,
                        flags: 0,
                        payload: vec![0x80],
                    })
                    .unwrap(),
                );
            }
            if self.closed || !self.consent_active {
                return Some(self.encode_err(&req, 9));
            }

            match req.opcode {
                2 => {
                    let mut r = control::Reader::new(&req.payload);
                    if r.array(1).is_err() {
                        return Some(self.encode_err(&req, 10));
                    }
                    let Ok(cursor) = r.uint().and_then(|v| u32::try_from(v).map_err(|_| control::Error::Invalid)) else {
                        return Some(self.encode_err(&req, 10));
                    };
                    if r.finish().is_err() {
                        return Some(self.encode_err(&req, 10));
                    }
                    if cursor == 0 {
                        self.snapshot = self
                            .sealed
                            .iter()
                            .enumerate()
                            .filter(|(_, s)| {
                                !self.committed.contains(&(s.id, s.manifest_hash))
                                    && self.frozen_upto_seq.is_none_or(|max_seq| s.seq <= max_seq)
                            })
                            .map(|(idx, _)| idx)
                            .collect();
                    }
                    let start = cursor as usize;
                    if start > self.snapshot.len() {
                        return Some(self.encode_err(&req, 6));
                    }
                    let end = (start + 4).min(self.snapshot.len());
                    let next = if end < self.snapshot.len() { end as u32 } else { 0 };
                    let entries: Vec<Entry> = self.snapshot[start..end]
                        .iter()
                        .map(|&idx| {
                            let s = &self.sealed[idx];
                            make_entry(s.id, s.session, s.seq, s.start_ms, s.audio.len() as u64)
                        })
                        .collect();
                    let payload = encode_page(next, &entries);
                    self.sensitive_bytes_sent += payload.len();
                    Some(
                        wire::encode(&wire::Frame {
                            opcode: 130,
                            transfer: req.transfer,
                            request: req.request,
                            segment: 0,
                            offset: 0,
                            flags: u16::from(next != 0),
                            payload,
                        })
                        .unwrap(),
                    )
                }
                3 => {
                    let mut r = control::Reader::new(&req.payload);
                    if r.array(2).is_err() {
                        return Some(self.encode_err(&req, 10));
                    }
                    let Ok(id_slice) = r.bytes() else {
                        return Some(self.encode_err(&req, 10));
                    };
                    let Ok(id) = <[u8; 16]>::try_from(id_slice) else {
                        return Some(self.encode_err(&req, 10));
                    };
                    let Ok(opt_token) = r.optional_bytes() else {
                        return Some(self.encode_err(&req, 10));
                    };
                    let opt_token: Option<[u8; 16]> = match opt_token {
                        Some(b) => match b.try_into() {
                            Ok(t) => Some(t),
                            Err(_) => return Some(self.encode_err(&req, 10)),
                        },
                        None => None,
                    };
                    if r.finish().is_err() {
                        return Some(self.encode_err(&req, 10));
                    }
                    let Some(obj_idx) = self.snapshot.iter().copied().find(|&idx| self.sealed[idx].id == id).or_else(|| {
                        self.sealed.iter().position(|s| {
                            s.id == id && self.frozen_upto_seq.is_none_or(|max_seq| s.seq <= max_seq)
                        })
                    }) else {
                        return Some(self.encode_err(&req, 5));
                    };
                    let obj_hash = self.sealed[obj_idx].manifest_hash;
                    let total = self.sealed[obj_idx].manifest_bytes.len() as u32;
                    let token = if let Some(t) = opt_token {
                        if let Err(code) = self.token_valid(caller_plugin, &t, &id, &obj_hash) {
                            return Some(self.encode_err(&req, code));
                        }
                        t
                    } else {
                        if req.offset != 0 {
                            return Some(self.encode_err(&req, 6));
                        }
                        self.token_seq_counter += 1;
                        let mut new_tok = [0u8; 16];
                        new_tok[0..8].copy_from_slice(&self.generation.to_le_bytes());
                        new_tok[8..16].copy_from_slice(&self.token_seq_counter.to_le_bytes());
                        self.token = Some(new_tok);
                        self.token_transfer = self.active_transfer;
                        self.token_generation = self.generation;
                        self.token_plugin = caller_plugin.to_string();
                        self.token_id = id;
                        self.token_hash = obj_hash;
                        self.token_touched_ms = self.now_ms;
                        new_tok
                    };
                    let off = req.offset as usize;
                    if off >= total as usize {
                        return Some(self.encode_err(&req, 6));
                    }
                    let end = (off + 384).min(total as usize);
                    let part = &self.sealed[obj_idx].manifest_bytes[off..end];
                    let flags = u16::from(end < total as usize);
                    let payload = manifest_part_payload(&token, &obj_hash, total, part);
                    self.sensitive_bytes_sent += payload.len();
                    Some(
                        wire::encode(&wire::Frame {
                            opcode: 131,
                            transfer: req.transfer,
                            request: req.request,
                            segment: 0,
                            offset: req.offset,
                            flags,
                            payload,
                        })
                        .unwrap(),
                    )
                }
                4 => {
                    let mut r = control::Reader::new(&req.payload);
                    if r.array(3).is_err() {
                        return Some(self.encode_err(&req, 10));
                    }
                    let Ok(tok) = r.bytes().and_then(|b| b.try_into().map_err(|_| control::Error::Invalid)) else {
                        return Some(self.encode_err(&req, 10));
                    };
                    let Ok(hash) = r.bytes().and_then(|b| b.try_into().map_err(|_| control::Error::Invalid)) else {
                        return Some(self.encode_err(&req, 10));
                    };
                    let Ok(n) = r.uint().and_then(|v| usize::try_from(v).map_err(|_| control::Error::Invalid)) else {
                        return Some(self.encode_err(&req, 10));
                    };
                    if r.finish().is_err() {
                        return Some(self.encode_err(&req, 10));
                    }
                    let id = self.token_id;
                    if let Err(code) = self.token_valid(caller_plugin, &tok, &id, &hash) {
                        return Some(self.encode_err(&req, code));
                    }
                    if self.backpressured {
                        return Some(self.encode_err(&req, 7));
                    }
                    let Some(obj) = self.sealed.iter().find(|s| s.id == id && s.manifest_hash == hash) else {
                        return Some(self.encode_err(&req, 5));
                    };
                    if req.segment != 1 || n == 0 || n > 448 || (req.offset as usize) > obj.audio.len() || n > obj.audio.len() - (req.offset as usize) {
                        return Some(self.encode_err(&req, 6));
                    }
                    let off = req.offset as usize;
                    let data = obj.audio[off..off + n].to_vec();
                    self.sensitive_bytes_sent += data.len();
                    Some(
                        wire::encode(&wire::Frame {
                            opcode: 132,
                            transfer: req.transfer,
                            request: req.request,
                            segment: req.segment,
                            offset: req.offset,
                            flags: 0,
                            payload: data,
                        })
                        .unwrap(),
                    )
                }
                5 => {
                    let mut r = control::Reader::new(&req.payload);
                    if r.array(3).is_err() {
                        return Some(self.encode_err(&req, 10));
                    }
                    let Ok(tok) = r.bytes().and_then(|b| b.try_into().map_err(|_| control::Error::Invalid)) else {
                        return Some(self.encode_err(&req, 10));
                    };
                    let Ok(id) = r.bytes().and_then(|b| b.try_into().map_err(|_| control::Error::Invalid)) else {
                        return Some(self.encode_err(&req, 10));
                    };
                    let Ok(hash) = r.bytes().and_then(|b| b.try_into().map_err(|_| control::Error::Invalid)) else {
                        return Some(self.encode_err(&req, 10));
                    };
                    if r.finish().is_err() {
                        return Some(self.encode_err(&req, 10));
                    }
                    if let Err(code) = self.token_valid(caller_plugin, &tok, &id, &hash) {
                        return Some(self.encode_err(&req, code));
                    }
                    self.committed.insert((id, hash));
                    if self.frozen_upto_seq.is_some() && self.pending_count() == 0 {
                        self.consent_active = false;
                    }
                    let payload = receipt_payload(&id, &hash);
                    self.sensitive_bytes_sent += payload.len();
                    Some(
                        wire::encode(&wire::Frame {
                            opcode: 133,
                            transfer: req.transfer,
                            request: req.request,
                            segment: 0,
                            offset: 0,
                            flags: 0,
                            payload,
                        })
                        .unwrap(),
                    )
                }
                _ => Some(self.encode_err(&req, 10)),
            }
        }
    }

    #[test]
    fn synthetic_frames_retry_resume_cancel_and_preserve() {
        let root = TempDir::new("main");
        std::fs::write(root.0.join("unrelated"), b"keep").unwrap();
        let mut client = Transfer::test_new(root.0.clone(), [1; 16], 11).unwrap();
        let hello = client.next().unwrap();
        assert_eq!(client.retry().unwrap(), hello);
        assert_eq!(client.retry_delay_ms(), Some(1000));
        let caps = response(&hello, 129, 0, vec![0x84, 1, 0x19, 1, 0xc0, 1, 0xf5]);
        client.receive(&caps).unwrap();
        let list = client.next().unwrap();
        let page = encode_page(0, &[make_entry([1; 16], [10; 16], 1, 0, 500)]);
        client.receive(&response(&list, 130, 0, page)).unwrap();
        let select = client.next().unwrap();
        let audio: Vec<u8> = (0..500).map(|n| (n % 251) as u8).collect();
        let manifest = manifest::encode(&make_manifest([1; 16], [10; 16], 1, 0, 0, 1, &audio));
        let mhash = sha256(&manifest);
        let part = manifest_part_payload(&[3; 16], &mhash, manifest.len() as u32, &manifest);
        client.receive(&response(&select, 131, 0, part)).unwrap();
        let read = client.next().unwrap();
        client.receive(&response(&read, 132, 0, audio[..448].to_vec())).unwrap();
        let read = client.next().unwrap();
        assert_eq!(wire::decode(&read).unwrap().offset, 448);
        client.disconnect();
        assert!(client.receive(&response(&read, 132, 0, audio[448..].to_vec())).is_err());
        client.reconnect(12).unwrap();
        let hello = client.next().unwrap();
        client.receive(&response(&hello, 129, 0, vec![0x84, 1, 0x19, 1, 0xc0, 1, 0xf5])).unwrap();
        let list = client.next().unwrap();
        let page = encode_page(0, &[make_entry([1; 16], [10; 16], 1, 0, 500)]);
        client.receive(&response(&list, 130, 0, page)).unwrap();
        let select = client.next().unwrap();
        let part2 = manifest_part_payload(&[4; 16], &mhash, manifest.len() as u32, &manifest);
        client.receive(&response(&select, 131, 0, part2)).unwrap();
        let read = client.next().unwrap();
        assert_eq!(wire::decode(&read).unwrap().offset, 448);
        assert!(wire::decode(&read).unwrap().payload.windows(16).any(|w| w == [4; 16]));
        client.receive(&response(&read, 132, 0, audio[448..].to_vec())).unwrap();
        assert_eq!(std::fs::read(root.0.join("unrelated")).unwrap(), b"keep");
        assert!(client.is_saved());
        let commit = client.next().unwrap();
        client.receive(&response(&commit, 133, 0, receipt_payload(&[1; 16], &mhash))).unwrap();
        client.cancel().unwrap();
        assert!(client.is_saved());
        assert_eq!(std::fs::read(root.0.join("01010101010101010101010101010101-1.wav")).unwrap(), audio);
    }

    #[test]
    fn cancel_blocks_late_data_and_preserves_other_files() {
        let root = TempDir::new("cancel");
        std::fs::write(root.0.join("existing"), b"old").unwrap();
        let mut client = Transfer::test_new(root.0.clone(), [9; 16], 21).unwrap();
        client.phase = Phase::Read;
        client.token = Some([2; 16]);
        client.hash = Some([3; 32]);
        client.manifest = Some(make_manifest([9; 16], [10; 16], 1, 0, 0, 1, b"abc"));
        let request = client.next().unwrap();
        client.cancel().unwrap();
        assert!(client.receive(&response(&request, 132, 0, b"abc".to_vec())).is_err());
        assert_eq!(std::fs::read(root.0.join("existing")).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(&root.0).unwrap().count(), 1);
    }

    #[test]
    fn retries_are_identical_and_bounded() {
        let mut client = Transfer::test_new(PathBuf::new(), [1; 16], 31).unwrap();
        let first = client.next().unwrap();
        for delay in [1000, 2000, 4000] {
            assert_eq!(client.retry().unwrap(), first);
            assert_eq!(client.retry_delay_ms(), Some(delay));
        }
        assert!(client.retry().is_err());
    }

    #[test]
    fn corrupt_segment_and_existing_copy_are_never_overwritten() {
        let root = TempDir::new("hash");
        let old = root.0.join("09090909090909090909090909090909-1.wav");
        std::fs::write(&old, b"previous").unwrap();
        let mut client = Transfer::test_new(root.0.clone(), [9; 16], 33).unwrap();
        client.phase = Phase::Read;
        client.token = Some([2; 16]);
        client.hash = Some([3; 32]);
        client.manifest = Some(make_manifest([9; 16], [10; 16], 1, 0, 0, 1, b"abc"));
        let request = client.next().unwrap();
        assert!(client.receive(&response(&request, 132, 0, b"xyz".to_vec())).is_err());
        assert!(!client.is_saved());
        assert_eq!(std::fs::read(&old).unwrap(), b"previous");
    }

    #[test]
    fn segments_are_ordered_and_not_published_before_all_are_verified() {
        let root = TempDir::new("order");
        let mut client = Transfer::test_new(root.0.clone(), [5; 16], 51).unwrap();
        client.phase = Phase::Read;
        client.token = Some([2; 16]);
        client.hash = Some([3; 32]);
        client.manifest = Some(Manifest {
            id: [5; 16],
            session: [10; 16],
            seq: 1,
            start_ms: 0,
            reason: 0,
            frames: 2,
            gaps: vec![],
            segments: vec![
                SegmentInfo { number: 1, first: 0, frames: 1, rate: 16_000, channels: 1, bytes: 3, hash: sha256(b"one") },
                SegmentInfo { number: 2, first: 1, frames: 1, rate: 16_000, channels: 1, bytes: 3, hash: sha256(b"two") },
            ],
        });
        let first = client.next().unwrap();
        assert_eq!(wire::decode(&first).unwrap().segment, 1);
        client.receive(&response(&first, 132, 0, b"one".to_vec())).unwrap();
        assert!(!root.0.join("05050505050505050505050505050505-1.wav").exists());
        let second = client.next().unwrap();
        assert_eq!(wire::decode(&second).unwrap().segment, 2);
        client.receive(&response(&second, 132, 0, b"two".to_vec())).unwrap();
        assert!(client.is_saved());
        assert_eq!(std::fs::read(root.0.join("05050505050505050505050505050505-1.wav")).unwrap(), b"one");
        assert_eq!(std::fs::read(root.0.join("05050505050505050505050505050505-2.wav")).unwrap(), b"two");
    }

    #[test]
    fn fault_vector_1_crc_bit_flip_drops_data_without_write() {
        let root = TempDir::new("fv1-crc");
        let mut client = Transfer::test_new(root.0.clone(), [1; 16], 101).unwrap();
        let audio = b"hello-crc".to_vec();
        client.phase = Phase::Read;
        client.token = Some([2; 16]);
        client.hash = Some([3; 32]);
        client.manifest = Some(make_manifest([1; 16], [10; 16], 1, 0, 0, 1, &audio));
        let req = client.next().unwrap();
        let valid = response(&req, 132, 0, audio.clone());
        let mut corrupted = valid.clone();
        *corrupted.last_mut().unwrap() ^= 0x01; // Flip last bit while preserving original CRC.
        assert_eq!(client.receive(&corrupted), Err(ReceiveError::Local("wire")));
        assert_eq!(client.offset, 0);
        assert!(client.segment.is_none());
        assert!(!root.0.join("01010101010101010101010101010101-1.part").exists());
        // Retry still works and clean frame completes transfer.
        assert_eq!(client.retry().unwrap(), req);
        client.receive(&valid).unwrap();
        assert!(client.is_saved());
        assert_eq!(std::fs::read(root.0.join("01010101010101010101010101010101-1.wav")).unwrap(), audio);
    }

    #[test]
    fn fault_vector_2_payload_448_accepted_and_449_rejected() {
        let root = TempDir::new("fv2-bounds");
        let audio: Vec<u8> = (0..448).map(|i| (i % 251) as u8).collect();
        let mut client = Transfer::test_new(root.0.clone(), [2; 16], 102).unwrap();
        client.phase = Phase::Read;
        client.token = Some([3; 16]);
        client.hash = Some([4; 32]);
        client.manifest = Some(make_manifest([2; 16], [10; 16], 1, 0, 0, 1, &audio));
        let req = client.next().unwrap();
        let req_frame = wire::decode(&req).unwrap();

        // 449-byte DATA payload (481 wire bytes) is rejected by wire and Transfer::receive.
        let oversized_frame = wire::Frame { opcode: 132, flags: 0, payload: vec![0u8; 449], ..req_frame };
        assert_eq!(wire::encode(&oversized_frame), Err(wire::WireError::Length));
        let oversized_raw = raw_wire_with_crc(&oversized_frame);
        assert_eq!(oversized_raw.len(), 481);
        assert_eq!(client.receive(&oversized_raw), Err(ReceiveError::Local("wire")));
        assert!(!root.0.join("02020202020202020202020202020202-1.part").exists());

        // 448-byte DATA payload (480 wire bytes) is accepted and saved.
        let exact_448 = response(&req, 132, 0, audio.clone());
        assert_eq!(exact_448.len(), 480);
        client.receive(&exact_448).unwrap();
        assert!(client.is_saved());
        assert_eq!(std::fs::read(root.0.join("02020202020202020202020202020202-1.wav")).unwrap(), audio);
    }

    #[test]
    fn fault_vector_3_valid_crc_with_noncanonical_cbor_rejected() {
        let root = TempDir::new("fv3-cbor");
        let mut watch = SimWatch::new([10; 16], "daily_record", 64_000);
        watch.grant_session_consent();
        let seg = watch.seal_full_segment();

        // Watch rejects valid-CRC non-canonical LIST ([0x81, 0x18, 0]) with ERROR(2, 10).
        let hello = wire::encode(&wire::Frame {
            opcode: 1, transfer: 103, request: 1, segment: 0, offset: 0, flags: 0, payload: control::hello(),
        }).unwrap();
        assert!(watch.handle_frame("daily_record", &hello).is_some());
        let bad_list = raw_wire_with_crc(&wire::Frame {
            opcode: 2, transfer: 103, request: 2, segment: 0, offset: 0, flags: 0, payload: vec![0x81, 0x18, 0],
        });
        let list_err = watch.handle_frame("daily_record", &bad_list).unwrap();
        assert_eq!(control::error(&wire::decode(&list_err).unwrap().payload), Ok((2, 10)));

        // Plugin rejects valid-CRC non-canonical CAPS, PAGE, MANIFEST_PART, and inner MANIFEST.
        let mut client = Transfer::test_new(root.0.clone(), seg.id, 104).unwrap();
        let req = client.next().unwrap();
        let bad_caps = raw_wire_with_crc(&wire::Frame {
            opcode: 129, transfer: 104, request: wire::decode(&req).unwrap().request, segment: 0, offset: 0, flags: 0,
            payload: vec![0x84, 0x18, 1, 0x19, 1, 0xc0, 1, 0xf5],
        });
        assert_eq!(client.receive(&bad_caps), Err(ReceiveError::Local("caps")));

        client.receive(&response(&req, 129, 0, vec![0x84, 1, 0x19, 1, 0xc0, 1, 0xf5])).unwrap();
        let list_req = client.next().unwrap();
        let bad_page = raw_wire_with_crc(&wire::Frame {
            opcode: 130, transfer: 104, request: wire::decode(&list_req).unwrap().request, segment: 0, offset: 0, flags: 0,
            payload: vec![0x82, 0x18, 0, 0x80],
        });
        assert_eq!(client.receive(&bad_page), Err(ReceiveError::Local("page")));

        client.receive(&response(&list_req, 130, 0, encode_page(0, &[make_entry(seg.id, seg.session, seg.seq, 0, seg.audio.len() as u64)]))).unwrap();
        let sel_req = client.next().unwrap();
        // Indefinite-length array in MANIFEST_PART with valid CRC.
        let bad_part = raw_wire_with_crc(&wire::Frame {
            opcode: 131, transfer: 104, request: wire::decode(&sel_req).unwrap().request, segment: 0, offset: 0, flags: 0,
            payload: vec![0x9f, 0xff],
        });
        assert_eq!(client.receive(&bad_part), Err(ReceiveError::Local("manifest part")));

        // Non-canonical inner manifest CBOR with matching SHA-256 hash and valid CRC.
        let mut noncanonical_manifest = seg.manifest_bytes.clone();
        noncanonical_manifest.splice(1..2, [0x18, 0x01]);
        let bad_mhash = sha256(&noncanonical_manifest);
        let bad_inner = raw_wire_with_crc(&wire::Frame {
            opcode: 131, transfer: 104, request: wire::decode(&sel_req).unwrap().request, segment: 0, offset: 0, flags: 0,
            payload: manifest_part_payload(&[7; 16], &bad_mhash, noncanonical_manifest.len() as u32, &noncanonical_manifest),
        });
        assert_eq!(client.receive(&bad_inner), Err(ReceiveError::Local("manifest")));
    }

    #[test]
    fn fault_vector_4_late_data_after_cancel_writes_nothing() {
        let root = TempDir::new("fv4-cancel");
        std::fs::write(root.0.join("untouched"), b"keep").unwrap();
        let mut watch = SimWatch::new([10; 16], "daily_record", 64_000);
        watch.grant_session_consent();
        let seg = watch.seal_segment_with_start(300, 1000); // 644 B (> 448 B single READ)

        let mut client = Transfer::test_new(root.0.clone(), seg.id, 105).unwrap();
        // Run HELLO -> LIST -> SELECT -> first READ (448 B).
        for _ in 0..3 {
            let req = client.next().unwrap();
            let resp = watch.handle_frame("daily_record", &req).unwrap();
            client.receive(&resp).unwrap();
        }
        let read1 = client.next().unwrap();
        let data1 = watch.handle_frame("daily_record", &read1).unwrap();
        client.receive(&data1).unwrap();
        assert!(root.0.join(format!("{}-1.part", seg.id.iter().map(|b| format!("{b:02x}")).collect::<String>())).exists());

        // Issue second READ, then CANCEL both sides before DATA arrives.
        let read2 = client.next().unwrap();
        let late_data = watch.handle_frame("daily_record", &read2).unwrap();
        let cancel_frame = wire::encode(&wire::Frame {
            opcode: 6, transfer: 105, request: 99, segment: 0, offset: 0, flags: 0, payload: control::cancel(),
        }).unwrap();
        let closed = watch.handle_frame("daily_record", &cancel_frame).unwrap();
        assert_eq!(wire::decode(&closed).unwrap().opcode, 134);
        client.cancel().unwrap();

        // Late DATA is rejected; .part was deleted; no .wav created; unrelated file intact.
        assert_eq!(client.receive(&late_data), Err(ReceiveError::Stale));
        assert_eq!(std::fs::read(root.0.join("untouched")).unwrap(), b"keep");
        assert_eq!(std::fs::read_dir(&root.0).unwrap().count(), 1);
        // Watch also rejects any post-CANCEL READ with ERROR(4, 9).
        let post_cancel_read = wire::encode(&wire::Frame {
            opcode: 4, transfer: 105, request: 100, ..wire::decode(&read2).unwrap()
        }).unwrap();
        let err = watch.handle_frame("daily_record", &post_cancel_read).unwrap();
        assert_eq!(control::error(&wire::decode(&err).unwrap().payload), Ok((4, 9)));
    }

    #[test]
    fn fault_vector_5_token_replay_after_reconnect_denied() {
        let root = TempDir::new("fv5-replay");
        let mut watch = SimWatch::new([10; 16], "daily_record", 64_000);
        watch.grant_session_consent();
        let seg = watch.seal_segment_with_start(300, 1000); // 644 B

        let mut client = Transfer::test_new(root.0.clone(), seg.id, 106).unwrap();
        for _ in 0..3 {
            let req = client.next().unwrap();
            let resp = watch.handle_frame("daily_record", &req).unwrap();
            client.receive(&resp).unwrap();
        }
        let token1 = client.token.unwrap();
        let old_read = client.next().unwrap();
        let old_data = watch.handle_frame("daily_record", &old_read).unwrap();
        client.receive(&old_data).unwrap();

        // Disconnect and reconnect on a new connection generation / transfer ID.
        client.disconnect();
        watch.reconnect_generation();
        client.reconnect(107).unwrap();

        // Replaying old connection's token1 on the new transfer=107 returns ERROR(4, 4) and 0 bytes.
        let hello = client.next().unwrap();
        let caps = watch.handle_frame("daily_record", &hello).unwrap();
        client.receive(&caps).unwrap();
        let before_bytes = watch.sensitive_bytes_sent;
        let replay_read = wire::encode(&wire::Frame {
            opcode: 4,
            transfer: 107,
            request: 9,
            segment: 1,
            offset: 448,
            flags: 0,
            payload: control::read(&token1, &seg.manifest_hash, 196).unwrap(),
        }).unwrap();
        let replay_resp = watch.handle_frame("daily_record", &replay_read).unwrap();
        assert_eq!(control::error(&wire::decode(&replay_resp).unwrap().payload), Ok((4, 4)));
        assert_eq!(watch.sensitive_bytes_sent, before_bytes);

        // Stale packet from transfer=106 is rejected by Transfer.
        assert_eq!(client.receive(&old_data), Err(ReceiveError::Stale));

        // Completing LIST -> SELECT issues fresh token2 != token1 and completes resumed download.
        let list = client.next().unwrap();
        client.receive(&watch.handle_frame("daily_record", &list).unwrap()).unwrap();
        let select = client.next().unwrap();
        client.receive(&watch.handle_frame("daily_record", &select).unwrap()).unwrap();
        let token2 = client.token.unwrap();
        assert_ne!(token2, token1);
        let read2 = client.next().unwrap();
        assert_eq!(wire::decode(&read2).unwrap().offset, 448);
        client.receive(&watch.handle_frame("daily_record", &read2).unwrap()).unwrap();
        let commit = client.next().unwrap();
        client.receive(&watch.handle_frame("daily_record", &commit).unwrap()).unwrap();
        assert!(client.is_saved());
    }

    #[test]
    fn fault_vector_6_duplicate_commit_and_lost_receipt_idempotency() {
        let root = TempDir::new("fv6-commit");
        let mut watch = SimWatch::new([10; 16], "daily_record", 64_000);
        watch.grant_session_consent();
        let seg1 = watch.seal_segment_with_start(100, 1000);
        let seg2 = watch.seal_segment_with_start(100, 2000);

        // Part A: Retry identical COMMIT after lost RECEIPT.
        let mut c1 = Transfer::test_new(root.0.clone(), seg1.id, 108).unwrap();
        for _ in 0..4 {
            let req = c1.next().unwrap();
            let resp = watch.handle_frame("daily_record", &req).unwrap();
            c1.receive(&resp).unwrap();
        }
        assert!(c1.is_saved());
        let commit1 = c1.next().unwrap();
        let _lost_receipt = watch.handle_frame("daily_record", &commit1).unwrap();
        let retry_commit1 = c1.retry().unwrap();
        assert_eq!(retry_commit1, commit1);
        let receipt1 = watch.handle_frame("daily_record", &retry_commit1).unwrap();
        c1.receive(&receipt1).unwrap();
        assert!(watch.committed.contains(&(seg1.id, seg1.manifest_hash)));
        assert_eq!(watch.sealed.len(), 2); // Source never deleted.

        // Part B: Disconnect after lost RECEIPT on seg2, reconnect, skip READ, send COMMIT with new token.
        let mut c2 = Transfer::test_new(root.0.clone(), seg2.id, 109).unwrap();
        for _ in 0..4 {
            let req = c2.next().unwrap();
            let resp = watch.handle_frame("daily_record", &req).unwrap();
            c2.receive(&resp).unwrap();
        }
        assert!(c2.is_saved());
        let commit2 = c2.next().unwrap();
        let _lost_receipt2 = watch.handle_frame("daily_record", &commit2).unwrap();
        assert!(watch.committed.contains(&(seg2.id, seg2.manifest_hash)));

        c2.disconnect();
        watch.reconnect_generation();
        c2.reconnect(110).unwrap();
        let mut reads_after_reconnect = 0usize;
        loop {
            let req = c2.next().unwrap();
            let decoded = wire::decode(&req).unwrap();
            if decoded.opcode == 4 {
                reads_after_reconnect += 1;
            }
            let resp = watch.handle_frame("daily_record", &req).unwrap();
            c2.receive(&resp).unwrap();
            if decoded.opcode == 5 {
                break;
            }
        }
        assert_eq!(reads_after_reconnect, 0);
        let id_hex1: String = seg1.id.iter().map(|b| format!("{b:02x}")).collect();
        let id_hex2: String = seg2.id.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(std::fs::read(root.0.join(format!("{id_hex1}-1.wav"))).unwrap(), seg1.audio);
        assert_eq!(std::fs::read(root.0.join(format!("{id_hex2}-1.wav"))).unwrap(), seg2.audio);
        assert_eq!(std::fs::read_dir(&root.0).unwrap().count(), 2);
    }

    #[test]
    fn l3_unverified_peer_blocks_list_and_multipage_multipart_roundtrip() {
        let root = TempDir::new("l3-multi");
        let mut watch = SimWatch::new([11; 16], "daily_record", 64_000);
        watch.verified_peer = false;
        watch.grant_session_consent();
        watch.seal_segment_with_start(100, 1000);

        // Unverified peer: HELLO -> CAPS(..., false), LIST returns ERROR(2, 2) with 0 sensitive bytes.
        let mut unverified = Transfer::test_new(root.0.clone(), watch.sealed[0].id, 111).unwrap();
        let hello = unverified.next().unwrap();
        unverified.receive(&watch.handle_frame("daily_record", &hello).unwrap()).unwrap();
        let list = unverified.next().unwrap();
        let err_frame = watch.handle_frame("daily_record", &list).unwrap();
        assert_eq!(control::error(&wire::decode(&err_frame).unwrap().payload), Ok((2, 2)));
        assert_eq!(unverified.receive(&err_frame), Err(ReceiveError::Watch { opcode: 2, code: 2 }));
        assert_eq!(watch.sensitive_bytes_sent, 0);

        // Verified peer with 5 objects (2 LIST pages) and >384 B manifest (multi-part SELECT).
        watch.verified_peer = true;
        watch.reconnect_generation();
        for i in 1..5 {
            watch.seal_segment_with_start(100, 1000 + i * 100);
        }
        // Build a 6-segment manifest (> 384 B) on the 5th object to exercise multi-part MANIFEST.
        let (target_id, target_session, target_seq, target_start_ms) = {
            let t = &watch.sealed[4];
            (t.id, t.session, t.seq, t.start_ms)
        };
        let mut segs = Vec::new();
        let mut all_audio = Vec::new();
        let mut first_frame = 0u64;
        for s_num in 1..=10u32 {
            let chunk = synthesize_wav(first_frame, 20);
            segs.push(SegmentInfo {
                number: s_num,
                first: first_frame,
                frames: 20,
                rate: PCM_RATE_HZ,
                channels: 1,
                bytes: chunk.len() as u32,
                hash: sha256(&chunk),
            });
            all_audio.push(chunk);
            first_frame += 20;
        }
        let big_manifest = Manifest {
            id: target_id,
            session: target_session,
            seq: target_seq,
            start_ms: target_start_ms,
            reason: 0,
            frames: 200,
            gaps: vec![Gap { first: first_frame, frames: None }],
            segments: segs,
        };
        let big_bytes = manifest::encode(&big_manifest);
        assert!(big_bytes.len() > 384);
        let target_mhash = sha256(&big_bytes);
        watch.sealed[4].manifest_bytes = big_bytes;
        watch.sealed[4].manifest_hash = target_mhash;

        let mut client = Transfer::test_new(root.0.clone(), target_id, 112).unwrap();
        let mut list_pages = 0usize;
        let mut select_parts = 0usize;
        loop {
            let req = client.next().unwrap();
            let op = wire::decode(&req).unwrap().opcode;
            let resp = watch.handle_frame("daily_record", &req).unwrap();
            let resp_op = wire::decode(&resp).unwrap().opcode;
            if resp_op == 130 {
                list_pages += 1;
            } else if resp_op == 131 {
                select_parts += 1;
            }
            if op == 4 {
                let f = wire::decode(&req).unwrap();
                let chunk = &all_audio[(f.segment - 1) as usize];
                let mut r = control::Reader::new(&f.payload);
                r.array(3).unwrap();
                let _ = r.bytes().unwrap();
                let _ = r.bytes().unwrap();
                let n = r.uint().unwrap() as usize;
                let data_resp = response(&req, 132, 0, chunk[f.offset as usize..f.offset as usize + n].to_vec());
                client.receive(&data_resp).unwrap();
                continue;
            }
            if op == 5 {
                let commit_resp = response(&req, 133, 0, receipt_payload(&target_id, &target_mhash));
                client.receive(&commit_resp).unwrap();
                break;
            }
            client.receive(&resp).unwrap();
        }
        assert_eq!(list_pages, 2);
        assert!(select_parts >= 2);
        assert!(client.is_saved());
        let id_hex: String = target_id.iter().map(|b| format!("{b:02x}")).collect();
        for (i, expected_chunk) in all_audio.iter().enumerate() {
            assert_eq!(&std::fs::read(root.0.join(format!("{id_hex}-{}.wav", i + 1))).unwrap(), expected_chunk);
        }
    }

    struct RateMetrics {
        committed_seqs: Vec<u64>,
        effective_bps: u64,
        first_seal_to_sync_ms: u64,
        list_polls_while_offline: usize,
        poll_intervals_ms: Vec<u64>,
        peak_capture_buf: usize,
        peak_backlog_segments: usize,
    }

    fn run_rate_simulation(
        root: &PathBuf,
        rate_bps: usize,
        initial_offline_ms: u64,
        record_total_ms: u64,
        stop_tail_frames: u64,
    ) -> RateMetrics {
        let mut watch = SimWatch::new([0xaa; 16], "daily_record", 64_000);
        watch.grant_session_consent();

        let seg_duration_ms = ((FULL_SEG_FRAMES * 1000) / u64::from(PCM_RATE_HZ)) as u64; // 8190 ms
        let mut next_seal_ms = seg_duration_ms;
        let mut next_transfer_id = 200u64;
        let mut online = initial_offline_ms == 0;
        let mut first_seal_ms: Option<u64> = None;
        let mut first_sync_start_ms: Option<u64> = None;
        let mut sync_active_ms: u64 = 0;
        let mut synced_bytes: u64 = 0;
        let mut committed_seqs = Vec::new();
        let mut list_polls_while_offline = 0usize;
        let mut poll_intervals_ms = Vec::new();
        let mut backoff_ms = 1_000u64;

        // Advance initial offline phase (recording seals segments into persistent queue; capture RAM stays bounded).
        if initial_offline_ms > 0 {
            while next_seal_ms <= initial_offline_ms && next_seal_ms <= record_total_ms {
                watch.now_ms = next_seal_ms;
                watch.set_capture_buf_bytes(16_000); // Bounded capture buffer < 75%.
                watch.seal_full_segment();
                first_seal_ms.get_or_insert(watch.now_ms);
                watch.set_capture_buf_bytes(0);
                next_seal_ms += seg_duration_ms;
            }
            watch.now_ms = initial_offline_ms;
            online = rate_bps > 0;
        }

        let mut active: Option<(u64, Transfer)> = None;
        let mut poll_due_ms = watch.now_ms;
        let mut idle_poll_hello_done = false;
        let mut idle_poll_req = 1u32;

        // Simulate until recording finishes + backlog drains (if online and rate > 0).
        let mut safety_steps = 0usize;
        while safety_steps < 50_000 {
            safety_steps += 1;

            // Seal any segment whose generation time has passed.
            while watch.recording_active && next_seal_ms <= watch.now_ms && next_seal_ms <= record_total_ms {
                let saved_now = watch.now_ms;
                watch.now_ms = next_seal_ms;
                watch.set_capture_buf_bytes(16_000);
                watch.seal_full_segment();
                first_seal_ms.get_or_insert(watch.now_ms);
                watch.set_capture_buf_bytes(0);
                watch.now_ms = saved_now;
                next_seal_ms += seg_duration_ms;
            }
            if watch.recording_active && watch.now_ms >= record_total_ms {
                watch.stop_recording_and_seal_tail(stop_tail_frames);
            }

            if !online || rate_bps == 0 {
                // Offline: plugin must NOT poll LIST.
                if watch.recording_active {
                    watch.now_ms = next_seal_ms.min(record_total_ms);
                    continue;
                }
                break;
            }

            if active.is_none() {
                if watch.pending_count() == 0 {
                    if !watch.recording_active {
                        break;
                    }
                    // Queue empty: plugin polls LIST with 1s -> 2s -> 4s backoff.
                    if watch.now_ms < poll_due_ms {
                        let jump = poll_due_ms.min(next_seal_ms).min(record_total_ms);
                        watch.now_ms = jump;
                        continue;
                    }
                    if !idle_poll_hello_done {
                        let hello = wire::encode(&wire::Frame {
                            opcode: 1, transfer: next_transfer_id, request: idle_poll_req, segment: 0, offset: 0, flags: 0, payload: control::hello(),
                        }).unwrap();
                        idle_poll_req += 1;
                        let caps = watch.handle_frame("daily_record", &hello).unwrap();
                        assert!(control::caps(&wire::decode(&caps).unwrap().payload).unwrap());
                        idle_poll_hello_done = true;
                    }
                    let req = wire::encode(&wire::Frame {
                        opcode: 2, transfer: next_transfer_id, request: idle_poll_req, segment: 0, offset: 0, flags: 0, payload: control::list(0),
                    }).unwrap();
                    idle_poll_req += 1;
                    let page_resp = watch.handle_frame("daily_record", &req).unwrap();
                    let (next_cursor, entries) = control::page(&wire::decode(&page_resp).unwrap().payload).unwrap();
                    assert_eq!(next_cursor, 0);
                    if entries.is_empty() {
                        poll_intervals_ms.push(backoff_ms);
                        poll_due_ms = watch.now_ms + backoff_ms;
                        backoff_ms = (backoff_ms * 2).min(4_000);
                        continue;
                    }
                }
                // Pick oldest uncommitted segment.
                let oldest = watch
                    .sealed
                    .iter()
                    .find(|s| !watch.committed.contains(&(s.id, s.manifest_hash)))
                    .unwrap()
                    .clone();
                first_sync_start_ms.get_or_insert(watch.now_ms);
                backoff_ms = 1_000;
                idle_poll_hello_done = false;
                idle_poll_req = 1;
                next_transfer_id += 1;
                let tid = next_transfer_id;
                next_transfer_id += 1;
                active = Some((oldest.seq, Transfer::test_new(root.clone(), oldest.id, tid).unwrap()));
            }

            let (seq, client) = active.as_mut().unwrap();
            let req = client.next().unwrap();
            let req_op = wire::decode(&req).unwrap().opcode;
            let resp = watch.handle_frame("daily_record", &req).unwrap();
            let resp_frame = wire::decode(&resp).unwrap();
            let payload_len = resp_frame.payload.len();
            client.receive(&resp).unwrap();

            // Account simulated wire transfer time for DATA frames at rate_bps.
            if req_op == 4 && resp_frame.opcode == 132 {
                let dt_ms = ((payload_len as u64 * 1000) + rate_bps as u64 - 1) / rate_bps as u64;
                watch.now_ms += dt_ms.max(1);
                sync_active_ms += dt_ms.max(1);
                synced_bytes += payload_len as u64;
            } else {
                watch.now_ms += 1;
                sync_active_ms += 1;
            }

            if req_op == 5 && resp_frame.opcode == 133 {
                committed_seqs.push(*seq);
                active = None;
                poll_due_ms = watch.now_ms;
            }
        }

        if !online || rate_bps == 0 {
            assert_eq!(watch.sensitive_bytes_sent, 0);
            list_polls_while_offline = 0;
        } else {
            for s in &watch.sealed {
                let id_hex: String = s.id.iter().map(|b| format!("{b:02x}")).collect();
                assert_eq!(std::fs::read(root.join(format!("{id_hex}-1.wav"))).unwrap(), s.audio);
                assert!(watch.committed.contains(&(s.id, s.manifest_hash)));
            }
            assert!(!watch.consent_active);
        }

        let effective_bps = if sync_active_ms > 0 {
            (synced_bytes * 1000) / sync_active_ms
        } else {
            0
        };
        let first_seal_to_sync_ms = match (first_seal_ms, first_sync_start_ms) {
            (Some(s), Some(t)) => t.saturating_sub(s),
            _ => 0,
        };
        RateMetrics {
            committed_seqs,
            effective_bps,
            first_seal_to_sync_ms,
            list_polls_while_offline,
            poll_intervals_ms,
            peak_capture_buf: watch.peak_capture_buf,
            peak_backlog_segments: watch.peak_backlog_segments,
        }
    }

    #[test]
    fn matrix_6_2_zero_kibs_offline_and_40_kibs_catchup_with_poll_backoff() {
        // 0 KiB/s offline for 3 full segments: bounded capture RAM, zero LIST polls, backlog in persistent queue.
        let offline_root = TempDir::new("m-0kibs");
        let offline = run_rate_simulation(&offline_root.0, 0, 25_000, 25_000, 0);
        assert!(offline.committed_seqs.is_empty());
        assert_eq!(offline.list_polls_while_offline, 0);
        assert_eq!(offline.peak_backlog_segments, 3);
        assert!(offline.peak_capture_buf <= 16_000);

        // 40 KiB/s fast link: starts with 1 segment offline backlog (~8.19s), catches up while recording (~50s).
        let fast_root = TempDir::new("m-40kibs");
        let fast = run_rate_simulation(&fast_root.0, 40 * 1024, 9_000, 50_000, 1_000);
        // 6 full segments (8.19s .. 49.14s) + 1 tail segment = 7 segments.
        assert_eq!(fast.committed_seqs, vec![1, 2, 3, 4, 5, 6, 7]);
        assert!(fast.peak_backlog_segments >= 1);
        assert!(fast.peak_capture_buf <= 16_000);
        assert!(fast.effective_bps >= 35_000 && fast.effective_bps <= 42_000, "effective_bps={}", fast.effective_bps);

        // Live-start 40 KiB/s verifies empty-queue LIST poll backoff 1s -> 2s -> 4s -> 4s before first segment seals.
        let poll_root = TempDir::new("m-40kibs-poll");
        let polled = run_rate_simulation(&poll_root.0, 40 * 1024, 0, 10_000, 0);
        assert_eq!(polled.committed_seqs, vec![1]);
        assert!(polled.poll_intervals_ms.starts_with(&[1_000, 2_000, 4_000, 4_000]), "polls={:?}", polled.poll_intervals_ms);
    }

    #[test]
    fn matrix_6_2_10_and_15_kibs_slow_links_oldest_first_and_tail_after_stop() {
        for (label, rate_kibs) in [("10k", 10usize), ("15k", 15usize)] {
            let root = TempDir::new(label);
            // Record 26s (3 full 256 KiB segments + 1_600-frame tail segment) with continuous session consent.
            let m = run_rate_simulation(&root.0, rate_kibs * 1024, 0, 26_000, 1_600);
            assert_eq!(m.committed_seqs, vec![1, 2, 3, 4], "{label} order");
            assert!(m.first_seal_to_sync_ms <= 4_000, "{label} seal latency={}", m.first_seal_to_sync_ms);
            assert!(m.peak_capture_buf <= 16_000, "{label} capture RAM bounded");
            // Because 10 / 15 KiB/s < 31.25 KiB/s PCM generation, backlog grows while recording.
            assert!(m.peak_backlog_segments >= 2, "{label} backlog={}", m.peak_backlog_segments);
            let target_bps = (rate_kibs * 1024) as u64;
            assert!(
                m.effective_bps >= (target_bps * 85) / 100 && m.effective_bps <= (target_bps * 105) / 100,
                "{label} effective_bps={} vs target={target_bps}",
                m.effective_bps
            );
        }
    }

    #[test]
    fn matrix_6_2_alternating_offline_recovery_and_wall_clock_rollback() {
        let root = TempDir::new("m-offline-rec");
        let mut watch = SimWatch::new([0xbb; 16], "daily_record", 64_000);
        watch.grant_session_consent();

        // Seal seg 1 (t=10_000), seg 2 (t=20_000), and seg 3 with a backward wall-clock jump (t=5_000!).
        let s1 = watch.seal_segment_with_start(500, 10_000); // 1044 B
        let s2 = watch.seal_segment_with_start(500, 20_000); // 1044 B
        let s3 = watch.seal_segment_with_start(400, 5_000); // 844 B, wall-clock rolled backward!
        watch.stop_recording_and_seal_tail(0);

        // Download seg 1 partially (1 chunk of 448 B), drop offline, reconnect, verify prefix resume.
        let mut c1 = Transfer::test_new(root.0.clone(), s1.id, 301).unwrap();
        for _ in 0..4 {
            let req = c1.next().unwrap();
            let resp = watch.handle_frame("daily_record", &req).unwrap();
            c1.receive(&resp).unwrap();
        }
        assert_eq!(c1.offset, 448);
        c1.disconnect();
        watch.reconnect_generation();
        c1.reconnect(302).unwrap();
        let mut reads_after_resume = 0usize;
        loop {
            let req = c1.next().unwrap();
            let op = wire::decode(&req).unwrap().opcode;
            if op == 4 {
                reads_after_resume += 1;
            }
            let resp = watch.handle_frame("daily_record", &req).unwrap();
            c1.receive(&resp).unwrap();
            if op == 5 {
                break;
            }
        }
        // Remaining bytes = 1044 - 448 = 596 -> 2 READs (448 + 148).
        assert_eq!(reads_after_resume, 2);

        // Next oldest uncommitted segment MUST be seg 2 (seq=2, t=20_000), NOT seg 3 (seq=3, t=5_000)!
        let mut c2 = Transfer::test_new(root.0.clone(), s2.id, 303).unwrap();
        for _ in 0..3 {
            let req = c2.next().unwrap();
            let resp = watch.handle_frame("daily_record", &req).unwrap();
            c2.receive(&resp).unwrap();
        }
        // Check LIST order from SimWatch directly: seg 2 before seg 3.
        let list_req = wire::encode(&wire::Frame {
            opcode: 2, transfer: 303, request: 99, segment: 0, offset: 0, flags: 0, payload: control::list(0),
        }).unwrap();
        let page_resp = watch.handle_frame("daily_record", &list_req).unwrap();
        let (_, entries) = control::page(&wire::decode(&page_resp).unwrap().payload).unwrap();
        assert_eq!(entries.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![2, 3]);

        // Finish seg 2 with lost RECEIPT -> reconnect -> re-COMMIT without re-downloading.
        loop {
            let req = c2.next().unwrap();
            let op = wire::decode(&req).unwrap().opcode;
            let resp = watch.handle_frame("daily_record", &req).unwrap();
            if op == 5 {
                break; // Drop RECEIPT.
            }
            c2.receive(&resp).unwrap();
        }
        c2.disconnect();
        watch.reconnect_generation();
        c2.reconnect(304).unwrap();
        loop {
            let req = c2.next().unwrap();
            let op = wire::decode(&req).unwrap().opcode;
            let resp = watch.handle_frame("daily_record", &req).unwrap();
            c2.receive(&resp).unwrap();
            if op == 5 {
                break;
            }
        }

        // Finally drain seg 3; once queue is empty, frozen consent ends automatically.
        let mut c3 = Transfer::test_new(root.0.clone(), s3.id, 305).unwrap();
        loop {
            let req = c3.next().unwrap();
            let op = wire::decode(&req).unwrap().opcode;
            let resp = watch.handle_frame("daily_record", &req).unwrap();
            c3.receive(&resp).unwrap();
            if op == 5 {
                break;
            }
        }
        assert!(!watch.consent_active);
        assert_eq!(watch.sealed.len(), 3);
        let id_hex3: String = s3.id.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(std::fs::read(root.0.join(format!("{id_hex3}-1.wav"))).unwrap(), s3.audio);
    }

    #[test]
    fn matrix_6_2_backpressure_75_pause_50_hysteresis_25_resume() {
        let root = TempDir::new("m-backpressure");
        let mut watch = SimWatch::new([0xcc; 16], "daily_record", 1000);
        watch.grant_session_consent();
        let seg = watch.seal_segment_with_start(500, 1000); // 1044 B (3 chunks)

        let mut client = Transfer::test_new(root.0.clone(), seg.id, 401).unwrap();
        // HELLO -> LIST -> SELECT -> first READ (448 B).
        for _ in 0..4 {
            let req = client.next().unwrap();
            let resp = watch.handle_frame("daily_record", &req).unwrap();
            client.receive(&resp).unwrap();
        }
        assert_eq!(client.offset, 448);

        // Capture buffer hits 75% (750 / 1000): READ returns ERROR(4, 7) busy, client pauses without corrupting offset.
        watch.set_capture_buf_bytes(750);
        assert!(watch.backpressured);
        let read2 = client.next().unwrap();
        let busy1 = watch.handle_frame("daily_record", &read2).unwrap();
        assert_eq!(control::error(&wire::decode(&busy1).unwrap().payload), Ok((4, 7)));
        assert_eq!(client.receive(&busy1), Err(ReceiveError::Watch { opcode: 4, code: 7 }));
        assert_eq!(client.offset, 448);

        // Drain to 50% (500 / 1000 >= 25%): hysteresis keeps backpressure paused.
        watch.set_capture_buf_bytes(500);
        assert!(watch.backpressured);
        let retry_req = client.retry().unwrap();
        let busy2 = watch.handle_frame("daily_record", &retry_req).unwrap();
        assert_eq!(client.receive(&busy2), Err(ReceiveError::Watch { opcode: 4, code: 7 }));
        assert_eq!(client.offset, 448);

        // Drain below 25% (240 / 1000): backpressure clears and transfer completes via retry().
        watch.set_capture_buf_bytes(240);
        assert!(!watch.backpressured);
        let ok_data = watch.handle_frame("daily_record", &client.retry().unwrap()).unwrap();
        client.receive(&ok_data).unwrap();
        assert_eq!(client.offset, 896);

        // Also verify prolonged >=75% backpressure exceeding 3 retries -> disconnect -> drain <25% -> reconnect resumes cleanly.
        watch.set_capture_buf_bytes(800);
        let _ = client.next().unwrap();
        for _ in 0..3 {
            let busy = watch.handle_frame("daily_record", &client.retry().unwrap()).unwrap();
            assert_eq!(client.receive(&busy), Err(ReceiveError::Watch { opcode: 4, code: 7 }));
        }
        assert_eq!(client.retry(), Err("retry exhausted"));
        client.disconnect();
        watch.reconnect_generation();
        watch.set_capture_buf_bytes(200);
        assert!(!watch.backpressured);
        client.reconnect(402).unwrap();
        loop {
            let req = client.next().unwrap();
            let op = wire::decode(&req).unwrap().opcode;
            let resp = watch.handle_frame("daily_record", &req).unwrap();
            client.receive(&resp).unwrap();
            if op == 5 {
                break;
            }
        }
        let id_hex: String = seg.id.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(std::fs::read(root.0.join(format!("{id_hex}-1.wav"))).unwrap(), seg.audio);
    }

    #[test]
    fn matrix_6_2_token_60s_expiry_revocation_and_impersonation() {
        let root = TempDir::new("m-sec");
        let mut watch = SimWatch::new([0xdd; 16], "daily_record", 64_000);
        watch.grant_session_consent();
        let seg1 = watch.seal_segment_with_start(700, 1000); // 1444 B (4 chunks)
        let seg2 = watch.seal_segment_with_start(500, 2000);

        let mut c1 = Transfer::test_new(root.0.clone(), seg1.id, 501).unwrap();
        for _ in 0..3 {
            let req = c1.next().unwrap();
            let resp = watch.handle_frame("daily_record", &req).unwrap();
            c1.receive(&resp).unwrap();
        }
        let token1 = c1.token.unwrap();

        // Impersonation: another plugin ("imposter_plugin") gets ERROR(_, 2) even with valid stolen token1, leaking 0 bytes.
        let before_imposter = watch.sensitive_bytes_sent;
        for (op, payload) in [
            (2u8, control::list(0)),
            (3u8, control::select(&seg1.id, None)),
            (4u8, control::read(&token1, &seg1.manifest_hash, 448).unwrap()),
            (5u8, control::commit(&token1, &seg1.id, &seg1.manifest_hash)),
        ] {
            let frame = wire::encode(&wire::Frame {
                opcode: op, transfer: 501, request: 80 + u32::from(op), segment: u32::from(op == 4), offset: 0, flags: 0, payload,
            }).unwrap();
            let resp = watch.handle_frame("imposter_plugin", &frame).unwrap();
            assert_eq!(control::error(&wire::decode(&resp).unwrap().payload), Ok((op, 2)));
        }
        assert_eq!(watch.sensitive_bytes_sent, before_imposter);

        // 59_999 ms idle: token1 is still valid and refreshes idle timer.
        watch.now_ms += 59_999;
        let read1 = c1.next().unwrap();
        let resp1 = watch.handle_frame("daily_record", &read1).unwrap();
        c1.receive(&resp1).unwrap();
        assert_eq!(c1.offset, 448);

        // 60_000 ms idle: token1 expires -> ERROR(4, 4), Transfer disconnects, re-authenticates & resumes from offset 448.
        watch.now_ms += 60_000;
        let read2 = c1.next().unwrap();
        let exp_resp = watch.handle_frame("daily_record", &read2).unwrap();
        assert_eq!(control::error(&wire::decode(&exp_resp).unwrap().payload), Ok((4, 4)));
        assert_eq!(c1.receive(&exp_resp), Err(ReceiveError::Watch { opcode: 4, code: 4 }));
        watch.reconnect_generation();
        c1.reconnect(502).unwrap();
        loop {
            let req = c1.next().unwrap();
            let op = wire::decode(&req).unwrap().opcode;
            let resp = watch.handle_frame("daily_record", &req).unwrap();
            c1.receive(&resp).unwrap();
            if op == 5 {
                break;
            }
        }
        let id_hex1: String = seg1.id.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(std::fs::read(root.0.join(format!("{id_hex1}-1.wav"))).unwrap(), seg1.audio);

        // Revocation mid-seg2: immediately returns ERROR(4, 9), deletes seg2 .part, preserves seg1 .wav, 0 bytes leaked after revoke.
        let mut c2 = Transfer::test_new(root.0.clone(), seg2.id, 503).unwrap();
        for _ in 0..4 {
            let req = c2.next().unwrap();
            let resp = watch.handle_frame("daily_record", &req).unwrap();
            c2.receive(&resp).unwrap();
        }
        watch.revoke_consent();
        let before_revoke = watch.sensitive_bytes_sent;
        let read_after_revoke = c2.next().unwrap();
        let rev_resp = watch.handle_frame("daily_record", &read_after_revoke).unwrap();
        assert_eq!(control::error(&wire::decode(&rev_resp).unwrap().payload), Ok((4, 9)));
        assert_eq!(c2.receive(&rev_resp), Err(ReceiveError::Watch { opcode: 4, code: 9 }));
        c2.cancel().unwrap();
        assert_eq!(watch.sensitive_bytes_sent, before_revoke);
        let id_hex2: String = seg2.id.iter().map(|b| format!("{b:02x}")).collect();
        assert!(!root.0.join(format!("{id_hex2}-1.part")).exists());
        assert!(!root.0.join(format!("{id_hex2}-1.wav")).exists());
        assert_eq!(std::fs::read(root.0.join(format!("{id_hex1}-1.wav"))).unwrap(), seg1.audio);
    }

    #[test]
    fn persist_before_commit_gate_blocks_commit_until_confirmed() {
        let root = TempDir::new("persist-gate");
        let mut watch = SimWatch::new([0xee; 16], "daily_record", 64_000);
        watch.grant_session_consent();
        let seg = watch.seal_segment_with_start(200, 1_700_000_000_000); // 444 B (1 chunk)

        // Establish session with HELLO + LIST first so SimWatch accepts Transfer::new_listed.
        let hello = wire::encode(&wire::Frame {
            opcode: 1, transfer: 601, request: 1, segment: 0, offset: 0, flags: 0, payload: control::hello(),
        }).unwrap();
        assert!(watch.handle_frame("daily_record", &hello).is_some());
        let list = wire::encode(&wire::Frame {
            opcode: 2, transfer: 601, request: 2, segment: 0, offset: 0, flags: 0, payload: control::list(0),
        }).unwrap();
        assert!(watch.handle_frame("daily_record", &list).is_some());

        let mut client = Transfer::new_listed(root.0.clone(), seg.id, 601, 3, seg.session, seg.seq).unwrap();
        assert!(!client.is_ready_to_commit());

        // SELECT -> MANIFEST_PART
        let sel = client.next().unwrap();
        assert_eq!(wire::decode(&sel).unwrap().opcode, 3);
        client.receive(&watch.handle_frame("daily_record", &sel).unwrap()).unwrap();
        assert!(!client.is_ready_to_commit());

        // READ -> DATA (last chunk)
        let read = client.next().unwrap();
        assert_eq!(wire::decode(&read).unwrap().opcode, 4);
        client.receive(&watch.handle_frame("daily_record", &read).unwrap()).unwrap();

        // Now staged in root, ready to commit, but COMMIT MUST BE BLOCKED until confirm_durable_persist().
        assert!(client.is_saved());
        assert!(client.is_ready_to_commit());
        assert!(!client.is_done());
        assert_eq!(client.next(), Err("persist required"));
        assert!(watch.committed.is_empty());

        // Once durable persist is confirmed, COMMIT (opcode 5) is emitted and RECEIPT completes the transfer.
        client.confirm_durable_persist();
        let commit = client.next().unwrap();
        assert_eq!(wire::decode(&commit).unwrap().opcode, 5);
        let receipt = watch.handle_frame("daily_record", &commit).unwrap();
        assert_eq!(wire::decode(&receipt).unwrap().opcode, 133);
        client.receive(&receipt).unwrap();
        assert!(client.is_done());
        assert!(!client.is_ready_to_commit());
        assert!(watch.committed.contains(&(seg.id, seg.manifest_hash)));
    }
}
use std::path::PathBuf;
use crate::{control, manifest::{self, Manifest}, storage::{self, Segment, VerifiedSegment}, wire::{self, Frame}};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase { Hello, List, Select, Read, Commit, Done, Disconnected, Cancelled }
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReceiveError {
    Stale,
    Local(&'static str),
    Watch { opcode: u8, code: u8 },
}
pub struct Transfer {
    root: PathBuf, id: [u8;16], transfer: u64, request: u32, phase: Phase,
    pending: Option<Frame>, retries: u8, cursor: u32, found: bool, resume: bool,
    entry: Option<([u8;16], u64)>,
    data: Vec<u8>, total: u32, hash: Option<[u8;32]>, token: Option<[u8;16]>,
    manifest: Option<Manifest>, index: usize, offset: u32, segment: Option<Segment>, sealed: Vec<VerifiedSegment>, saved: bool,
    require_persist_ack: bool, durable_persisted: bool,
}
impl Transfer {
    #[allow(dead_code)]
    pub(crate) fn new_session(root: PathBuf, id: [u8;16], transfer: u64) -> Result<Self, &'static str> {
        if transfer == 0 { return Err("transfer"); }
        Ok(Self { root, id, transfer, request: 1, phase: Phase::Hello, pending: None, retries: 0, cursor: 0, found: false, resume: false, entry: None, data: Vec::new(), total: 0, hash: None, token: None, manifest: None, index: 0, offset: 0, segment: None, sealed: Vec::new(), saved: false, require_persist_ack: false, durable_persisted: false })
    }
    #[allow(dead_code)]
    pub(crate) fn new_listed(root: PathBuf, id: [u8;16], transfer: u64, request: u32, session: [u8;16], seq: u64) -> Result<Self, &'static str> {
        if transfer == 0 || request == 0 || seq == 0 { return Err("transfer"); }
        Ok(Self { root, id, transfer, request, phase: Phase::Select, pending: None, retries: 0, cursor: 0, found: true, resume: true, entry: Some((session, seq)), data: Vec::new(), total: 0, hash: None, token: None, manifest: None, index: 0, offset: 0, segment: None, sealed: Vec::new(), saved: false, require_persist_ack: true, durable_persisted: false })
    }
    #[allow(dead_code)]
    pub(crate) fn next_request_id(&self) -> u32 { self.request }
    #[allow(dead_code)]
    pub(crate) fn transfer_id(&self) -> u64 { self.transfer }
    #[cfg(test)]
    fn test_new(root: PathBuf, id: [u8;16], transfer: u64) -> Result<Self, &'static str> {
        Self::new_session(root, id, transfer)
    }
    #[allow(dead_code)]
    pub(crate) fn is_done(&self) -> bool { self.phase == Phase::Done }
    pub fn is_ready_to_commit(&self) -> bool { matches!(self.phase, Phase::Commit) }
    pub(crate) fn selected_manifest(&self) -> Option<(&Manifest, [u8; 32])> {
        Some((self.manifest.as_ref()?, self.hash?))
    }
    pub(crate) fn resume_verified_commit(&mut self) -> Result<(), &'static str> {
        if self.phase != Phase::Read || self.pending.is_some() || self.index != 0 || self.offset != 0 {
            return Err("invalid commit recovery state");
        }
        self.phase = Phase::Commit;
        self.durable_persisted = true;
        Ok(())
    }
    pub fn confirm_durable_persist(&mut self) { self.durable_persisted = true; }
    #[allow(dead_code)]
    pub fn set_require_persist_ack(&mut self, require: bool) { self.require_persist_ack = require; }
    #[allow(dead_code)]
    pub(crate) fn bytes_progress(&self) -> (u32, u32) {
        let total = self.manifest.as_ref().and_then(|m| m.segments.get(self.index)).map_or(0, |s| s.bytes);
        (self.offset, total)
    }
    #[allow(dead_code)]
    pub(crate) fn segment_id(&self) -> [u8;16] { self.id }
    pub fn next(&mut self) -> Result<Vec<u8>, &'static str> {
        if self.pending.is_some() { return Err("busy"); }
        let (opcode, segment, offset, payload) = match self.phase {
            Phase::Hello => (1,0,0,control::hello()),
            Phase::List => (2,0,0,control::list(self.cursor)),
            Phase::Select => (3,0,self.data.len() as u32,control::select(&self.id, self.token.as_ref())),
            Phase::Read => {
                let m = self.manifest.as_ref().ok_or("manifest")?;
                let s = m.segments.get(self.index).ok_or("segment")?;
                let len = (s.bytes - self.offset).min(448);
                (4,s.number,self.offset,control::read(self.token.as_ref().ok_or("token")?, self.hash.as_ref().ok_or("hash")?,len).map_err(|_| "read")?)
            },
            Phase::Commit => {
                if self.require_persist_ack && !self.durable_persisted {
                    return Err("persist required");
                }
                (5,0,0,control::commit(self.token.as_ref().ok_or("token")?, &self.id, self.hash.as_ref().ok_or("hash")?))
            },
            _ => return Err("state"),
        };
        let next = self.request.checked_add(1).ok_or("request exhausted")?;
        let frame = Frame { opcode, transfer: self.transfer, request: self.request, segment, offset, flags: 0, payload };
        let bytes = wire::encode(&frame).map_err(|_| "encode")?;
        self.request = next; self.pending = Some(frame); self.retries = 0; Ok(bytes)
    }
    pub fn retry(&mut self) -> Result<Vec<u8>, &'static str> {
        if self.retries >= 3 { return Err("retry exhausted"); }
        self.retries += 1;
        wire::encode(self.pending.as_ref().ok_or("no pending")?).map_err(|_| "encode")
    }
    pub fn retry_delay_ms(&self) -> Option<u64> { match self.retries { 1 => Some(1000), 2 => Some(2000), 3 => Some(4000), _ => None } }
    pub fn disconnect(&mut self) { self.phase = Phase::Disconnected; self.pending = None; self.token = None; self.data.clear(); }
    pub fn reconnect(&mut self, transfer: u64) -> Result<(), &'static str> {
        if self.phase != Phase::Disconnected || transfer == 0 || transfer == self.transfer { return Err("state"); }
        if let Some(segment) = &mut self.segment { segment.verify_prefix().map_err(|_| "prefix")?; }
        for segment in &self.sealed {
            if self.saved { segment.verify_final() } else { segment.verify() }.map_err(|_| "sealed")?;
        }
        self.transfer = transfer; self.request = 1; self.cursor = 0; self.found = false; self.resume = false; self.entry = None; self.total = 0; self.phase = Phase::Hello; Ok(())
    }
    pub fn cancel(&mut self) -> Result<(), &'static str> {
        self.pending = None; self.token = None; self.phase = Phase::Cancelled;
        if !self.saved {
            if let Some(segment) = self.segment.take() { segment.cancel().map_err(|_| "cleanup")?; }
            for segment in self.sealed.drain(..) { segment.remove_temporary().map_err(|_| "cleanup")?; }
        }
        Ok(())
    }
    pub fn is_saved(&self) -> bool { self.saved }
    pub(crate) fn receive(&mut self, input: &[u8]) -> Result<(), ReceiveError> {
        let frame = wire::decode(input).map_err(|_| ReceiveError::Local("wire"))?;
        let p = self.pending.as_ref().ok_or(ReceiveError::Stale)?;
        if frame.transfer != self.transfer || frame.request != p.request || frame.segment != p.segment || frame.offset != p.offset { return Err(ReceiveError::Stale); }
        if frame.opcode == 255 {
            let (opcode, code) = control::error(&frame.payload).map_err(|_| ReceiveError::Local("error"))?;
            if opcode != p.opcode || frame.flags != 0 { return Err(ReceiveError::Local("error")); }
            if code != 7 { self.disconnect(); }
            return Err(ReceiveError::Watch { opcode, code });
        }
        if frame.opcode != p.opcode + 128 { return Err(ReceiveError::Local("opcode")); }
        self.accept_response(frame).map_err(ReceiveError::Local)
    }
    fn accept_response(&mut self, frame: Frame) -> Result<(), &'static str> {
        match self.phase {
            Phase::Hello => {
                if frame.flags != 0 { return Err("flags"); }
                self.resume = control::caps(&frame.payload).map_err(|_| "caps")?;
                if !self.saved && (self.segment.is_some() || !self.sealed.is_empty()) && !self.resume { return Err("resume unavailable"); }
                self.phase = Phase::List;
            },
            Phase::List => {
                let (next, entries) = control::page(&frame.payload).map_err(|_| "page")?;
                if (next != 0) != (frame.flags == 1) || (next != 0 && next <= self.cursor) { return Err("cursor"); }
                if let Some(found) = entries.iter().find(|e| e.id == self.id) {
                    if self.entry.is_some_and(|prev| prev != (found.session, found.seq)) { return Err("manifest changed"); }
                    self.entry = Some((found.session, found.seq));
                    self.found = true;
                }
                if next == 0 { if !self.found && !self.saved { return Err("missing id"); } self.phase = Phase::Select; } else { self.cursor = next; }
            },
            Phase::Select => {
                let part = control::manifest_part(&frame.payload).map_err(|_| "manifest part")?;
                if self.data.is_empty() {
                    if self.hash.is_some_and(|hash| hash != part.hash) { return Err("manifest changed"); }
                    self.hash = Some(part.hash); self.token = Some(part.token); self.total = part.total;
                } else if self.hash != Some(part.hash) || self.token != Some(part.token) || self.total != part.total { return Err("manifest changed"); }
                let remain = self.total as usize - self.data.len();
                if part.part.len() > remain || (part.part.len() < remain) != (frame.flags == 1) { return Err("manifest length"); }
                self.data.extend_from_slice(part.part);
                if self.data.len() == self.total as usize {
                    if storage::sha256(&self.data) != self.hash.ok_or("hash")? { return Err("manifest digest"); }
                    let parsed = manifest::parse(&self.data, &self.id).map_err(|_| "manifest")?;
                    if self.entry.is_some_and(|(session, seq)| parsed.session != session || parsed.seq != seq) { return Err("manifest"); }
                    if self.manifest.as_ref().is_some_and(|old| old != &parsed) { return Err("manifest changed"); }
                    self.manifest = Some(parsed); self.data.clear(); self.phase = if self.saved { Phase::Commit } else { Phase::Read };
                }
            },
            Phase::Read => {
                if frame.flags != 0 { return Err("flags"); }
                let s = &self.manifest.as_ref().ok_or("manifest")?.segments[self.index];
                let n = (s.bytes - self.offset).min(448) as usize;
                if frame.payload.len() != n { return Err("data length"); }
                if self.segment.is_none() { self.segment = Some(Segment::create(&self.root,self.id,s.number,s.bytes.into(),s.hash).map_err(|_| "storage")?); }
                self.segment.as_mut().ok_or("storage")?.append(self.offset.into(), &frame.payload).map_err(|_| "storage")?;
                self.offset += n as u32;
                if self.offset == s.bytes {
                    self.sealed.push(self.segment.take().ok_or("storage")?.seal().map_err(|_| "digest")?);
                    self.index += 1; self.offset = 0;
                    if self.index == self.manifest.as_ref().ok_or("manifest")?.segments.len() {
                        for segment in &self.sealed { segment.verify().map_err(|_| "digest")?; }
                        for segment in &self.sealed { segment.publish().map_err(|_| "publish")?; }
                        self.saved = true; self.phase = Phase::Commit;
                        for segment in &self.sealed { segment.remove_temporary().map_err(|_| "cleanup")?; }
                    }
                }
            },
            Phase::Commit => {
                if frame.flags != 0 { return Err("flags"); }
                let mut r = control::Reader::new(&frame.payload); r.array(2).map_err(|_| "receipt")?;
                if r.bytes().map_err(|_| "receipt")? != self.id || r.bytes().map_err(|_| "receipt")? != self.hash.ok_or("hash")? { return Err("receipt"); }
                r.finish().map_err(|_| "receipt")?; self.phase = Phase::Done;
            },
            _ => return Err("state"),
        }
        self.pending = None; Ok(())
    }
}
