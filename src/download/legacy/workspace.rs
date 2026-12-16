//! Writable recovery is restricted to disposable directories created here.
//! Callers must stop other clients and use a private, trusted parent directory.
mod atomic;
mod transfer;

use super::recovery::{Candidate, candidate, open_regular, reconcile, select, slot_name};
use super::{OtherCopy, Record, RecoveredPart, decode_part, encode_part, invalid};
use crate::single_instance::SingleInstanceLock;
use atomic::{Pending, copy_prefix, nonce, sync_dir};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const MARKER: &str = ".rust-mule-recovery.json";
const LOCK: &str = "rust-mule.lock";
const MAX_MANIFEST: u64 = 1024 * 1024;

pub(crate) fn check_native_directory(dir: &Path) -> io::Result<()> {
    match fs::symlink_metadata(dir.join(MARKER)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Err(invalid(
            "legacy recovery directory cannot be used for native storage",
        )),
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Identity {
    hash: [u8; 16],
    size: u64,
}

impl From<&Record> for Identity {
    fn from(record: &Record) -> Self {
        Self {
            hash: record.file_hash,
            size: record.file_size(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u8,
    id: u64,
    slots: BTreeMap<String, Identity>,
}

impl Manifest {
    fn read(dir: &Path) -> io::Result<Self> {
        let file = open_regular(&dir.join(MARKER))?
            .ok_or_else(|| invalid("not a staged recovery directory"))?;
        let mut bytes = Vec::new();
        file.take(MAX_MANIFEST + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_MANIFEST {
            return Err(invalid("oversized recovery manifest"));
        }
        let manifest: Self = serde_json::from_slice(&bytes)
            .map_err(|_| invalid("invalid or unfinished recovery directory"))?;
        if manifest.version != 1
            || manifest.slots.is_empty()
            || manifest
                .slots
                .keys()
                .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(invalid("unsupported or invalid recovery manifest"));
        }
        Ok(manifest)
    }
}

/// Holds the same advisory lock as rust-mule for its entire lifetime.
/// All operations are blocking. Each metadata replacement is atomic per file.
#[derive(Debug)]
pub struct LegacyWorkspace {
    root: PathBuf,
    manifest: Manifest,
    _lock: SingleInstanceLock,
}

impl LegacyWorkspace {
    /// Create a new directory, copy the numbered payloads and optional seed
    /// sidecars, then rehash the copies. No source file is opened for writing.
    pub fn stage(destination: &Path, sources: &[PathBuf]) -> io::Result<Self> {
        if sources.is_empty() {
            return Err(invalid("no downloads to stage"));
        }
        let name = destination
            .file_name()
            .ok_or_else(|| invalid("expected a new directory name"))?;
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()?;
        let root = parent.join(name);
        let mut inputs = BTreeMap::new();
        for path in sources {
            let slot = slot_name(path)?;
            let source_dir = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
                .canonicalize()?;
            if root.starts_with(&source_dir) {
                return Err(invalid("destination must be outside the source directory"));
            }
            if inputs.insert(slot, path).is_some() {
                return Err(invalid("duplicate recovery slot"));
            }
        }
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&root)?;
        let lock = acquire(&root)?;
        sync_dir(&parent)?;
        // An interrupted stage is never writable. Only the final rename
        // replaces this incomplete marker with a usable manifest.
        let marker = root.join(MARKER);
        Pending::bytes(&marker, b"")?.publish()?;
        let mut manifest = Manifest {
            version: 1,
            id: nonce()?,
            slots: BTreeMap::new(),
        };
        for (slot, input) in inputs {
            let primary = candidate(&input.with_file_name(format!("{slot}.part.met")))?;
            let backup = candidate(&input.with_file_name(format!("{slot}.part.met.bak")))?;
            let (record, source, other) = select(primary, backup)?;
            check_names(&record)?;
            let payload = root.join(format!("{slot}.part"));
            copy_prefix(
                &input.with_file_name(format!("{slot}.part")),
                &payload,
                record.file_size(),
                false,
            )?;
            let seeds = format!("{slot}.part.met.seeds");
            copy_prefix(
                &input.with_file_name(&seeds),
                &root.join(&seeds),
                u64::MAX,
                true,
            )?;
            let mut result = reconcile(&payload, record, source, other)?;
            stamp(&payload, &mut result.record)?;
            let bytes = validated_bytes(&result.record)?;
            // Seed both copies from the actual reconciled payload, never
            // copy an invalid or unrelated backup from the source.
            Pending::bytes(&root.join(format!("{slot}.part.met.bak")), &bytes)?.publish()?;
            Pending::bytes(&root.join(format!("{slot}.part.met")), &bytes)?.publish()?;
            manifest
                .slots
                .insert(slot.to_owned(), Identity::from(&result.record));
        }
        let json = serde_json::to_vec(&manifest)?;
        if json.len() as u64 > MAX_MANIFEST {
            return Err(invalid("too many staged slots"));
        }
        Pending::bytes(&marker, &json)?.publish()?;
        Ok(Self {
            root,
            manifest,
            _lock: lock,
        })
    }

    /// Reopen only an explicitly staged workspace. Never create a lock file in
    /// an unmarked source directory.
    pub fn open(directory: &Path) -> io::Result<Self> {
        if !fs::symlink_metadata(directory)?.is_dir() {
            return Err(invalid("expected regular recovery directory"));
        }
        let root = directory.canonicalize()?;
        let manifest = Manifest::read(&root)?;
        if !fs::symlink_metadata(root.join(LOCK))?.is_file() {
            return Err(invalid("invalid workspace lock"));
        }
        let lock = acquire(&root)?;
        if Manifest::read(&root)? != manifest {
            return Err(invalid("workspace changed during open"));
        }
        Ok(Self {
            root,
            manifest,
            _lock: lock,
        })
    }

    pub fn slots(&self) -> impl Iterator<Item = &str> {
        self.manifest.slots.keys().map(String::as_str)
    }

    /// Persist only corrections derived from this slot's own payload and
    /// validated metadata. Never accept user-supplied completion claims.
    pub fn repair(&mut self, slot: &str) -> io::Result<RecoveredPart> {
        self.repair_with(slot, || Ok(()))
    }

    fn repair_with(
        &mut self,
        slot: &str,
        before_commit: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<RecoveredPart> {
        self.edit(
            slot,
            |payload, result| {
                let expected_size = result.record.file_size();
                let len = open_regular(payload)?
                    .map(|f| f.metadata())
                    .transpose()?
                    .map(|m| m.len());
                if len.is_none_or(|n| n > expected_size) {
                    copy_prefix(payload, payload, expected_size, false)?;
                }
                reconcile(payload, result.record, result.source, result.other_copy)
            },
            before_commit,
        )
    }

    // The download actor serializes edits and holds the workspace lock
    // across blocking tasks, including during shutdown.
    fn edit(
        &self,
        slot: &str,
        apply: impl FnOnce(&Path, RecoveredPart) -> io::Result<RecoveredPart>,
        before_commit: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<RecoveredPart> {
        let expected = self
            .manifest
            .slots
            .get(slot)
            .ok_or_else(|| invalid("slot not in workspace"))?;
        if Manifest::read(&self.root)? != self.manifest {
            return Err(invalid("workspace changed since open"));
        }
        let primary_path = self.root.join(format!("{slot}.part.met"));
        let backup_path = self.root.join(format!("{slot}.part.met.bak"));
        let primary = candidate(&primary_path)?;
        let backup = candidate(&backup_path)?;
        for copy in [&primary, &backup] {
            match copy {
                Candidate::Foreign => return Err(invalid("refusing to replace foreign metadata")),
                Candidate::Valid(r) if Identity::from(r) != *expected => {
                    return Err(invalid("staged file identity changed"));
                }
                _ => {}
            }
        }
        let previous = match &primary {
            Candidate::Valid(r) => Some(encode_part(r)?),
            _ => None,
        };
        let good_backup = matches!(backup, Candidate::Valid(_));
        let (record, source, other) = select(primary, backup)?;
        check_names(&record)?;
        let payload = self.root.join(format!("{slot}.part"));
        let mut result = apply(
            &payload,
            RecoveredPart {
                source,
                other_copy: other,
                record,
                payload_len: None,
                verification: Default::default(),
            },
        )?;
        stamp(&payload, &mut result.record)?;
        let bytes = validated_bytes(&result.record)?;
        if previous.as_ref() == Some(&bytes) {
            if !good_backup {
                Pending::bytes(&backup_path, &bytes)?.publish()?;
            }
            return Ok(result);
        }
        let next = Pending::bytes(&primary_path, &bytes)?;
        // Preserve a backup that supplied the only validated hashset. A crash
        // before publication must not leave two copies without part hashes.
        if let Some(old) = previous
            && result.other_copy != OtherCopy::SuppliedHashset
        {
            // The old primary remains visible until the backup is durable.
            Pending::bytes(&backup_path, &old)?.publish()?;
        }
        // When recovering from .bak, never replace the only good copy.
        before_commit()?;
        next.publish()?;
        Ok(result)
    }
}

fn acquire(dir: &Path) -> io::Result<SingleInstanceLock> {
    SingleInstanceLock::acquire(dir.join(LOCK)).map_err(io::Error::other)
}

fn stamp(payload: &Path, record: &mut Record) -> io::Result<()> {
    let modified = fs::metadata(payload)?.modified()?;
    record.modified = modified
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|age| age.as_secs().try_into().ok())
        .ok_or_else(|| invalid("payload timestamp outside iMule range"))?;
    Ok(())
}

fn validated_bytes(record: &Record) -> io::Result<Vec<u8>> {
    let bytes = encode_part(record)?;
    if decode_part(&bytes)? != *record {
        return Err(invalid("metadata round-trip mismatch"));
    }
    Ok(bytes)
}

// Older versions may save more than one name tag. A receiving client might
// choose a different one, so check every name before producing writable data.
fn check_names(record: &Record) -> io::Result<()> {
    let mut reader = super::Reader(&record.tags[1..]);
    while !reader.0.is_empty() {
        if let (super::NAME, super::Value::Text(raw)) = reader.tag()? {
            let name = std::str::from_utf8(raw)
                .map_err(|_| invalid("invalid filename"))?
                .trim_start_matches('\u{feff}');
            if matches!(name, "" | "." | "..")
                || name.contains(['/', '\\', ':'])
                || name.chars().any(char::is_control)
            {
                return Err(invalid("unsafe filename in legacy metadata"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
