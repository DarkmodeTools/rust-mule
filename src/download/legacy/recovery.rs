//! Read-only recovery of one stopped iMule download. Only sibling paths derived
//! from the numbered metadata path are opened. No tag can select a file.

use super::{MAX_BYTES, Record, decode_part, invalid};
use crate::download::{ByteRange, LoadedMetSource, hash, store::merge_ranges};
use crate::kad::md4;
use serde::Serialize;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;

const PART: u64 = hash::PART_SIZE as u64;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OtherCopy {
    Missing,
    Invalid(String),
    DifferentFile,
    SameFile,
    SuppliedHashset,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Verification {
    /// Only whole data parts whose content was checked count here.
    pub verified_bytes: u64,
    /// Zero-based data part indices. The trailing empty hash is never a part.
    pub corrupt_parts: Vec<u64>,
    /// Complete parts in a partial download that lacks a trusted hashset.
    pub unchecked_parts: Vec<u64>,
    /// The complete file failed its eD2k ID without hashes to localize damage.
    pub whole_file_mismatch: bool,
}

#[derive(Debug)]
pub struct RecoveredPart {
    pub source: LoadedMetSource,
    pub other_copy: OtherCopy,
    /// Original on-disk length. None means that the payload was absent.
    pub payload_len: Option<u64>,
    /// A copy with reconciled, inclusive gaps. The on-disk metadata is unchanged.
    pub record: Record,
    pub verification: Verification,
}

impl RecoveredPart {
    pub fn excess_bytes(&self) -> u64 {
        self.payload_len
            .unwrap_or_default()
            .saturating_sub(self.record.file_size())
    }

    pub fn available_bytes(&self) -> u64 {
        self.record.file_size()
            - self
                .record
                .missing_ranges()
                .iter()
                .map(|gap| gap.end - gap.start + 1)
                .sum::<u64>()
    }

    /// This describes the inspected bytes only. Recheck at publication time.
    pub fn complete_and_verified(&self) -> bool {
        self.payload_len == Some(self.record.file_size())
            && self.record.missing_ranges().is_empty()
            && self.verification.verified_bytes == self.record.file_size()
    }
}

pub(super) fn open_regular(path: &Path) -> io::Result<Option<File>> {
    let meta = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    if !meta.is_file() {
        return Err(invalid(
            "expected a regular file, refusing links and special files",
        ));
    }
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid("file changed during open"));
    }
    Ok(Some(file))
}

pub(super) enum Candidate {
    Missing,
    Invalid(String),
    Foreign,
    Valid(Record),
}

pub(super) fn candidate(path: &Path) -> io::Result<Candidate> {
    let Some(file) = open_regular(path)? else {
        return Ok(Candidate::Missing);
    };
    if file.metadata()?.len() > MAX_BYTES as u64 {
        return Ok(Candidate::Invalid("oversized metadata".into()));
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    // A JSON primary may share the name with a stale binary backup. Likewise
    // a split or hybrid primary is a different layout, not a failed save.
    if matches!(
        bytes.iter().find(|b| !b.is_ascii_whitespace()),
        Some(b'{' | b'[')
    ) {
        return Ok(Candidate::Foreign);
    }
    Ok(match decode_part(&bytes) {
        Ok(record) => Candidate::Valid(record),
        Err(e) if e.kind() == ErrorKind::Unsupported => Candidate::Foreign,
        Err(e) => Candidate::Invalid(e.to_string()),
    })
}

pub(super) fn select(
    primary: Candidate,
    backup: Candidate,
) -> io::Result<(Record, LoadedMetSource, OtherCopy)> {
    use Candidate::*;
    use LoadedMetSource::{Backup, Primary};
    match (primary, backup) {
        (Valid(mut current), Valid(previous)) => {
            let other = if current.file_size() != previous.file_size()
                || current.file_hash != previous.file_hash
            {
                OtherCopy::DifferentFile
            } else if current.part_hashes.is_empty() && !previous.part_hashes.is_empty() {
                // Decoding already checked the count, sentinel and hashset root.
                current.part_hashes = previous.part_hashes;
                OtherCopy::SuppliedHashset
            } else {
                OtherCopy::SameFile
            };
            Ok((current, Primary, other))
        }
        (Valid(r), Missing) => Ok((r, Primary, OtherCopy::Missing)),
        (Valid(r), Invalid(reason)) => Ok((r, Primary, OtherCopy::Invalid(reason))),
        (Valid(r), Foreign) => Ok((r, Primary, OtherCopy::Invalid("foreign backup".into()))),
        (Missing, Valid(r)) => Ok((r, Backup, OtherCopy::Missing)),
        (Invalid(reason), Valid(r)) => Ok((r, Backup, OtherCopy::Invalid(reason))),
        (Foreign, _) => Err(invalid(
            "native or unsupported primary, refusing legacy fallback",
        )),
        (Missing, Missing) => Err(io::Error::new(
            ErrorKind::NotFound,
            "missing primary and backup",
        )),
        _ => Err(invalid("no valid iMule metadata copy")),
    }
}

pub(in crate::download) fn slot_name(path: &Path) -> io::Result<&str> {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| {
            n.strip_suffix(".part.met")
                .or_else(|| n.strip_suffix(".part.met.bak"))
        })
        .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| invalid("expected a numbered .part.met or .part.met.bak path"))
}

/// Inspect a numbered path ending in .part.met or .part.met.bak, always trying
/// the primary first. This performs blocking disk I/O and hashing. Call from a
/// blocking worker in async programs. Keep both clients stopped during inspection.
pub fn recover_part(path: &Path) -> io::Result<RecoveredPart> {
    let slot = slot_name(path)?;
    let primary = candidate(&path.with_file_name(format!("{slot}.part.met")))?;
    let backup = candidate(&path.with_file_name(format!("{slot}.part.met.bak")))?;
    let (record, source, other_copy) = select(primary, backup)?;
    reconcile(
        &path.with_file_name(format!("{slot}.part")),
        record,
        source,
        other_copy,
    )
}

pub(super) fn reconcile(
    path: &Path,
    mut record: Record,
    source: LoadedMetSource,
    other_copy: OtherCopy,
) -> io::Result<RecoveredPart> {
    let mut payload = open_regular(path)?;
    let before = payload.as_ref().map(File::metadata).transpose()?;
    let payload_len = before.as_ref().map(fs::Metadata::len);
    let mut gaps = record.missing_ranges().to_vec();
    let len = payload_len.unwrap_or_default();
    if len < record.file_size() {
        gaps.push(ByteRange {
            start: len,
            end: record.file_size() - 1,
        });
        merge_ranges(&mut gaps);
    }
    let mut verification = Verification::default();
    if let (Some(file), Some(before)) = (&mut payload, before) {
        verify(file, &record, &mut gaps, &mut verification, None)?;
        let after = file.metadata()?;
        if after.len() != before.len() || after.modified().ok() != before.modified().ok() {
            return Err(invalid("payload changed during verification"));
        }
    }
    record.set_missing_ranges(&gaps)?;
    Ok(RecoveredPart {
        source,
        other_copy,
        payload_len,
        record,
        verification,
    })
}

pub(super) fn verify(
    file: &mut (impl Read + Seek),
    record: &Record,
    gaps: &mut Vec<ByteRange>,
    report: &mut Verification,
    touched: Option<ByteRange>,
) -> io::Result<()> {
    let size = record.file_size();
    // With no part hashes, a gapless payload can still be verified as a whole.
    // This also handles the extra empty digest at exact multiples of PART.
    if size >= PART && record.part_hashes.is_empty() && gaps.is_empty() {
        let id = hash_exact(file, 0, size, |r| hash::file_id(r))?;
        if id == record.file_hash {
            report.verified_bytes = size;
        } else {
            report.whole_file_mismatch = true;
            gaps.push(ByteRange {
                start: 0,
                end: size - 1,
            });
        }
        return Ok(());
    }

    let mut missing = gaps.iter().peekable();
    let mut bad = Vec::new();
    let first = touched.map_or(0, |r| r.start / PART);
    let last = touched.map_or((size - 1) / PART, |r| r.end / PART);
    for index in first..=last {
        let start = index * PART;
        let end = (start + PART).min(size) - 1;
        while missing.peek().is_some_and(|gap| gap.end < start) {
            missing.next();
        }
        if missing.peek().is_some_and(|gap| gap.start <= end) {
            continue;
        }
        let expected = if size < PART {
            record.file_hash
        } else if let Some(hash) = record.part_hashes.get(index as usize) {
            *hash
        } else {
            report.unchecked_parts.push(index);
            continue;
        };
        let len = end - start + 1;
        if hash_exact(file, start, len, |r| md4::digest_reader(r))? == expected {
            report.verified_bytes += len;
        } else {
            report.corrupt_parts.push(index);
            bad.push(ByteRange { start, end });
        }
    }
    if !bad.is_empty() {
        gaps.extend(bad);
        merge_ranges(gaps);
    }
    Ok(())
}

fn hash_exact<R: Read + Seek>(
    file: &mut R,
    start: u64,
    len: u64,
    digest: impl FnOnce(&mut io::Take<&mut R>) -> io::Result<[u8; 16]>,
) -> io::Result<[u8; 16]> {
    file.seek(SeekFrom::Start(start))?;
    let mut reader = file.take(len);
    let hash = digest(&mut reader)?;
    if reader.limit() != 0 {
        return Err(io::Error::new(
            ErrorKind::UnexpectedEof,
            "payload shortened during verification",
        ));
    }
    Ok(hash)
}

#[cfg(test)]
mod tests;
