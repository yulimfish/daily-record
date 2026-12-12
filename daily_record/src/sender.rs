//! The platform must supply authenticated, generation-bound authorization and
//! immutable sealed storage; the current device backend always denies access. An
//! adapter must call `can_send` immediately before *every* physical send,
//! discard queued bytes on revoke/disconnect, and call `revoke` there.
use crate::consent::{Consent, Identity};
use crate::protocol::{decode, decode_response, encode_flags};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: [u8; 16],
    pub session: [u8; 16],
    pub seq: u64,
    pub start_ms: u64,
    pub duration_ms: u64,
    pub bytes: u64,
    pub interrupted: bool,
}
const EMPTY: Entry = Entry {
    id: [0; 16],
    session: [0; 16],
    seq: 0,
    start_ms: 0,
    duration_ms: 0,
    bytes: 0,
    interrupted: false,
};
pub enum Approval<T> {
    Pending,
    Denied,
    Granted(T),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManifestGap {
    pub first_frame: u64,
    pub missing_frames: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManifestSegment {
    pub first_frame: u64,
    pub frames: u64,
    pub format: u32,
    pub sample_rate_hz: u32,
    pub channels: u32,
    pub bytes: u32,
    pub sha256: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SegmentManifest<'a> {
    pub id: [u8; 16],
    pub session: [u8; 16],
    pub seq: u64,
    pub start_ms: u64,
    pub reason: u8,
    pub gaps: &'a [ManifestGap],
    pub segment: ManifestSegment,
}

/// Encode a canonical RFC 8949 deterministic CBOR per-segment manifest:
/// `[1, id, session, seq, startMs, reason, frames, gaps, [[1, first_frame, frames, format, rate, channels, bytes, sha256]]]`.
pub fn encode_manifest(m: &SegmentManifest<'_>, out: &mut [u8]) -> Result<usize, u8> {
    if m.seq == 0
        || m.reason > 4
        || m.segment.frames == 0
        || m.segment.format != 1
        || m.segment.sample_rate_hz == 0
        || m.segment.channels == 0
        || m.segment.bytes == 0
    {
        return Err(10);
    }
    let mut end = 0u64;
    for (i, g) in m.gaps.iter().enumerate() {
        if g.first_frame < end {
            return Err(10);
        }
        match g.missing_frames {
            Some(0) => return Err(10),
            Some(n) => {
                end = g.first_frame.checked_add(n).ok_or(10)?;
            }
            None => {
                if i + 1 != m.gaps.len() {
                    return Err(10);
                }
                end = g.first_frame;
            }
        }
    }
    let mut w = Writer { out, pos: 0 };
    w.raw(&[0x89])?;
    w.uint(1)?;
    w.bytes(&m.id)?;
    w.bytes(&m.session)?;
    w.uint(m.seq)?;
    w.uint(m.start_ms)?;
    w.uint(m.reason as u64)?;
    w.uint(m.segment.frames)?;
    w.array(m.gaps.len())?;
    for g in m.gaps {
        w.raw(&[0x82])?;
        w.uint(g.first_frame)?;
        w.opt_uint(g.missing_frames)?;
    }
    w.raw(&[0x81, 0x88])?;
    w.uint(1)?;
    w.uint(m.segment.first_frame)?;
    w.uint(m.segment.frames)?;
    w.uint(m.segment.format as u64)?;
    w.uint(m.segment.sample_rate_hz as u64)?;
    w.uint(m.segment.channels as u64)?;
    w.uint(m.segment.bytes as u64)?;
    w.bytes(&m.segment.sha256)?;
    Ok(w.pos)
}

/// All operations refer to sealed objects only. `approve_list` must freeze a
/// snapshot until the next call or disconnect; pages are oldest-first, with a
/// stable tie-breaker. A manifest is a fixed snapshot of a sealed segment, never
/// an implicitly growing recording. Segment calls must reject any segment not
/// in the exact `(id, manifest hash)` snapshot and return 5 if it changes. Tokens
/// must be cryptographically unpredictable, unique across grants and approved
/// by a local user. `generation` must change on disconnect, rebind, identity,
/// routing or encryption changes. `verified` must cover all those guarantees.
pub trait Backend {
    fn verified(&self) -> bool;
    fn generation(&self) -> u64;
    fn now_ms(&self) -> u64;
    fn peer_identity(&self) -> Option<Identity>;
    /// Nonblocking polling: the same `(transfer, request)` must reuse one prompt.
    fn approve_list(&mut self, transfer: u64, request: u32) -> Approval<()>;
    fn approve_select(&mut self, transfer: u64, request: u32, id: &[u8; 16]) -> Approval<[u8; 16]>;
    /// Issue an unpredictable one-time task token when authorized by continuous session consent.
    fn issue_token(&mut self, transfer: u64, request: u32, id: &[u8; 16]) -> Result<[u8; 16], u8>;
    /// Invalidate the prompt and discard any later answer for this request.
    fn cancel_approval(&mut self, transfer: u64, request: u32);
    fn list(&mut self, cursor: u32, out: &mut [Entry; 4]) -> Result<(usize, u32), u8>;
    fn snapshot_contains(&mut self, id: &[u8; 16]) -> Result<bool, u8>;
    fn object_scope(&mut self, id: &[u8; 16]) -> Result<([u8; 16], u64), u8>;
    fn manifest_info(&mut self, id: &[u8; 16]) -> Result<([u8; 32], u32), u8>;
    fn manifest_read(&mut self, id: &[u8; 16], hash: &[u8; 32], offset: u32, out: &mut [u8]) -> Result<usize, u8>;
    fn segment_len(&mut self, id: &[u8; 16], hash: &[u8; 32], segment: u32) -> Result<u32, u8>;
    fn read_sealed(&mut self, id: &[u8; 16], hash: &[u8; 32], segment: u32, offset: u32, out: &mut [u8]) -> Result<usize, u8>;
    /// Durably record receipt of a verified COMMIT; must be idempotent and never delete source files.
    fn commit(&mut self, id: &[u8; 16], hash: &[u8; 32]) -> Result<(), u8>;
    /// Current capture buffer `(used, capacity)` bytes for READ backpressure (`>= 75%` pause, `< 25%` resume).
    fn capture_buffer_usage(&self) -> (u32, u32);
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}
impl<'a> Reader<'a> {
    fn byte(&mut self) -> Result<u8, u8> {
        let x = *self.data.get(self.pos).ok_or(10)?;
        self.pos += 1;
        Ok(x)
    }
    fn uint(&mut self) -> Result<u64, u8> {
        let b = self.byte()?;
        if b >> 5 != 0 {
            return Err(10);
        }
        let a = b & 31;
        let n = match a {
            0..=23 => return Ok(a as u64),
            24 => 1,
            25 => 2,
            26 => 4,
            27 => 8,
            _ => return Err(10),
        };
        let mut v = 0u64;
        for _ in 0..n {
            v = (v << 8) | u64::from(self.byte()?);
        }
        if v < match n {
            1 => 24,
            2 => 256,
            4 => 65536,
            _ => 4294967296,
        } {
            return Err(10);
        }
        Ok(v)
    }
    fn array(&mut self, n: u8) -> Result<(), u8> {
        if self.byte()? == 0x80 + n {
            Ok(())
        } else {
            Err(10)
        }
    }
    fn fixed<const N: usize>(&mut self) -> Result<[u8; N], u8> {
        if N < 24 {
            if self.byte()? != 0x40 + N as u8 {
                return Err(10);
            }
        } else if self.byte()? != 0x58 || self.byte()? as usize != N {
            return Err(10);
        }
        let end = self.pos.checked_add(N).ok_or(10)?;
        let mut out = [0; N];
        out.copy_from_slice(self.data.get(self.pos..end).ok_or(10)?);
        self.pos = end;
        Ok(out)
    }
    fn end(&self) -> Result<(), u8> {
        if self.pos == self.data.len() {
            Ok(())
        } else {
            Err(10)
        }
    }
}

struct Writer<'a> {
    out: &'a mut [u8],
    pos: usize,
}
impl Writer<'_> {
    fn raw(&mut self, data: &[u8]) -> Result<(), u8> {
        let end = self.pos.checked_add(data.len()).ok_or(8)?;
        self.out.get_mut(self.pos..end).ok_or(8)?.copy_from_slice(data);
        self.pos = end;
        Ok(())
    }
    fn uint(&mut self, v: u64) -> Result<(), u8> {
        if v < 24 {
            self.raw(&[v as u8])
        } else if v <= 255 {
            self.raw(&[24, v as u8])
        } else if v <= 65535 {
            self.raw(&[25, (v >> 8) as u8, v as u8])
        } else if v <= u32::MAX as u64 {
            self.raw(&[26])?;
            self.raw(&(v as u32).to_be_bytes())
        } else {
            self.raw(&[27])?;
            self.raw(&v.to_be_bytes())
        }
    }
    fn opt_uint(&mut self, v: Option<u64>) -> Result<(), u8> {
        match v {
            Some(n) => self.uint(n),
            None => self.raw(&[0xf6]),
        }
    }
    fn array(&mut self, len: usize) -> Result<(), u8> {
        if len < 24 {
            self.raw(&[0x80 + len as u8])
        } else if len <= 255 {
            self.raw(&[0x98, len as u8])
        } else if len <= 65535 {
            self.raw(&[0x99, (len >> 8) as u8, len as u8])
        } else {
            Err(8)
        }
    }
    fn bytes(&mut self, b: &[u8]) -> Result<(), u8> {
        let n = b.len();
        if n < 24 {
            self.raw(&[0x40 + n as u8])?;
        } else if n <= 255 {
            self.raw(&[0x58, n as u8])?;
        } else if n <= 65535 {
            self.raw(&[0x59, (n >> 8) as u8, n as u8])?;
        } else {
            return Err(8);
        }
        self.raw(b)
    }
}

pub struct Sender {
    generation: Option<u64>,
    transfer: u64,
    retired: u64,
    last: u32,
    listed: bool,
    closed: bool,
    id: [u8; 16],
    session: [u8; 16],
    seq: u64,
    token: [u8; 16],
    hash: [u8; 32],
    total: u32,
    manifest_next: u32,
    granted: bool,
    continuous: bool,
    touched: u64,
    pending: bool,
    pending_since: u64,
    consent: Consent,
    backpressure_paused: bool,
    prior_request: [u8; 480],
    prior_request_len: usize,
    prior_response: [u8; 480],
    prior_response_len: usize,
}

impl Sender {
    pub const fn new() -> Self {
        Self {
            generation: None,
            transfer: 0,
            retired: 0,
            last: 0,
            listed: false,
            closed: false,
            id: [0; 16],
            session: [0; 16],
            seq: 0,
            token: [0; 16],
            hash: [0; 32],
            total: 0,
            manifest_next: 0,
            granted: false,
            continuous: false,
            touched: 0,
            pending: false,
            pending_since: 0,
            consent: Consent::new(),
            backpressure_paused: false,
            prior_request: [0; 480],
            prior_request_len: 0,
            prior_response: [0; 480],
            prior_response_len: 0,
        }
    }

    pub fn allow_session(&mut self, session: [u8; 16], identity: Identity) {
        self.consent.allow_session(session, identity);
    }

    pub fn stop_session(&mut self, last_seq: u64) {
        self.consent.stop(last_seq);
    }

    pub fn revoke_consent<B: Backend>(&mut self, b: &mut B) {
        self.cancel_pending(b);
        self.consent.revoke();
        self.granted = false;
        self.continuous = false;
        self.listed = false;
        if self.transfer != 0 {
            self.closed = true;
        }
    }

    pub fn consent_allows(&mut self, session: [u8; 16], seq: u64, identity: Option<Identity>) -> bool {
        self.consent.allows(session, seq, identity)
    }

    pub fn is_backpressured(&self) -> bool {
        self.backpressure_paused
    }

    fn disconnect(&mut self) {
        let retired = if self.transfer != 0 { self.transfer } else { self.retired };
        let consent = self.consent;
        let backpressure_paused = self.backpressure_paused;
        *self = Self::new();
        self.retired = retired;
        self.consent = consent;
        self.backpressure_paused = backpressure_paused;
    }

    /// Clear unverified connection state while preserving continuous session consent
    /// across temporary attestation unavailability (`identity == None`).
    pub fn reset_unverified<B: Backend>(&mut self, b: &mut B) {
        self.cancel_pending(b);
        let consent = self.consent;
        let backpressure_paused = self.backpressure_paused;
        *self = Self::new();
        self.consent = consent;
        self.backpressure_paused = backpressure_paused;
    }

    fn cancel_pending<B: Backend>(&mut self, b: &mut B) {
        if self.pending {
            b.cancel_approval(self.transfer, self.last);
            self.pending = false;
        }
    }

    /// Use on transport disconnect or explicit connection revocation.
    pub fn revoke<B: Backend>(&mut self, b: &mut B) {
        self.cancel_pending(b);
        self.disconnect();
    }

    fn update_backpressure<B: Backend>(&mut self, b: &B) -> bool {
        let (used, cap) = b.capture_buffer_usage();
        if cap == 0 {
            self.backpressure_paused = used > 0;
        } else if u64::from(used).saturating_mul(4) >= u64::from(cap).saturating_mul(3) {
            self.backpressure_paused = true;
        } else if u64::from(used).saturating_mul(4) < u64::from(cap) {
            self.backpressure_paused = false;
        }
        self.backpressure_paused
    }

    /// Revalidate the exact queued response immediately before sending it.
    pub fn can_send<B: Backend>(&mut self, b: &mut B, frame: &[u8]) -> bool {
        if self.generation != Some(b.generation()) {
            self.revoke(b);
            return false;
        }
        let Some(decoded) = decode_response(frame) else {
            return false;
        };
        if decoded.op == 255
            && decoded.payload.len() == 3
            && decoded.payload[0] == 0x82
            && (1..=6).contains(&decoded.payload[1])
            && (1..=10).contains(&decoded.payload[2])
        {
            return true;
        }
        if frame.len() != self.prior_response_len || frame != &self.prior_response[..self.prior_response_len] {
            return false;
        }
        if !b.verified() && !matches!(frame[3], 129 | 255) {
            self.cancel_pending(b);
            self.granted = false;
            self.listed = false;
            self.closed = true;
            return false;
        }
        match frame[3] {
            129 | 255 => true,
            134 => b.verified(),
            130 => {
                b.verified()
                    && self.listed
                    && !self.closed
                    && (!self.consent.is_active() || self.consent.matches_peer(b.peer_identity()))
            }
            131..=133 => {
                if !b.verified()
                    || self.closed
                    || !self.granted
                    || b.now_ms() < self.touched
                    || b.now_ms() - self.touched >= 60_000
                {
                    return false;
                }
                if self.continuous && !self.consent.allows(self.session, self.seq, b.peer_identity()) {
                    self.granted = false;
                    return false;
                }
                self.unchanged(b).is_ok()
            }
            _ => false,
        }
    }

    fn valid_check<B: Backend>(&mut self, b: &B, token: &[u8; 16]) -> Result<(), u8> {
        if !self.granted || &self.token != token {
            return Err(4);
        }
        if self.continuous {
            let peer = b.peer_identity();
            if peer.is_none() {
                return Err(2);
            }
            if !self.consent.allows(self.session, self.seq, peer) {
                self.granted = false;
                return Err(4);
            }
        }
        let now = b.now_ms();
        if now < self.touched || now - self.touched >= 60_000 {
            self.granted = false;
            return Err(4);
        }
        Ok(())
    }

    fn valid<B: Backend>(&mut self, b: &B, token: &[u8; 16]) -> Result<(), u8> {
        self.valid_check(b, token)?;
        self.touched = b.now_ms();
        Ok(())
    }

    fn unchanged<B: Backend>(&mut self, b: &mut B) -> Result<(), u8> {
        let (hash, total) = b.manifest_info(&self.id)?;
        if hash != self.hash || total != self.total {
            self.granted = false;
            return Err(5);
        }
        Ok(())
    }

    pub fn handle<B: Backend>(&mut self, b: &mut B, input: &[u8], out: &mut [u8]) -> Option<usize> {
        if out.len() < 480 {
            return None;
        }
        let r = decode(input)?;
        if self.generation != Some(b.generation()) {
            self.revoke(b);
            self.generation = Some(b.generation());
        }
        if b.verified() {
            self.update_backpressure(b);
        }
        if r.op == 1 && r.segment == 0 && r.offset == 0 && r.payload == [0x83, 1, 0x19, 1, 0xc0, 1] && self.transfer == 0 {
            if r.transfer == self.retired {
                return None;
            }
            self.transfer = r.transfer;
        }
        if self.transfer == 0 {
            return self.error(&r, if b.verified() { 10 } else { 2 }, out);
        }
        if self.transfer != 0 && r.transfer != self.transfer {
            return None;
        }
        if r.request < self.last {
            return None;
        }
        if self.pending && r.request > self.last && r.op != 6 {
            if self.closed {
                return self.error(&r, 9, out);
            }
            return self.error(&r, 7, out);
        }
        let is_busy_read_replay = self.prior_response_len == 35
            && self.prior_response[3] == 255
            && self.prior_response[32..35] == [0x82, 4, 7];
        let is_pending_busy_replay = self.prior_response_len == 35
            && self.prior_response[3] == 255
            && (self.prior_response[32..35] == [0x82, 2, 7] || self.prior_response[32..35] == [0x82, 3, 7]);
        if r.request == self.last && self.last != 0 {
            if self.prior_request_len == input.len() && self.prior_request[..input.len()] == *input {
                if r.op != 1 && !b.verified() {
                    self.cancel_pending(b);
                    self.granted = false;
                    self.listed = false;
                    self.closed = true;
                    return self.error(&r, 2, out);
                }
                if self.closed && r.op != 6 && is_pending_busy_replay {
                    return self.error(&r, 9, out);
                }
                if self.pending {
                    if b.now_ms() < self.pending_since || b.now_ms() - self.pending_since >= 30_000 {
                        self.cancel_pending(b);
                        let n = self.error(&r, 3, out)?;
                        self.prior_response[..n].copy_from_slice(&out[..n]);
                        self.prior_response_len = n;
                        return Some(n);
                    }
                    // Poll the same pending prompt without replaying the busy response.
                } else if is_busy_read_replay {
                    // Re-evaluate READ when backpressure may have drained below 25%.
                } else {
                    if matches!(self.prior_response[3], 131..=133) {
                        if !self.granted || b.now_ms() < self.touched || b.now_ms() - self.touched >= 60_000 {
                            self.granted = false;
                            return self.error(&r, 4, out);
                        }
                        if self.continuous && !self.consent.allows(self.session, self.seq, b.peer_identity()) {
                            self.granted = false;
                            return self.error(&r, 4, out);
                        }
                        if let Err(e) = self.unchanged(b) {
                            return self.error(&r, e, out);
                        }
                    }
                    if self.prior_response[3] == 130
                        && (!self.listed
                            || (self.consent.is_active() && !self.consent.matches_peer(b.peer_identity())))
                    {
                        return self.error(&r, 5, out);
                    }
                    out[..self.prior_response_len].copy_from_slice(&self.prior_response[..self.prior_response_len]);
                    return Some(self.prior_response_len);
                }
            } else {
                return self.error(&r, 10, out);
            }
        }
        if !b.verified() && r.op != 1 {
            self.cancel_pending(b);
            self.granted = false;
            self.listed = false;
            if self.transfer != 0 {
                self.closed = true;
            }
            return self.error(&r, 2, out);
        }
        if r.op == 6 {
            self.cancel_pending(b);
        }
        let mut payload = [0u8; 448];
        let result = self.process(b, &r, &mut payload);
        if matches!(result, Err(7)) && matches!(r.op, 2 | 3) {
            if !self.pending {
                self.pending = true;
                self.pending_since = b.now_ms();
            }
        } else {
            self.pending = false;
        }
        let (op, flags, len) = match result {
            Ok(v) => v,
            Err(e) => {
                payload[..3].copy_from_slice(&[0x82, r.op, e]);
                (255, 0, 3)
            }
        };
        let n = encode_flags(op, r.transfer, r.request, r.segment, r.offset, flags, &payload[..len], out)?;
        self.last = r.request;
        self.prior_request[..input.len()].copy_from_slice(input);
        self.prior_request_len = input.len();
        self.prior_response[..n].copy_from_slice(&out[..n]);
        self.prior_response_len = n;
        Some(n)
    }

    fn error(&self, r: &crate::protocol::Request<'_>, code: u8, out: &mut [u8]) -> Option<usize> {
        encode_flags(255, r.transfer, r.request, r.segment, r.offset, 0, &[0x82, r.op, code], out)
    }

    fn process<B: Backend>(&mut self, b: &mut B, r: &crate::protocol::Request<'_>, out: &mut [u8; 448]) -> Result<(u8, u16, usize), u8> {
        if r.op == 1 {
            if r.segment != 0 || r.offset != 0 || r.payload != [0x83, 1, 0x19, 1, 0xc0, 1] {
                return Err(10);
            }
            out[..7].copy_from_slice(&[0x84, 1, 0x19, 1, 0xc0, 1, if b.verified() { 0xf5 } else { 0xf4 }]);
            return Ok((129, 0, 7));
        }
        if self.transfer == 0 {
            return Err(10);
        }
        if self.closed && r.op != 6 {
            return Err(9);
        }
        let mut p = Reader { data: r.payload, pos: 0 };
        match r.op {
            2 => {
                if r.segment != 0 || r.offset != 0 {
                    return Err(10);
                }
                p.array(1)?;
                let cursor = u32::try_from(p.uint()?).map_err(|_| 10)?;
                p.end()?;
                let consent_active = self.consent.is_active();
                let peer = if consent_active {
                    let id = b.peer_identity();
                    if id.is_none() {
                        return Err(2);
                    }
                    if !self.consent.matches_peer(id) {
                        self.listed = false;
                        self.granted = false;
                        return Err(3);
                    }
                    id
                } else {
                    None
                };
                if cursor == 0 {
                    if !consent_active {
                        match b.approve_list(r.transfer, r.request) {
                            Approval::Pending => return Err(7),
                            Approval::Denied => return Err(3),
                            Approval::Granted(()) => {}
                        }
                    }
                    self.listed = true;
                    self.granted = false;
                }
                if !self.listed {
                    return Err(5);
                }
                let mut cur = cursor;
                let mut kept = [EMPTY; 4];
                let mut kept_len = 0usize;
                let mut next = 0u32;
                for _ in 0..1024 {
                    let mut entries = [EMPTY; 4];
                    let (count, page_next) = b.list(cur, &mut entries)?;
                    if count > 4
                        || (page_next != 0
                            && (count == 0
                                || page_next != cur.checked_add(count as u32).ok_or(5)?))
                    {
                        return Err(5);
                    }
                    kept_len = 0;
                    for e in &entries[..count] {
                        if e.seq == 0 {
                            return Err(5);
                        }
                        if !consent_active || self.consent.allows(e.session, e.seq, peer) {
                            kept[kept_len] = *e;
                            kept_len += 1;
                        }
                    }
                    next = page_next;
                    if kept_len > 0 || next == 0 {
                        break;
                    }
                    cur = next;
                }
                if kept_len == 0 && next != 0 {
                    return Err(5);
                }
                let mut w = Writer { out, pos: 0 };
                w.raw(&[0x82])?;
                w.uint(next as u64)?;
                w.raw(&[0x80 + kept_len as u8])?;
                for e in &kept[..kept_len] {
                    w.raw(&[0x87])?;
                    w.bytes(&e.id)?;
                    w.bytes(&e.session)?;
                    w.uint(e.seq)?;
                    w.uint(e.start_ms)?;
                    w.uint(e.duration_ms)?;
                    w.uint(e.bytes)?;
                    w.raw(&[if e.interrupted { 0xf5 } else { 0xf4 }])?;
                }
                Ok((130, u16::from(next != 0), w.pos))
            }
            3 => {
                if r.segment != 0 {
                    return Err(10);
                }
                p.array(2)?;
                let id = p.fixed::<16>()?;
                let token = if p.data.get(p.pos) == Some(&0xf6) {
                    p.pos += 1;
                    None
                } else {
                    Some(p.fixed::<16>()?)
                };
                p.end()?;
                if !self.listed {
                    return Err(5);
                }
                if let Some(t) = token {
                    self.valid(b, &t)?;
                    if id != self.id {
                        return Err(4);
                    }
                    self.unchanged(b)?;
                } else {
                    if r.offset != 0 {
                        return Err(6);
                    }
                    if !b.snapshot_contains(&id)? {
                        return Err(5);
                    }
                    let (hash, total) = b.manifest_info(&id)?;
                    if total == 0 || total > 1_048_576 {
                        return Err(8);
                    }
                    let (session, seq) = b.object_scope(&id)?;
                    if seq == 0 {
                        return Err(5);
                    }
                    let (t, continuous) = if self.consent.is_active() {
                        let peer = b.peer_identity();
                        if peer.is_none() {
                            return Err(2);
                        }
                        if !self.consent.matches_peer(peer) {
                            self.listed = false;
                            self.granted = false;
                            return Err(3);
                        }
                        if self.consent.allows(session, seq, peer) {
                            (b.issue_token(r.transfer, r.request, &id)?, true)
                        } else {
                            match b.approve_select(r.transfer, r.request, &id) {
                                Approval::Pending => return Err(7),
                                Approval::Denied => return Err(3),
                                Approval::Granted(t) => (t, false),
                            }
                        }
                    } else {
                        match b.approve_select(r.transfer, r.request, &id) {
                            Approval::Pending => return Err(7),
                            Approval::Denied => return Err(3),
                            Approval::Granted(t) => (t, false),
                        }
                    };
                    self.id = id;
                    self.session = session;
                    self.seq = seq;
                    self.token = t;
                    self.hash = hash;
                    self.total = total;
                    self.manifest_next = 0;
                    self.granted = true;
                    self.continuous = continuous;
                    self.touched = b.now_ms();
                }
                if r.offset != self.manifest_next || r.offset >= self.total {
                    return Err(6);
                }
                let n = core::cmp::min(384, (self.total - r.offset) as usize);
                let mut part = [0u8; 384];
                if b.manifest_read(&self.id, &self.hash, r.offset, &mut part[..n])? != n {
                    return Err(8);
                }
                let mut w = Writer { out, pos: 0 };
                w.raw(&[0x84])?;
                w.bytes(&self.token)?;
                w.bytes(&self.hash)?;
                w.uint(self.total as u64)?;
                w.bytes(&part[..n])?;
                self.manifest_next += n as u32;
                Ok((131, u16::from(self.manifest_next < self.total), w.pos))
            }
            4 => {
                p.array(3)?;
                let token = p.fixed::<16>()?;
                let hash = p.fixed::<32>()?;
                let n = usize::try_from(p.uint()?).map_err(|_| 10)?;
                p.end()?;
                self.valid_check(b, &token)?;
                if hash != self.hash {
                    return Err(5);
                }
                self.unchanged(b)?;
                if self.manifest_next != self.total {
                    return Err(10);
                }
                if r.segment != 1 || n == 0 || n > 448 {
                    return Err(6);
                }
                let len = b.segment_len(&self.id, &self.hash, r.segment)?;
                if r.offset > len || n as u32 > len - r.offset {
                    return Err(6);
                }
                if self.update_backpressure(b) {
                    return Err(7);
                }
                self.touched = b.now_ms();
                if b.read_sealed(&self.id, &self.hash, r.segment, r.offset, &mut out[..n])? != n {
                    return Err(8);
                }
                Ok((132, 0, n))
            }
            5 => {
                if r.segment != 0 || r.offset != 0 {
                    return Err(10);
                }
                p.array(3)?;
                let token = p.fixed::<16>()?;
                let id = p.fixed::<16>()?;
                let hash = p.fixed::<32>()?;
                p.end()?;
                self.valid(b, &token)?;
                if id != self.id || hash != self.hash {
                    return Err(5);
                }
                self.unchanged(b)?;
                if self.manifest_next != self.total {
                    return Err(10);
                }
                b.commit(&id, &hash)?;
                let mut w = Writer { out, pos: 0 };
                w.raw(&[0x82])?;
                w.bytes(&id)?;
                w.bytes(&hash)?;
                Ok((133, 0, w.pos))
            }
            6 => {
                if r.segment != 0 || r.offset != 0 {
                    return Err(10);
                }
                p.array(0)?;
                p.end()?;
                self.closed = true;
                self.granted = false;
                self.continuous = false;
                self.listed = false;
                out[0] = 0x80;
                Ok((134, 0, 1))
            }
            _ => Err(10),
        }
    }
}
