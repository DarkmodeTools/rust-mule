//! Blocking operations for the single download actor. Only received bytes
//! close a durable gap. Reservations never enter the legacy file.
use super::{Identity, LegacyWorkspace, Manifest, Pending, Record, invalid, open_regular, stamp};
use crate::download::legacy::{KnownMet, MAX_BYTES, STATUS, TRANSFERRED, recovery::verify};
use crate::download::{ByteRange, hash, store::subtract_range};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

impl LegacyWorkspace {
    // On platforms without a stable link count, detach any pre-existing
    // hard links once, before the actor accepts writes to the private copy.
    #[cfg(not(unix))]
    pub(in crate::download) fn detach_payload(&self, slot: &str) -> io::Result<()> {
        let id = self
            .manifest
            .slots
            .get(slot)
            .ok_or_else(|| invalid("unknown slot"))?;
        let path = self.root.join(format!("{slot}.part"));
        super::copy_prefix(&path, &path, id.size, false)
    }

    /// A new hashset can identify damage in previously unchecked parts.
    /// Persist the hashes and corrected gaps in one metadata replacement.
    pub(in crate::download) fn install_hashset(
        &self,
        slot: &str,
        parts: Vec<[u8; 16]>,
    ) -> io::Result<Vec<ByteRange>> {
        let saved = self.edit(
            slot,
            |path, mut current| {
                let record = &mut current.record;
                if parts.is_empty()
                    || !record.part_hashes.is_empty()
                    || !hash::valid_parts(record.file_hash, record.file_size(), &parts)
                {
                    return Err(invalid("unexpected or invalid iMule hashset"));
                }
                record.part_hashes = parts;
                let mut checked =
                    super::reconcile(path, current.record, current.source, current.other_copy)?;
                let available = checked.available_bytes();
                checked.record.set_counter(TRANSFERRED, available)?;
                Ok(checked)
            },
            || Ok(()),
        )?;
        Ok(saved.record.missing_ranges().to_vec())
    }

    pub(in crate::download) fn set_paused(&self, slot: &str, paused: bool) -> io::Result<()> {
        self.edit(
            slot,
            |_, mut current| {
                current.record.set_counter(STATUS, u64::from(paused))?;
                Ok(current)
            },
            || Ok(()),
        )?;
        Ok(())
    }

    pub(in crate::download) fn receive(
        &self,
        slot: &str,
        expected_gaps: &[ByteRange],
        block: ByteRange,
        bytes: &[u8],
    ) -> io::Result<Vec<ByteRange>> {
        let saved = self.edit(
            slot,
            |path, mut current| {
                let record = &mut current.record;
                let mut persisted = record.missing_ranges().to_vec();
                crate::download::store::merge_ranges(&mut persisted);
                if record.paused()?
                    || persisted != expected_gaps
                    || block.end < block.start
                    || !expected_gaps
                        .iter()
                        .any(|r| r.start <= block.start && block.end <= r.end)
                    || block.end - block.start + 1 != bytes.len() as u64
                {
                    return Err(invalid("block disagrees with staged gaps or status"));
                }
                let mut gaps = subtract_range(expected_gaps, block.start, block.end);
                // Check that a fragmented gap map and transfer counter fit
                // before writing even to a currently missing range.
                record.set_missing_ranges(&gaps)?;
                record.set_counter(TRANSFERRED, available(record))?;
                let input = open_regular(path)?.ok_or_else(|| invalid("missing staged payload"))?;
                let len = input.metadata()?.len();
                if len > record.file_size()
                    || (len < record.file_size()
                        && expected_gaps
                            .last()
                            .is_none_or(|r| r.start > len || r.end != record.file_size() - 1))
                {
                    return Err(invalid("staged length changed, restart to repair"));
                }
                drop(input);
                let mut payload = File::options().read(true).write(true).open(path)?;
                #[cfg(unix)]
                if std::os::unix::fs::MetadataExt::nlink(&payload.metadata()?) != 1 {
                    return Err(invalid("refusing to write a linked payload"));
                }
                payload.seek(SeekFrom::Start(block.start))?;
                payload.write_all(bytes)?;
                payload.sync_all()?;
                verify(
                    &mut payload,
                    record,
                    &mut gaps,
                    &mut current.verification,
                    Some(block),
                )?;
                if record.missing_ranges() != gaps {
                    record.set_missing_ranges(&gaps)?;
                    record.set_counter(TRANSFERRED, available(record))?;
                }
                Ok(current)
            },
            || Ok(()),
        )?;
        Ok(saved.record.missing_ranges().to_vec())
    }

    pub(in crate::download) fn known(&self) -> io::Result<KnownMet> {
        let Some(file) = open_regular(&self.root.join("known.met"))? else {
            return Ok(KnownMet {
                large_files: false,
                records: Vec::new(),
            });
        };
        let mut bytes = Vec::new();
        file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
        KnownMet::decode(&bytes)
    }

    // The workspace keeps its verified payload. Publish a separate, verified
    // copy, then record it. After interruption an existing output is rechecked.
    pub(in crate::download) fn publish_download(
        &self,
        slot: &str,
        target: &Path,
        existing: bool,
    ) -> io::Result<()> {
        if Manifest::read(&self.root)? != self.manifest {
            return Err(invalid("workspace changed since open"));
        }
        let id = self
            .manifest
            .slots
            .get(slot)
            .ok_or_else(|| invalid("unknown slot"))?;
        let mut known = self.known()?;
        let source = self.root.join(format!("{slot}.part"));
        let mut payload = checked_file(&source, id)?;
        if hash::file_id(&mut payload)? != id.hash {
            return Err(invalid("staged file failed final eD2k verification"));
        }
        let pending = if existing {
            None
        } else {
            payload.rewind()?;
            Some(Pending::prepare(target, |out| {
                if io::copy(&mut payload.take(id.size), out)? != id.size {
                    return Err(invalid("short staged file"));
                }
                Ok(())
            })?)
        };
        let path = pending.as_ref().map_or(target, Pending::path);
        let output = checked_file(path, id)?;
        let name = target
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| invalid("invalid destination name"))?;
        let mut entry = Record::new(0, id.hash, name, id.size, &[])?;
        if hash::file_id_with_parts(output, |part| entry.part_hashes.push(part))? != id.hash {
            return Err(invalid("incoming file failed eD2k verification"));
        }
        stamp(path, &mut entry)?;
        let index = if known.records.iter().any(|r| Identity::from(r) == *id) {
            None
        } else {
            known.records.push(entry);
            Some(Pending::bytes(
                &self.root.join("known.met"),
                &known.encode()?,
            )?)
        };
        if let Some(copy) = pending {
            copy.publish_new()?;
        }
        if let Some(index) = index {
            index.publish()?;
        }
        Ok(())
    }
}

fn checked_file(path: &Path, id: &Identity) -> io::Result<File> {
    let file = open_regular(path)?.ok_or_else(|| invalid("missing file during completion"))?;
    if file.metadata()?.len() != id.size {
        return Err(invalid("file size changed during completion"));
    }
    Ok(file)
}

fn available(record: &Record) -> u64 {
    record.file_size()
        - record
            .missing_ranges()
            .iter()
            .map(|g| g.end - g.start + 1)
            .sum::<u64>()
}
