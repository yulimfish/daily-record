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
    StorageError,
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
    /// Apply session filtering before filling a bounded snapshot, when supported.
    fn set_list_session(&mut self, _session: Option<[u8; 16]>) {}
    fn list(&mut self, cursor: u32, out: &mut [Entry; 4]) -> Result<(usize, u32), u8>;
    fn snapshot_contains(&mut self, id: &[u8; 16]) -> Result<bool, u8>;
    fn object_scope(&mut self, id: &[u8; 16]) -> Result<([u8; 16], u64), u8>;
    fn manifest_info(&mut self, id: &[u8; 16]) -> Result<([u8; 32], u32), u8>;
    fn manifest_read(&mut self, id: &[u8; 16], hash: &[u8; 32], offset: u32, out: &mut [u8]) -> Result<usize, u8>;
    fn segment_len(&mut self, id: &[u8; 16], hash: &[u8; 32], segment: u32) -> Result<u32, u8>;
    fn read_sealed(&mut self, id: &[u8; 16], hash: &[u8; 32], segment: u32, offset: u32, out: &mut [u8]) -> Result<usize, u8>;
    /// Accept a verified COMMIT idempotently. Only reclaim when explicitly enabled.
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
                    self.listed = false;
                    self.granted = false;
                    b.set_list_session(self.consent.session());
                    if !consent_active {
                        match b.approve_list(r.transfer, r.request) {
                            Approval::Pending => return Err(7),
                            Approval::Denied => return Err(3),
                            Approval::StorageError => return Err(8),
                            Approval::Granted(()) => {}
                        }
                    }
                }
                if cursor != 0 && !self.listed {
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
                self.listed = true;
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
                                Approval::StorageError => return Err(8),
                                Approval::Granted(t) => (t, false),
                            }
                        }
                    } else {
                        match b.approve_select(r.transfer, r.request, &id) {
                            Approval::Pending => return Err(7),
                            Approval::Denied => return Err(3),
                            Approval::StorageError => return Err(8),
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

pub const MAX_SNAPSHOT_ENTRIES: usize = 32;

#[derive(Clone, Copy)]
struct SnapshotEntry {
    id: [u8; 16],
    session: [u8; 16],
    seq: u64,
    archive_slot: u32,
    index_seq: u64,
    start_ms: u64,
    first_frame: u64,
    frames: u64,
    sample_rate: u32,
    channels: u16,
    bytes: u32,
    sha256: [u8; 32],
    reason: u8,
    manifest_hash: [u8; 32],
    manifest_len: u16,
    committed: bool,
}

impl SnapshotEntry {
    const fn empty() -> Self {
        Self {
            id: [0; 16],
            session: [0; 16],
            seq: 0,
            archive_slot: 0,
            index_seq: 0,
            start_ms: 0,
            first_frame: 0,
            frames: 0,
            sample_rate: 0,
            channels: 0,
            bytes: 0,
            sha256: [0; 32],
            reason: 0,
            manifest_hash: [0; 32],
            manifest_len: 0,
            committed: false,
        }
    }

    fn to_entry(&self) -> Entry {
        let rate = u64::from(self.sample_rate.max(1));
        Entry {
            id: self.id,
            session: self.session,
            seq: self.seq,
            start_ms: self.start_ms,
            duration_ms: self.frames.saturating_mul(1000) / rate,
            bytes: u64::from(self.bytes),
            interrupted: self.reason != 0,
        }
    }

    fn encode_manifest(&self, out: &mut [u8]) -> Result<usize, u8> {
        let m = SegmentManifest {
            id: self.id,
            session: self.session,
            seq: self.seq,
            start_ms: self.start_ms,
            reason: self.reason,
            gaps: &[],
            segment: ManifestSegment {
                first_frame: self.first_frame,
                frames: self.frames,
                format: 1,
                sample_rate_hz: self.sample_rate,
                channels: u32::from(self.channels),
                bytes: self.bytes,
                sha256: self.sha256,
            },
        };
        encode_manifest(&m, out)
    }
}

pub struct SnapshotStore {
    entries: [SnapshotEntry; MAX_SNAPSHOT_ENTRIES],
    len: usize,
    token_seq: u64,
    retained_after: Option<([u8; 16], u64)>,
    list_session: Option<[u8; 16]>,
}

impl SnapshotStore {
    pub const fn new() -> Self {
        Self {
            entries: [SnapshotEntry::empty(); MAX_SNAPSHOT_ENTRIES],
            len: 0,
            token_seq: 0,
            retained_after: None,
            list_session: None,
        }
    }

    pub fn clear(&mut self) {
        self.len = 0;
        self.retained_after = None;
        self.list_session = None;
    }
}

/// Real `/data` + `SegmentIndex` (`DRI2`) reader `Backend` gated by watch-side export consent.
pub struct FsBackend<'a, F: crate::storage::FsOps> {
    store: &'a mut SnapshotStore,
    fs: &'a F,
    verified: bool,
    generation: u64,
    now_ms: u64,
    peer: Option<Identity>,
    capture_usage: (u32, u32),
    auto_reclaim: bool,
    snapshot_fresh: bool,
}

impl<'a, F: crate::storage::FsOps> FsBackend<'a, F> {
    pub fn new(
        store: &'a mut SnapshotStore,
        fs: &'a F,
        verified: bool,
        generation: u64,
        now_ms: u64,
        peer: Option<Identity>,
        capture_usage: (u32, u32),
    ) -> Self {
        Self {
            store,
            fs,
            verified,
            generation,
            now_ms,
            peer,
            capture_usage,
            auto_reclaim: false,
            snapshot_fresh: false,
        }
    }

    /// Enables or disables immediate deletion of sealed `.wav` files upon verified `COMMIT`.
    /// Defaults to `false` in `FsBackend::new(...)` for backwards compatibility.
    pub fn with_auto_reclaim(mut self, enabled: bool) -> Self {
        self.auto_reclaim = enabled;
        self
    }

    fn find(&self, id: &[u8; 16]) -> Option<&SnapshotEntry> {
        self.store.entries[..self.store.len].iter().find(|e| &e.id == id)
    }

    fn find_mut(&mut self, id: &[u8; 16]) -> Option<&mut SnapshotEntry> {
        self.store.entries[..self.store.len].iter_mut().find(|e| &e.id == id)
    }

    fn find_verified(&self, id: &[u8; 16], hash: &[u8; 32]) -> Result<&SnapshotEntry, u8> {
        let entry = self.find(id).ok_or(5u8)?;
        if &entry.manifest_hash != hash {
            return Err(5);
        }
        Ok(entry)
    }

    fn next_token(&mut self, transfer: u64, request: u32, id: &[u8; 16]) -> [u8; 16] {
        use sha2::{Digest, Sha256};
        self.store.token_seq = self.store.token_seq.wrapping_add(1);
        let mut h = Sha256::new();
        h.update(b"DR_TOKEN");
        h.update(self.generation.to_le_bytes());
        h.update(transfer.to_le_bytes());
        h.update(request.to_le_bytes());
        h.update(self.store.token_seq.to_le_bytes());
        h.update(self.now_ms.to_le_bytes());
        h.update(id);
        let digest: [u8; 32] = h.finalize().into();
        let mut token = [0u8; 16];
        token.copy_from_slice(&digest[..16]);
        token
    }

    fn check_record(&self, entry: &SnapshotEntry) -> Result<(), u8> {
        if self.fs.exists(crate::storage::ROTATE_TMP) || !crate::storage::snapshot_record_matches(
            self.fs, entry.archive_slot, entry.index_seq, &entry.session, &entry.sha256,
        ).map_err(|_| 8u8)? {
            return Err(5);
        }
        Ok(())
    }

    fn scan_slot_into_snapshot(&mut self, archive_slot: u32, after: &mut Option<([u8; 16], u64)>) -> Result<(), u8> {
        use sha2::{Digest, Sha256};

        if self.store.len >= MAX_SNAPSHOT_ENTRIES {
            return Ok(());
        }
        let start_idx = self.store.len;
        let mut bad_entry = false;
        let store = &mut *self.store;
        let scan_res = crate::storage::scan_session_records(self.fs, archive_slot, false, |session, index_seq, seg_ordinal, rec| {
            if store.list_session.is_some_and(|allowed| allowed != session) { return false; }
            if let Some(anchor) = *after {
                if anchor == (session, seg_ordinal) { *after = None; }
                return true;
            }
            if store.len >= MAX_SNAPSHOT_ENTRIES {
                return false;
            }
            let Ok(bytes_u32) = u32::try_from(rec.bytes) else {
                bad_entry = true;
                return false;
            };
            let fallback_start_ms =
                rec.first_frame.saturating_mul(1000) / u64::from(rec.sample_rate.max(1));
            store.entries[store.len] = SnapshotEntry {
                id: [0; 16],
                session: [0; 16],
                seq: seg_ordinal,
                archive_slot,
                index_seq,
                start_ms: fallback_start_ms,
                first_frame: rec.first_frame,
                frames: rec.frames,
                sample_rate: rec.sample_rate,
                channels: rec.channels,
                bytes: bytes_u32,
                sha256: rec.sha256,
                reason: rec.reason,
                manifest_hash: [0; 32],
                manifest_len: 0,
                committed: false,
            };
            store.len += 1;
            // Validate the tail even when this segment filled the batch. The
            // capacity guard above stops at the next present WAV, if any.
            true
        });

        let session = match scan_res {
            Ok(Some(sess)) if !bad_entry => sess,
            Ok(None) => return Ok(()),
            _ => {
                self.store.len = start_idx;
                return Err(8);
            }
        };

        let added = self.store.len - start_idx;
        if added == 0 {
            return Ok(());
        }

        let mut times = [(0u64, 0u64); MAX_SNAPSHOT_ENTRIES];
        for i in 0..added {
            let e = &self.store.entries[start_idx + i];
            times[i] = (e.seq, e.start_ms);
        }
        crate::storage::load_segment_times(self.fs, archive_slot, &mut times[..added]).map_err(|_| 8u8)?;

        let mut mbuf = [0u8; 256];
        for i in 0..added {
            let entry = &mut self.store.entries[start_idx + i];
            entry.session = session;
            entry.start_ms = times[i].1;

            let mut id_hash = Sha256::new();
            id_hash.update(b"DR_SEG_ID");
            id_hash.update(session);
            id_hash.update(entry.seq.to_le_bytes());
            let id_digest: [u8; 32] = id_hash.finalize().into();
            entry.id.copy_from_slice(&id_digest[..16]);

            match entry.encode_manifest(&mut mbuf) {
                Ok(mlen) => {
                    entry.manifest_hash = Sha256::digest(&mbuf[..mlen]).into();
                    entry.manifest_len = mlen as u16;
                }
                Err(_) => {
                    self.store.len = start_idx;
                    return Err(8);
                }
            }
        }
        Ok(())
    }

    pub fn refresh_snapshot(&mut self) -> Result<(), u8> {
        self.snapshot_fresh = false;
        if let Err(e) = self.collect_snapshot() {
            // No entry from a failed scan may be paged, selected, or committed.
            self.store.len = 0;
            return Err(e);
        }
        self.snapshot_fresh = true;
        Ok(())
    }

    fn collect_snapshot(&mut self) -> Result<(), u8> {
        if self.fs.exists(crate::storage::ROTATE_TMP) { return Err(8); }
        // Retained files remain in the directory. Advance only after every object
        // in the frozen batch has a receipt. Session + ordinal survives rotation.
        let previous = &self.store.entries[..self.store.len];
        if self.auto_reclaim {
            self.store.retained_after = None;
        } else if let Some(last) = previous.last().filter(|_| previous.iter().all(|e| e.committed)) {
            self.store.retained_after = Some((last.session, last.seq));
        }
        let mut after = self.store.retained_after;
        self.store.len = 0;

        // 1. Scan archived sessions strictly oldest-first (`slot = 1, 2, ...`).
        let mut last_slot = 0u32;
        while self.store.len < MAX_SNAPSHOT_ENTRIES {
            let Some(slot) = crate::storage::try_next_archive_slot_after(self.fs, last_slot).map_err(|_| 8u8)? else {
                break;
            };
            last_slot = slot;
            let before = self.store.len;
            self.scan_slot_into_snapshot(slot, &mut after)?;
            if self.store.len == before && self.auto_reclaim {
                // Finish reclaiming metadata for any archived slot whose WAVs were already
                // removed (e.g. power loss after WAV delete before slot cleanup completed).
                crate::storage::cleanup_archive_slot_if_empty(self.fs, slot);
            }
        }

        // 2. Fill remaining snapshot capacity from the active session (`archive_slot == 0`).
        if self.store.len < MAX_SNAPSHOT_ENTRIES {
            self.scan_slot_into_snapshot(0, &mut after)?;
        }
        if self.store.len == 0 { self.store.retained_after = None; }
        // A missing receipt anchor did not establish that all later files were synced.
        if after.is_some() { return Err(8); }
        let entries = &self.store.entries[..self.store.len];
        if !entries.is_empty() {
            crate::storage::check_session_slots(self.fs, |slot, session| {
                entries.iter().all(|e| e.session != session || e.archive_slot == slot)
            }).map_err(|_| 8u8)?;
        }
        Ok(())
    }
}

impl<'a, F: crate::storage::FsOps> Backend for FsBackend<'a, F> {
    fn verified(&self) -> bool {
        self.verified
    }

    fn generation(&self) -> u64 {
        self.generation
    }

    fn now_ms(&self) -> u64 {
        self.now_ms
    }

    fn peer_identity(&self) -> Option<Identity> {
        if self.verified { self.peer } else { None }
    }

    fn approve_list(&mut self, _transfer: u64, _request: u32) -> Approval<()> {
        if !self.verified {
            return Approval::Denied;
        }
        if self.refresh_snapshot().is_err() {
            return Approval::StorageError;
        }
        Approval::Granted(())
    }

    fn approve_select(&mut self, transfer: u64, request: u32, id: &[u8; 16]) -> Approval<[u8; 16]> {
        if !self.verified || self.find(id).is_none() {
            return Approval::Denied;
        }
        Approval::Granted(self.next_token(transfer, request, id))
    }

    fn issue_token(&mut self, transfer: u64, request: u32, id: &[u8; 16]) -> Result<[u8; 16], u8> {
        if !self.verified {
            return Err(2);
        }
        if self.find(id).is_none() {
            return Err(5);
        }
        Ok(self.next_token(transfer, request, id))
    }

    fn cancel_approval(&mut self, _transfer: u64, _request: u32) {}

    fn set_list_session(&mut self, session: Option<[u8; 16]>) {
        if self.store.list_session != session {
            self.store.clear();
            self.store.list_session = session;
            self.snapshot_fresh = false;
        }
    }

    fn list(&mut self, cursor: u32, out: &mut [Entry; 4]) -> Result<(usize, u32), u8> {
        if !self.verified {
            return Err(2);
        }
        if cursor == 0 {
            if !self.snapshot_fresh {
                self.refresh_snapshot()?;
            }
            self.snapshot_fresh = false;
        }
        let start = cursor as usize;
        if start >= self.store.len {
            return if cursor == 0 { Ok((0, 0)) } else { Err(5) };
        }
        let count = core::cmp::min(4, self.store.len - start);
        for i in 0..count {
            out[i] = self.store.entries[start + i].to_entry();
        }
        let next = if start + count < self.store.len {
            (start + count) as u32
        } else {
            0
        };
        Ok((count, next))
    }

    fn snapshot_contains(&mut self, id: &[u8; 16]) -> Result<bool, u8> {
        if !self.verified {
            return Err(2);
        }
        Ok(self.find(id).is_some())
    }

    fn object_scope(&mut self, id: &[u8; 16]) -> Result<([u8; 16], u64), u8> {
        if !self.verified {
            return Err(2);
        }
        let entry = self.find(id).ok_or(5u8)?;
        Ok((entry.session, entry.seq))
    }

    fn manifest_info(&mut self, id: &[u8; 16]) -> Result<([u8; 32], u32), u8> {
        if !self.verified {
            return Err(2);
        }
        let entry = self.find(id).ok_or(5u8)?;
        Ok((entry.manifest_hash, u32::from(entry.manifest_len)))
    }

    fn manifest_read(&mut self, id: &[u8; 16], hash: &[u8; 32], offset: u32, out: &mut [u8]) -> Result<usize, u8> {
        if !self.verified {
            return Err(2);
        }
        let entry = self.find_verified(id, hash)?;
        let mut buf = [0u8; 256];
        let len = entry.encode_manifest(&mut buf)?;
        let off = offset as usize;
        if off > len {
            return Err(6);
        }
        let n = core::cmp::min(out.len(), len - off);
        out[..n].copy_from_slice(&buf[off..off + n]);
        Ok(n)
    }

    fn segment_len(&mut self, id: &[u8; 16], hash: &[u8; 32], segment: u32) -> Result<u32, u8> {
        if !self.verified {
            return Err(2);
        }
        if segment != 1 {
            return Err(10);
        }
        let entry = self.find_verified(id, hash)?;
        Ok(entry.bytes)
    }

    fn read_sealed(&mut self, id: &[u8; 16], hash: &[u8; 32], segment: u32, offset: u32, out: &mut [u8]) -> Result<usize, u8> {
        if !self.verified {
            return Err(2);
        }
        if segment != 1 {
            return Err(10);
        }
        let entry = self.find_verified(id, hash)?;
        self.check_record(entry)?;
        if offset >= entry.bytes {
            return Err(6);
        }
        let seg32 = u32::try_from(entry.seq).map_err(|_| 8u8)?;
        let archive_slot = entry.archive_slot;
        let entry_bytes = entry.bytes;
        let mut active_path = [0u8; 24];
        let mut archive_path = [0u8; 32];
        let path: &[u8] = if archive_slot == 0 {
            let n = crate::capture_pipeline::format_segment_name(seg32, &mut active_path);
            &active_path[..n]
        } else {
            let n = crate::storage::format_archive_segment_name(archive_slot, seg32, &mut archive_path);
            &archive_path[..n]
        };
        let fd = self.fs.open(path, canopus_abi::FS_READ).map_err(|_| 8u8)?;
        if self.fs.size(fd) != Ok(u64::from(entry_bytes)) {
            let _ = self.fs.close(fd);
            return Err(5);
        }
        if offset > 0 && self.fs.seek(fd, u64::from(offset)) != Ok(u64::from(offset)) {
            let _ = self.fs.close(fd);
            return Err(8);
        }
        let max_read = core::cmp::min(out.len(), (entry_bytes - offset) as usize);
        let mut total = 0usize;
        while total < max_read {
            match self.fs.read(fd, &mut out[total..max_read]) {
                Ok(0) => break,
                Ok(r) if r <= max_read - total => total += r,
                _ => {
                    let _ = self.fs.close(fd);
                    return Err(8);
                }
            }
        }
        self.fs.close(fd).map_err(|_| 8u8)?;
        Ok(total)
    }

    fn commit(&mut self, id: &[u8; 16], hash: &[u8; 32]) -> Result<(), u8> {
        if !self.verified {
            return Err(2);
        }
        let entry = self.find_verified(id, hash)?;
        if entry.committed { return Ok(()); }
        self.check_record(entry)?;
        if self.auto_reclaim {
            let seg = u32::try_from(entry.seq).map_err(|_| 8u8)?;
            let mut active = [0u8; 24];
            let mut archive = [0u8; 32];
            let path = if entry.archive_slot == 0 {
                let n = crate::capture_pipeline::format_segment_name(seg, &mut active);
                &active[..n]
            } else {
                let n = crate::storage::format_archive_segment_name(entry.archive_slot, seg, &mut archive);
                &archive[..n]
            };
            if crate::storage::hash_file(self.fs, path).map_err(|_| 8u8)? != Some((u64::from(entry.bytes), entry.sha256)) {
                return Err(5);
            }
            crate::storage::mark_reclaimed(self.fs, entry.archive_slot, entry.index_seq, &entry.session, &entry.sha256).map_err(|_| 8u8)?;
            self.fs.remove(path).map_err(|_| 8u8)?;
            if entry.archive_slot != 0 {
                crate::storage::cleanup_archive_slot_if_empty(self.fs, entry.archive_slot);
            }
        }
        self.find_mut(id).ok_or(5u8)?.committed = true;
        Ok(())
    }

    fn capture_buffer_usage(&self) -> (u32, u32) {
        self.capture_usage
    }
}
