//! Publish one file by renaming a fully written sibling. Never truncate or
//! unlink an existing target. Leftover temporary names are never inputs.
use super::{invalid, open_regular};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

pub(super) fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    // std does not provide a portable directory flush on Windows.
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

pub(super) fn nonce() -> io::Result<u64> {
    let mut bytes = [0; 8];
    getrandom::getrandom(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(u64::from_le_bytes(bytes))
}

pub(super) struct Pending {
    path: PathBuf,
    target: PathBuf,
    published: bool,
}

impl Pending {
    pub(super) fn prepare(
        target: &Path,
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<Self> {
        let path = target.with_file_name(format!(".rust-mule-{:016x}.tmp", nonce()?));
        let mut options = File::options();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&path)?;
        let pending = Self {
            path,
            target: target.to_owned(),
            published: false,
        };
        let result = write(&mut file).and_then(|_| file.sync_all());
        drop(file);
        result?;
        Ok(pending)
    }

    pub(super) fn bytes(target: &Path, bytes: &[u8]) -> io::Result<Self> {
        Self::prepare(target, |file| file.write_all(bytes))
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    // A concurrent arrival at the final name must survive. The temporary
    // link is removed by Drop even if syncing the directory fails.
    pub(super) fn publish_new(self) -> io::Result<()> {
        fs::hard_link(&self.path, &self.target)?;
        sync_dir(
            self.target
                .parent()
                .ok_or_else(|| invalid("missing output directory"))?,
        )
    }

    pub(super) fn publish(mut self) -> io::Result<()> {
        // Refuse special files even though rename normally replaces a symlink.
        drop(open_regular(&self.target)?);
        fs::rename(&self.path, &self.target)?;
        self.published = true;
        sync_dir(
            self.target
                .parent()
                .ok_or_else(|| invalid("missing output directory"))?,
        )
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.published {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Copy through independent file handles, including for a repair that must
/// shorten a staged payload. This never writes through a hard link.
pub(super) fn copy_prefix(
    source: &Path,
    target: &Path,
    limit: u64,
    optional: bool,
) -> io::Result<()> {
    let Some(mut input) = open_regular(source)? else {
        if optional {
            return Ok(());
        }
        return Pending::bytes(target, &[])?.publish();
    };
    let before = input.metadata()?;
    let len = before.len().min(limit);
    let pending = Pending::prepare(target, |out| {
        if io::copy(&mut Read::by_ref(&mut input).take(len), out)? != len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "source shortened while copying",
            ));
        }
        Ok(())
    })?;
    let after = input.metadata()?;
    if before.len() != after.len() || before.modified().ok() != after.modified().ok() {
        return Err(invalid("source changed while copying"));
    }
    drop(input);
    pending.publish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_temp_write_leaves_the_published_file_untouched() {
        let root = std::env::temp_dir().join(format!("imule-atomic-{:x}", nonce().unwrap()));
        fs::create_dir(&root).unwrap();
        let target = root.join("001.part.met");
        fs::write(&target, b"intact").unwrap();
        let result = Pending::prepare(&target, |out| {
            out.write_all(b"incomplete")?;
            Err(io::Error::other("simulated disk full"))
        });
        assert!(result.is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        assert_eq!(fs::read(&target).unwrap(), b"intact");
        fs::remove_dir_all(root).unwrap();
    }
}
