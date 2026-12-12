#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_caps_and_reject_noncanonical() {
        assert_eq!(caps(&[0x84, 1, 0x19, 1, 0xc0, 1, 0xf5]), Ok(true));
        assert_eq!(caps(&[0x84, 1, 0x19, 1, 0xc0, 1, 0xf4]), Ok(false));
        assert!(caps(&[0x84, 0x18, 1, 0x19, 1, 0xc0, 1, 0xf5]).is_err());
        assert!(caps(&[0x84, 1, 0x1a, 0, 0, 1, 0xc0, 1, 0xf5]).is_err());
        assert!(caps(&[0x84, 1, 0x19, 1, 0xc0, 0x18, 1, 0xf5]).is_err());
        assert!(caps(&[0x84, 1, 0x19, 1, 0xc0, 1, 0xf5, 0]).is_err());
        // Indefinite-length array (0x9f ... 0xff) must be rejected.
        assert!(caps(&[0x9f, 1, 0x19, 1, 0xc0, 1, 0xf5, 0xff]).is_err());
    }

    #[test]
    fn hello_and_error() {
        assert_eq!(hello(), [0x83, 1, 0x19, 1, 0xc0, 1]);
        assert_eq!(error(&[0x82, 2, 2]), Ok((2, 2)));
        assert_eq!(error(&[0x82, 1, 10]), Ok((1, 10)));
        assert!(error(&[0x82, 0, 2]).is_err());
        assert!(error(&[0x82, 7, 2]).is_err());
        assert!(error(&[0x82, 2, 0]).is_err());
        assert!(error(&[0x82, 2, 11]).is_err());
        assert!(error(&[0x82, 0x18, 2, 2]).is_err());
        assert!(error(&[0x9f, 2, 2, 0xff]).is_err());
    }

    #[test]
    fn request_encoding_is_shortest_and_unambiguous() {
        assert_eq!(list(24), vec![0x81, 0x18, 24]);
        assert_eq!(cancel(), vec![0x80]);

        let select_none = select(&[1; 16], None);
        assert_eq!(&select_none[..3], &[0x82, 0x50, 1]);
        assert_eq!(select_none.last(), Some(&0xf6));

        let select_tok = select(&[1; 16], Some(&[9; 16]));
        let mut expected_select_tok = vec![0x82, 0x50];
        expected_select_tok.extend([1; 16]);
        expected_select_tok.push(0x50);
        expected_select_tok.extend([9; 16]);
        assert_eq!(select_tok, expected_select_tok);

        assert!(read(&[1; 16], &[2; 32], 0).is_err());
        assert!(read(&[1; 16], &[2; 32], 449).is_err());
        let read_1 = read(&[1; 16], &[2; 32], 1).unwrap();
        let mut expected_read_1 = vec![0x83, 0x50];
        expected_read_1.extend([1; 16]);
        expected_read_1.extend([0x58, 32]);
        expected_read_1.extend([2; 32]);
        expected_read_1.push(1);
        assert_eq!(read_1, expected_read_1);

        let read_448 = read(&[1; 16], &[2; 32], 448).unwrap();
        assert_eq!(&read_448[read_448.len() - 3..], &[0x19, 0x01, 0xc0]);

        let commit_bytes = commit(&[3; 16], &[4; 16], &[5; 32]);
        let mut expected_commit = vec![0x83, 0x50];
        expected_commit.extend([3; 16]);
        expected_commit.push(0x50);
        expected_commit.extend([4; 16]);
        expected_commit.extend([0x58, 32]);
        expected_commit.extend([5; 32]);
        assert_eq!(commit_bytes, expected_commit);
    }

    #[test]
    fn rejects_invalid_manifest_fragments_and_checks_bounds() {
        let make_part = |total_bytes: &[u8], part_prefix: &[u8], part_data: &[u8]| {
            let mut input = vec![0x84, 0x50];
            input.extend([1; 16]);
            input.extend([0x58, 32]);
            input.extend([2; 32]);
            input.extend_from_slice(total_bytes);
            input.extend_from_slice(part_prefix);
            input.extend_from_slice(part_data);
            input
        };

        let input = make_part(&[3], &[0x43], &[1, 2, 3]);
        let part = manifest_part(&input).unwrap();
        assert_eq!(part.total, 3);
        assert_eq!(part.part, [1, 2, 3]);

        // Trailing data
        let mut trailing = input.clone();
        trailing.push(0);
        assert!(manifest_part(&trailing).is_err());

        // total == 0 rejected; total == 1 with 1B part accepted; total == 1 MiB accepted; total == 1 MiB + 1 rejected.
        assert!(manifest_part(&make_part(&[0], &[0x41], &[9])).is_err());
        assert_eq!(manifest_part(&make_part(&[1], &[0x41], &[9])).unwrap().total, 1);
        let max_total = make_part(&[0x1a, 0x00, 0x10, 0x00, 0x00], &[0x59, 0x01, 0x80], &[7; 384]);
        let parsed_max = manifest_part(&max_total).unwrap();
        assert_eq!(parsed_max.total, 1024 * 1024);
        assert_eq!(parsed_max.part.len(), 384);
        assert!(manifest_part(&make_part(&[0x1a, 0x00, 0x10, 0x00, 0x01], &[0x41], &[7])).is_err());

        // part.is_empty() rejected; part.len() == 385 rejected; part.len() > total rejected.
        assert!(manifest_part(&make_part(&[3], &[0x40], &[])).is_err());
        assert!(manifest_part(&make_part(&[0x19, 0x01, 0x81], &[0x59, 0x01, 0x81], &[7; 385])).is_err());
        assert!(manifest_part(&make_part(&[2], &[0x43], &[1, 2, 3])).is_err());

        // Non-canonical integer and indefinite-length byte string rejected.
        assert!(manifest_part(&make_part(&[0x18, 3], &[0x43], &[1, 2, 3])).is_err());
        let mut indef_part = make_part(&[3], &[0x5f], &[0x43, 1, 2, 3, 0xff]);
        assert!(manifest_part(&indef_part).is_err());
        indef_part[0] = 0x9f;
        assert!(manifest_part(&indef_part).is_err());
    }

    #[test]
    fn page_decodes_seven_element_entries_and_rejects_invalid() {
        assert_eq!(page(&[0x82, 0, 0x80]), Ok((0, vec![])));
        assert!(page(&[0x82, 0, 0x85]).is_err());
        assert!(page(&[0x82, 0, 0x80, 0]).is_err());
        // Non-zero next with empty page rejected.
        assert!(page(&[0x82, 4, 0x80]).is_err());

        let four_entries = vec![
            Entry { id: [1; 16], session: [10; 16], seq: 1, start_ms: 1_700_000_000_000, duration_ms: 8190, bytes: 262_144, interrupted: false },
            Entry { id: [2; 16], session: [10; 16], seq: 2, start_ms: 1_700_000_008_190, duration_ms: 8190, bytes: 262_144, interrupted: false },
            Entry { id: [3; 16], session: [10; 16], seq: 3, start_ms: 1_700_000_016_380, duration_ms: 8190, bytes: 262_144, interrupted: false },
            Entry { id: [4; 16], session: [10; 16], seq: (u32::MAX as u64) + 5, start_ms: 1_700_000_024_570, duration_ms: 5_000_000_000, bytes: 5_000_000_000, interrupted: true },
        ];
        let encoded = encode_page(4, &four_entries);
        assert_eq!(page(&encoded), Ok((4, four_entries.clone())));

        // Legacy 5-element Entry rejected.
        let mut legacy = vec![0x82, 0, 0x81, 0x85, 0x50];
        legacy.extend([1; 16]);
        legacy.extend([0, 0, 3, 0xf4]);
        assert!(page(&legacy).is_err());

        // seq == 0 rejected.
        let mut zero_seq = four_entries[0..1].to_vec();
        zero_seq[0].seq = 0;
        assert!(page(&encode_page(0, &zero_seq)).is_err());

        // Non-canonical integers & indefinite array rejected.
        assert!(page(&[0x82, 0x18, 0, 0x80]).is_err());
        assert!(page(&[0x82, 0, 0x9f, 0xff]).is_err());

        // Non-canonical 64-bit integer (overlong 8-byte encoding for 4294967295) rejected.
        let mut bad_u64 = encode_page(0, &four_entries[0..1]);
        // Replace seq=1 (at offset: 0x82, 0x00, 0x81, 0x87, 0x50 + 16, 0x50 + 16 => index 38)
        assert_eq!(bad_u64[38], 1);
        bad_u64.splice(38..39, [0x1b, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff]);
        assert!(page(&bad_u64).is_err());

        // Non-canonical byte-string header (0x58 16 instead of 0x50) rejected.
        let mut bad_bstr = encode_page(0, &four_entries[0..1]);
        assert_eq!(bad_bstr[4], 0x50);
        bad_bstr.splice(4..5, [0x58, 16]);
        assert!(page(&bad_bstr).is_err());
    }
}
// Minimal deterministic CBOR; all parsers consume the complete input.
#[derive(Debug, PartialEq, Eq)]
pub enum Error { Invalid }

pub struct Reader<'a> { input: &'a [u8], pos: usize }
impl<'a> Reader<'a> {
    pub fn new(input: &'a [u8]) -> Self { Self { input, pos: 0 } }
    fn byte(&mut self) -> Result<u8, Error> {
        let b = *self.input.get(self.pos).ok_or(Error::Invalid)?;
        self.pos += 1; Ok(b)
    }
    fn head(&mut self, major: u8) -> Result<u64, Error> {
        let b = self.byte()?;
        if b >> 5 != major { return Err(Error::Invalid); }
        let n = match b & 31 {
            n @ 0..=23 => return Ok(n as u64),
            24 => 1, 25 => 2, 26 => 4, 27 => 8,
            _ => return Err(Error::Invalid),
        };
        let mut value = 0u64;
        for _ in 0..n { value = (value << 8) | u64::from(self.byte()?); }
        if value < match n { 1 => 24, 2 => 256, 4 => 65536, _ => 4294967296 } { return Err(Error::Invalid); }
        Ok(value)
    }
    pub fn uint(&mut self) -> Result<u64, Error> { self.head(0) }
    pub fn optional_uint(&mut self) -> Result<Option<u64>, Error> {
        if self.input.get(self.pos) == Some(&0xf6) { self.pos += 1; Ok(None) } else { self.uint().map(Some) }
    }
    #[cfg(test)]
    pub(crate) fn optional_bytes(&mut self) -> Result<Option<&'a [u8]>, Error> {
        if self.input.get(self.pos) == Some(&0xf6) { self.pos += 1; Ok(None) } else { self.bytes().map(Some) }
    }
    pub fn array(&mut self, n: u64) -> Result<(), Error> { if self.head(4)? == n { Ok(()) } else { Err(Error::Invalid) } }
    pub fn array_len(&mut self) -> Result<u64, Error> { self.head(4) }
    pub fn bytes(&mut self) -> Result<&'a [u8], Error> {
        let len = usize::try_from(self.head(2)?).map_err(|_| Error::Invalid)?;
        let end = self.pos.checked_add(len).ok_or(Error::Invalid)?;
        let b = self.input.get(self.pos..end).ok_or(Error::Invalid)?;
        self.pos = end; Ok(b)
    }
    pub fn bool(&mut self) -> Result<bool, Error> { match self.byte()? { 0xf4 => Ok(false), 0xf5 => Ok(true), _ => Err(Error::Invalid) } }
    pub fn finish(self) -> Result<(), Error> { if self.pos == self.input.len() { Ok(()) } else { Err(Error::Invalid) } }
}
pub fn hello() -> Vec<u8> { vec![0x83,1,0x19,1,0xc0,1] }
fn uint(output: &mut Vec<u8>, value: u64) {
    match value {
        0..=23 => output.push(value as u8),
        24..=255 => output.extend([24, value as u8]),
        256..=65535 => { output.push(25); output.extend((value as u16).to_be_bytes()); },
        65536..=4294967295 => { output.push(26); output.extend((value as u32).to_be_bytes()); },
        _ => { output.push(27); output.extend(value.to_be_bytes()); }
    }
}
#[cfg(test)]
pub(crate) fn encode_uint(output: &mut Vec<u8>, value: u64) {
    uint(output, value);
}
#[cfg(test)]
pub(crate) fn encode_bytes(output: &mut Vec<u8>, value: &[u8]) {
    match value.len() {
        0..=23 => output.push(0x40 | value.len() as u8),
        24..=255 => { output.push(0x58); output.push(value.len() as u8); }
        256..=65535 => { output.push(0x59); output.extend((value.len() as u16).to_be_bytes()); }
        _ => { output.push(0x5a); output.extend((value.len() as u32).to_be_bytes()); }
    }
    output.extend(value);
}
#[cfg(test)]
pub(crate) fn encode_array_header(output: &mut Vec<u8>, len: usize) {
    match len {
        0..=23 => output.push(0x80 | len as u8),
        24..=255 => { output.push(0x98); output.push(len as u8); }
        _ => { output.push(0x99); output.extend((len as u16).to_be_bytes()); }
    }
}
#[cfg(test)]
pub(crate) fn encode_page(next: u32, entries: &[Entry]) -> Vec<u8> {
    let mut out = vec![0x82];
    uint(&mut out, next.into());
    encode_array_header(&mut out, entries.len());
    for entry in entries {
        out.push(0x87);
        encode_bytes(&mut out, &entry.id);
        encode_bytes(&mut out, &entry.session);
        uint(&mut out, entry.seq);
        uint(&mut out, entry.start_ms);
        uint(&mut out, entry.duration_ms);
        uint(&mut out, entry.bytes);
        out.push(if entry.interrupted { 0xf5 } else { 0xf4 });
    }
    out
}
fn bytes(output: &mut Vec<u8>, value: &[u8]) {
    assert!(value.len() < 24);
    output.push(0x40 | value.len() as u8); output.extend(value);
}
pub fn list(cursor: u32) -> Vec<u8> { let mut out = vec![0x81]; uint(&mut out, cursor.into()); out }
pub fn select(id: &[u8;16], token: Option<&[u8;16]>) -> Vec<u8> {
    let mut out = vec![0x82]; bytes(&mut out, id);
    if let Some(token) = token { bytes(&mut out, token); } else { out.push(0xf6); } out
}
pub fn read(token: &[u8;16], hash: &[u8;32], n: u32) -> Result<Vec<u8>, Error> {
    if n == 0 || n > 448 { return Err(Error::Invalid); }
    let mut out = vec![0x83]; bytes(&mut out, token); out.extend([0x58,32]); out.extend(hash); uint(&mut out, n.into()); Ok(out)
}
pub fn commit(token: &[u8;16], id: &[u8;16], hash: &[u8;32]) -> Vec<u8> {
    let mut out = vec![0x83]; bytes(&mut out, token); bytes(&mut out, id); out.extend([0x58,32]); out.extend(hash); out
}
pub fn cancel() -> Vec<u8> { vec![0x80] }
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: [u8; 16],
    pub session: [u8; 16],
    pub seq: u64,
    pub start_ms: u64,
    pub duration_ms: u64,
    pub bytes: u64,
    pub interrupted: bool,
}
pub fn page(input: &[u8]) -> Result<(u32, Vec<Entry>), Error> {
    let mut r = Reader::new(input); r.array(2)?;
    let next = u32::try_from(r.uint()?).map_err(|_| Error::Invalid)?;
    let count = r.array_len()?;
    if count > 4 || (next != 0 && count == 0) { return Err(Error::Invalid); }
    let mut entries = Vec::with_capacity(count as usize);
    for _ in 0..count {
        r.array(7)?;
        let id = r.bytes()?.try_into().map_err(|_| Error::Invalid)?;
        let session = r.bytes()?.try_into().map_err(|_| Error::Invalid)?;
        let seq = r.uint()?;
        if seq == 0 { return Err(Error::Invalid); }
        let start_ms = r.uint()?; let duration_ms = r.uint()?; let bytes = r.uint()?; let interrupted = r.bool()?;
        entries.push(Entry { id, session, seq, start_ms, duration_ms, bytes, interrupted });
    }
    r.finish()?; Ok((next, entries))
}
pub struct ManifestPart<'a> { pub token: [u8;16], pub hash: [u8;32], pub total: u32, pub part: &'a [u8] }
pub fn manifest_part(input: &[u8]) -> Result<ManifestPart<'_>, Error> {
    let mut r = Reader::new(input); r.array(4)?;
    let token = r.bytes()?.try_into().map_err(|_| Error::Invalid)?;
    let hash = r.bytes()?.try_into().map_err(|_| Error::Invalid)?;
    let total = u32::try_from(r.uint()?).map_err(|_| Error::Invalid)?;
    let part = r.bytes()?;
    if total == 0 || total > 1024 * 1024 || part.is_empty() || part.len() > 384 || part.len() > total as usize { return Err(Error::Invalid); }
    r.finish()?; Ok(ManifestPart { token, hash, total, part })
}
pub fn caps(input: &[u8]) -> Result<bool, Error> {
    let mut r = Reader::new(input); r.array(4)?;
    if r.uint()? != 1 || r.uint()? != 448 || r.uint()? != 1 { return Err(Error::Invalid); }
    let resume = r.bool()?; r.finish()?; Ok(resume)
}
pub fn error(input: &[u8]) -> Result<(u8,u8), Error> {
    let mut r = Reader::new(input); r.array(2)?;
    let opcode = u8::try_from(r.uint()?).map_err(|_| Error::Invalid)?;
    let code = u8::try_from(r.uint()?).map_err(|_| Error::Invalid)?;
    if !(1..=6).contains(&opcode) || !(1..=10).contains(&code) { return Err(Error::Invalid); }
    r.finish()?; Ok((opcode,code))
}
