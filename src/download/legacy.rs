//! Normal iMule 2.3.x part.met and known.met records.
//! Decoded names are untrusted metadata, never destination paths.
//! Preserve original tag order, widths, duplicates and unrecognized IDs.

mod recovery;
mod workspace;
pub(super) use recovery::slot_name;
pub use recovery::{OtherCopy, RecoveredPart, Verification, recover_part};
pub use workspace::LegacyWorkspace;
pub(crate) use workspace::check_native_directory;

use super::{ByteRange, hash::PART_SIZE};
use crate::kad::md4;
use std::collections::BTreeMap;
use std::io::{Error, ErrorKind, Result};

const SMALL_MAX: u64 = 4_290_048_000;
const MAX_SIZE: u64 = 0x40_0000_0000;
const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_RECORDS: usize = 100_000;
const NAME: u8 = 35;
const SIZE: u8 = 36;
const TRANSFERRED: u8 = 42;
const STATUS: u8 = 52;
const START: u8 = 43;
const END: u8 = 44;

fn invalid(reason: &'static str) -> Error {
    Error::new(ErrorKind::InvalidData, reason)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub modified: u32,
    pub file_hash: [u8; 16],
    pub part_hashes: Vec<[u8; 16]>,
    name: String,
    size: u64,
    gaps: Vec<ByteRange>,
    // Count followed by complete serialized tags, including optional fields.
    tags: Vec<u8>,
}

impl Record {
    pub fn new(
        modified: u32,
        file_hash: [u8; 16],
        name: &str,
        size: u64,
        gaps: &[ByteRange],
    ) -> Result<Self> {
        let len = u16::try_from(name.len()).map_err(|_| invalid("filename too long"))?;
        if name.starts_with('\u{feff}') || name.is_empty() || name.contains('\0') {
            return Err(invalid("invalid filename"));
        }
        let mut tags = vec![2];
        if len <= 16 {
            tags.extend([0x90 + len as u8, NAME]);
        } else {
            tags.extend([0x82, NAME]);
            tags.extend(len.to_le_bytes());
        }
        tags.extend(name.as_bytes());
        put_int(&mut tags, SIZE, size);
        let mut record = Self {
            modified,
            file_hash,
            part_hashes: Vec::new(),
            name: name.to_owned(),
            size,
            gaps: Vec::new(),
            tags,
        };
        record.set_missing_ranges(gaps)?;
        Ok(record)
    }

    pub fn file_name(&self) -> &str {
        &self.name
    }
    pub fn file_size(&self) -> u64 {
        self.size
    }
    pub fn missing_ranges(&self) -> &[ByteRange] {
        &self.gaps
    }

    /// Update gap tags only. Status, priorities, statistics and unrecognized
    /// fields survive. Validate the entire edit before changing this record.
    pub fn set_missing_ranges(&mut self, gaps: &[ByteRange]) -> Result<()> {
        validate_gaps(self.size, gaps)?;
        if self.gaps == gaps {
            return Ok(());
        }
        let count = usize::from(self.tags[0]) - self.gaps.len() * 2 + gaps.len() * 2;
        if count >= 255 {
            return Err(invalid("too many iMule tags"));
        }
        let mut tags = vec![count as u8];
        let mut r = Reader(&self.tags[1..]);
        while !r.0.is_empty() {
            let before = r.0;
            let (id, _) = r.tag()?;
            if !matches!(id, START | END) {
                tags.extend_from_slice(&before[..before.len() - r.0.len()]);
            }
        }
        for (i, gap) in gaps.iter().enumerate() {
            for (id, offset) in [(START, gap.start), (END, gap.end + 1)] {
                tags.extend([0xa8, id]);
                put_int(&mut tags, id, i as u64);
                put_int(&mut tags, id, offset);
            }
        }
        self.tags = tags;
        self.gaps = gaps.to_vec();
        Ok(())
    }

    pub(in crate::download) fn paused(&self) -> Result<bool> {
        let mut reader = Reader(&self.tags[1..]);
        let mut paused = false;
        while !reader.0.is_empty() {
            if let (STATUS, value) = reader.tag()? {
                let Value::Int(n) = value else {
                    return Err(invalid("invalid status tag"));
                };
                paused |= n != 0;
            }
        }
        Ok(paused)
    }

    fn set_counter(&mut self, key: u8, value: u64) -> Result<()> {
        let mut tags = vec![self.tags[0]];
        let mut reader = Reader(&self.tags[1..]);
        let mut found = false;
        while !reader.0.is_empty() {
            let before = reader.0;
            let (id, old) = reader.tag()?;
            if id == key {
                let Value::Int(_) = old else {
                    return Err(invalid("invalid numeric tag"));
                };
                found = true;
                put_int(&mut tags, key, value);
            } else {
                tags.extend_from_slice(&before[..before.len() - reader.0.len()]);
            }
        }
        if !found {
            if tags[0] >= 254 {
                return Err(invalid("too many iMule tags"));
            }
            tags[0] += 1;
            put_int(&mut tags, key, value);
        }
        self.tags = tags;
        Ok(())
    }

    fn check_hashes(&self, known: bool) -> Result<()> {
        let full = self.size / PART_SIZE as u64;
        let expected = if full == 0 { 0 } else { full + 1 };
        if self.part_hashes.is_empty() && (!known || expected == 0) {
            // Incomplete downloads may still be waiting for a hashset.
            return Ok(());
        }
        if self.part_hashes.len() as u64 != expected
            || (self.size.is_multiple_of(PART_SIZE as u64)
                && self.part_hashes.last() != Some(&md4::digest(&[])))
            || md4::digest(self.part_hashes.as_flattened()) != self.file_hash
        {
            return Err(invalid("inconsistent eD2k hashset"));
        }
        Ok(())
    }

    fn write(&self, out: &mut Vec<u8>, known: bool) -> Result<()> {
        self.check_hashes(known)?;
        if known && !self.gaps.is_empty() {
            return Err(invalid("known file contains gaps"));
        }
        if out.len() + 28 + self.part_hashes.len() * 16 + self.tags.len() > MAX_BYTES {
            return Err(invalid("metadata too large"));
        }
        out.extend(self.modified.to_le_bytes());
        out.extend(self.file_hash);
        out.extend((self.part_hashes.len() as u64).to_le_bytes());
        out.extend_from_slice(self.part_hashes.as_flattened());
        out.extend_from_slice(&self.tags);
        Ok(())
    }
}

pub fn encode_part(record: &Record) -> Result<Vec<u8>> {
    let mut out = vec![if record.size > SMALL_MAX { 0xe2 } else { 0xe0 }];
    record.write(&mut out, false)?;
    Ok(out)
}

pub fn decode_part(input: &[u8]) -> Result<Record> {
    let mut r = Reader::new(input)?;
    let version = r.byte()?;
    if version == 0xe1 || (version == 0xe0 && input.get(24..28) == Some(&[0, 0, 2, 1])) {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "split or hybrid part.met",
        ));
    }
    if !matches!(version, 0xe0 | 0xe2) {
        return Err(invalid("invalid part.met version"));
    }
    let record = r.record(false)?;
    if !r.0.is_empty() || (version == 0xe2) != (record.size > SMALL_MAX) {
        return Err(invalid("inconsistent part.met length or version"));
    }
    Ok(record)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownMet {
    // iMule may use 0x0f even for an empty list or only small files.
    pub large_files: bool,
    pub records: Vec<Record>,
}

impl KnownMet {
    pub fn decode(input: &[u8]) -> Result<Self> {
        let mut r = Reader::new(input)?;
        let large_files = match r.byte()? {
            0x0e => false,
            0x0f => true,
            _ => return Err(invalid("unsupported known.met version")),
        };
        let count = u32::from_le_bytes(r.array()?) as usize;
        if count > MAX_RECORDS || count > r.0.len() / 29 {
            return Err(invalid("invalid known.met count"));
        }
        let mut records = Vec::new();
        for _ in 0..count {
            let record = r.record(true)?;
            if !large_files && record.size > SMALL_MAX {
                return Err(invalid("large file in old known.met"));
            }
            records.push(record);
        }
        if !r.0.is_empty() {
            return Err(invalid("trailing known.met data"));
        }
        Ok(Self {
            large_files,
            records,
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.records.len() > MAX_RECORDS {
            return Err(invalid("too many known files"));
        }
        let large = self.large_files || self.records.iter().any(|r| r.size > SMALL_MAX);
        let mut out = vec![if large { 0x0f } else { 0x0e }];
        out.extend((self.records.len() as u32).to_le_bytes());
        for record in &self.records {
            record.write(&mut out, true)?;
        }
        Ok(out)
    }
}

fn validate_gaps(size: u64, gaps: &[ByteRange]) -> Result<()> {
    if size == 0 || size > MAX_SIZE {
        return Err(invalid("invalid file size"));
    }
    let mut next = 0;
    for gap in gaps {
        if gap.start < next || gap.start > gap.end || gap.end >= size {
            return Err(invalid("invalid or overlapping gaps"));
        }
        next = gap.end + 1;
    }
    Ok(())
}

fn put_int(out: &mut Vec<u8>, id: u8, n: u64) {
    let (kind, len) = match n {
        0..=0xff => (0x89, 1),
        0x100..=0xffff => (0x88, 2),
        0x10000..=0xffffffff => (0x83, 4),
        _ => (0xa9, 8),
    };
    out.extend([kind, id]);
    out.extend_from_slice(&n.to_le_bytes()[..len]);
}

struct Reader<'a>(&'a [u8]);
enum Value<'a> {
    Int(u64),
    Pair(u64, u64),
    Text(&'a [u8]),
    Other,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Result<Self> {
        if bytes.len() > MAX_BYTES {
            return Err(invalid("metadata too large"));
        }
        Ok(Self(bytes))
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (bytes, rest) = self
            .0
            .split_at_checked(n)
            .ok_or_else(|| invalid("truncated metadata"))?;
        self.0 = rest;
        Ok(bytes)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?
            .try_into()
            .map_err(|_| invalid("invalid field width"))
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn header(&mut self) -> Result<(u8, u8)> {
        let kind = self.byte()?;
        if kind & 0x80 == 0 && u16::from_le_bytes(self.array()?) != 1 {
            return Err(Error::new(ErrorKind::Unsupported, "unsupported named tag"));
        }
        Ok((kind & 0x7f, self.byte()?))
    }
    fn int(&mut self, kind: u8) -> Result<u64> {
        match kind {
            9 => Ok(self.byte()?.into()),
            8 => Ok(u16::from_le_bytes(self.array()?).into()),
            3 => Ok(u32::from_le_bytes(self.array()?).into()),
            0x29 => Ok(u64::from_le_bytes(self.array()?)),
            _ => Err(invalid("expected integer tag")),
        }
    }
    fn nested(&mut self, expected: u8) -> Result<u64> {
        let (kind, id) = self.header()?;
        if id != expected {
            return Err(invalid("mismatched gap tag"));
        }
        self.int(kind)
    }
    fn tag(&mut self) -> Result<(u8, Value<'a>)> {
        let (kind, id) = self.header()?;
        let value = match kind {
            3 | 8 | 9 | 0x29 => Value::Int(self.int(kind)?),
            0x28 => Value::Pair(self.nested(id)?, self.nested(id)?),
            2 => {
                let n = u16::from_le_bytes(self.array()?);
                Value::Text(self.take(n.into())?)
            }
            0x11..=0x20 => Value::Text(self.take((kind - 0x10).into())?),
            _ => {
                let n = match kind {
                    1 => 16,
                    4 => 4,
                    5 => 1,
                    7 => u32::from_le_bytes(self.array()?) as usize,
                    10 => self.byte()?.into(),
                    0x27 => 387,
                    _ => return Err(Error::new(ErrorKind::Unsupported, "unsupported tag type")),
                };
                self.take(n)?;
                Value::Other
            }
        };
        Ok((id, value))
    }

    fn record(&mut self, known: bool) -> Result<Record> {
        let modified = u32::from_le_bytes(self.array()?);
        let file_hash = self.array()?;
        let parts = u64::from_le_bytes(self.array()?);
        if parts > MAX_SIZE / PART_SIZE as u64 + 1 || parts > (self.0.len() / 16) as u64 {
            return Err(invalid("invalid part count"));
        }
        let mut part_hashes = Vec::with_capacity(parts as usize);
        for _ in 0..parts {
            part_hashes.push(self.array()?);
        }
        let raw = self.0;
        let mut name = None;
        let mut size = None;
        let mut pairs = BTreeMap::<u64, (Option<u64>, Option<u64>)>::new();
        for _ in 0..self.byte()? {
            match self.tag()? {
                (NAME, Value::Text(bytes)) => {
                    let s = std::str::from_utf8(bytes)
                        .map_err(|_| invalid("invalid UTF-8 name"))?
                        .trim_start_matches('\u{feff}');
                    if s.is_empty() || s.contains('\0') {
                        return Err(invalid("invalid filename"));
                    }
                    // Older writers may emit several filenames and sizes.
                    name = Some(s);
                }
                (SIZE, Value::Int(n)) if size.is_some_and(|old| old != n) => {
                    return Err(invalid("conflicting sizes"));
                }
                (SIZE, Value::Int(n)) => size = Some(n),
                (id @ (START | END), Value::Pair(index, offset)) if !known => {
                    let pair = pairs.entry(index).or_default();
                    let slot = if id == START {
                        &mut pair.0
                    } else {
                        &mut pair.1
                    };
                    if slot.replace(offset).is_some() {
                        return Err(invalid("duplicate gap marker"));
                    }
                }
                (NAME | SIZE | START | END, _) => return Err(invalid("invalid file tag")),
                _ => {}
            }
        }
        let name = name.ok_or_else(|| invalid("missing filename"))?.to_owned();
        let size = size.ok_or_else(|| invalid("missing file size"))?;
        let mut gaps = Vec::new();
        for (a, b) in pairs.into_values() {
            let (Some(start), Some(exclusive)) = (a, b) else {
                return Err(invalid("unpaired gap"));
            };
            let end = exclusive
                .checked_sub(1)
                .ok_or_else(|| invalid("invalid gap end"))?;
            gaps.push(ByteRange { start, end });
        }
        gaps.sort_unstable_by_key(|g| g.start);
        validate_gaps(size, &gaps)?;
        let tags = raw[..raw.len() - self.0.len()].to_vec();
        let record = Record {
            modified,
            file_hash,
            part_hashes,
            name,
            size,
            gaps,
            tags,
        };
        record.check_hashes(known)?;
        Ok(record)
    }
}

#[cfg(test)]
mod tests;
