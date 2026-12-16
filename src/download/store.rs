use crate::download::errors::DownloadStoreError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub type Result<T> = std::result::Result<T, DownloadStoreError>;

// iMule/eMule part.met versions are 0xE0/0xE2. We keep the same default marker
// in our metadata model while using a Rust-native serialized structure.
pub const PART_MET_VERSION: u8 = 0xE0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteRange {
    pub start: u64,
    pub end: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartState {
    Queued,
    Downloading,
    Paused,
    Completing,
    Completed,
    Cancelled,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartMet {
    pub version: u8,
    pub part_number: u16,
    pub file_name: String,
    pub file_size: u64,
    pub file_hash_md4_hex: String,
    pub state: PartState,
    pub downloaded_bytes: u64,
    #[serde(default)]
    pub missing_ranges: Vec<ByteRange>,
    #[serde(default)]
    pub inflight_ranges: Vec<ByteRange>,
    #[serde(default)]
    pub retry_count: u32,
    #[serde(default)]
    pub last_error: Option<String>,
    pub created_unix_secs: u64,
    pub updated_unix_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownMetEntry {
    pub file_name: String,
    pub file_size: u64,
    pub file_hash_md4_hex: String,
    pub completed_unix_secs: u64,
}

pub(super) fn subtract_range(ranges: &[ByteRange], start: u64, end: u64) -> Vec<ByteRange> {
    let mut out = Vec::new();
    for r in ranges.iter().copied() {
        if end < r.start || start > r.end {
            out.push(r);
            continue;
        }
        if start > r.start {
            out.push(ByteRange {
                start: r.start,
                end: start - 1,
            });
        }
        if end < r.end {
            out.push(ByteRange {
                start: end + 1,
                end: r.end,
            });
        }
    }
    out
}

pub(super) fn merge_ranges(ranges: &mut Vec<ByteRange>) {
    if ranges.is_empty() {
        return;
    }
    ranges.sort_by_key(|r| (r.start, r.end));
    let mut merged = Vec::with_capacity(ranges.len());
    let mut cur = ranges[0];
    for r in ranges.iter().copied().skip(1) {
        if r.start <= cur.end.saturating_add(1) {
            cur.end = cur.end.max(r.end);
        } else {
            merged.push(cur);
            cur = r;
        }
    }
    merged.push(cur);
    *ranges = merged;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadedMetSource {
    Primary,
    Backup,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveredDownload {
    pub met_path: PathBuf,
    pub part_path: PathBuf,
    pub met: PartMet,
    pub source: LoadedMetSource,
}

pub fn met_path_for_part(download_dir: &Path, part_number: u16) -> PathBuf {
    download_dir.join(format!("{part_number:03}.part.met"))
}

pub fn part_path_for_part(download_dir: &Path, part_number: u16) -> PathBuf {
    download_dir.join(format!("{part_number:03}.part"))
}

pub async fn allocate_next_part_number(download_dir: &Path) -> Result<u16> {
    let mut used = std::collections::BTreeSet::<u16>::new();
    let mut rd =
        tokio::fs::read_dir(download_dir)
            .await
            .map_err(|source| DownloadStoreError::ReadDir {
                path: download_dir.to_path_buf(),
                source,
            })?;
    while let Some(entry) = rd
        .next_entry()
        .await
        .map_err(|source| DownloadStoreError::ReadDir {
            path: download_dir.to_path_buf(),
            source,
        })?
    {
        if let Some(num) = parse_part_number(&entry.path()) {
            used.insert(num);
        }
    }

    for n in 1..=u16::MAX {
        if !used.contains(&n) {
            return Ok(n);
        }
    }
    Err(DownloadStoreError::WriteFile {
        path: download_dir.to_path_buf(),
        source: std::io::Error::other("no free part number available"),
    })
}

// Inspect a bounded prefix before JSON parsing, fallback, quarantine or replacement.
// Neither the extension nor a JSON version field identifies a native file.
async fn native_present(path: &Path) -> Result<bool> {
    use tokio::io::AsyncReadExt;
    let io = |source| DownloadStoreError::ReadFile {
        path: path.to_owned(),
        source,
    };
    let foreign = || DownloadStoreError::ForeignMetadata {
        path: path.to_owned(),
    };
    let meta = match tokio::fs::symlink_metadata(path).await {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(io(e)),
    };
    if !meta.is_file() {
        return Err(foreign());
    }
    let mut file = tokio::fs::File::open(path).await.map_err(io)?.take(4096);
    let mut buf = [0; 512];
    loop {
        let n = file.read(&mut buf).await.map_err(io)?;
        if n == 0 {
            return Err(foreign());
        }
        if let Some(b) = buf[..n].iter().find(|b| !b.is_ascii_whitespace()) {
            return match b {
                b'{' | b'[' => Ok(true),
                _ => Err(foreign()),
            };
        }
    }
}

// A legacy primary with a stale JSON backup (or the reverse) must never
// enter the active queue. Completion and cancellation delete both files.
pub(super) async fn check_native_part(path: &Path) -> Result<()> {
    native_present(path).await?;
    native_present(&backup_path(path)).await?;
    native_present(&tmp_path(path)).await?;
    Ok(())
}

pub(super) async fn native_known_path(path: &Path) -> Result<PathBuf> {
    let mut alternate = path.as_os_str().to_owned();
    alternate.push(".json");
    let alternate = PathBuf::from(alternate);
    match native_present(path).await {
        Ok(true) => return Ok(path.to_owned()),
        Ok(false) => {
            if !native_present(&alternate).await? {
                return Ok(path.to_owned());
            }
        }
        Err(DownloadStoreError::ForeignMetadata { .. }) => {
            native_present(&alternate).await?;
        }
        Err(e) => return Err(e),
    }
    tracing::warn!(path=%alternate.display(), "using separate native known-file index");
    Ok(alternate)
}

pub async fn save_part_met(path: &Path, met: &PartMet) -> Result<()> {
    check_native_part(path).await?;
    let bytes = serde_json::to_vec_pretty(met)
        .map_err(|source| DownloadStoreError::Serialize { source })?;

    // Do not replace the last good backup with a malformed JSON primary.
    let copy_primary = match load_part_met(path).await {
        Ok(_) => true,
        Err(DownloadStoreError::ParseMet { .. }) => false,
        Err(DownloadStoreError::ReadFile { source, .. })
            if source.kind() == std::io::ErrorKind::NotFound =>
        {
            false
        }
        Err(err) => return Err(err),
    };
    if copy_primary {
        let bak = backup_path(path);
        tokio::fs::copy(path, &bak)
            .await
            .map_err(|source| DownloadStoreError::Copy {
                from: path.to_path_buf(),
                to: bak,
                source,
            })?;
    }

    let tmp = tmp_path(path);
    tokio::fs::write(&tmp, &bytes)
        .await
        .map_err(|source| DownloadStoreError::WriteFile {
            path: tmp.clone(),
            source,
        })?;
    tokio::fs::rename(&tmp, path)
        .await
        .map_err(|source| DownloadStoreError::Rename {
            from: tmp,
            to: path.to_path_buf(),
            source,
        })?;
    Ok(())
}

pub async fn load_part_met_with_fallback(path: &Path) -> Result<(PartMet, LoadedMetSource)> {
    check_native_part(path).await?;
    match load_part_met(path).await {
        Ok(met) => Ok((met, LoadedMetSource::Primary)),
        Err(primary_err) => {
            let bak = backup_path(path);
            if bak.exists() {
                match load_part_met(&bak).await {
                    Ok(met) => Ok((met, LoadedMetSource::Backup)),
                    Err(_) => Err(primary_err),
                }
            } else {
                Err(primary_err)
            }
        }
    }
}

pub async fn scan_recoverable_downloads(download_dir: &Path) -> Result<Vec<RecoveredDownload>> {
    let mut out = Vec::new();
    let mut rd =
        tokio::fs::read_dir(download_dir)
            .await
            .map_err(|source| DownloadStoreError::ReadDir {
                path: download_dir.to_path_buf(),
                source,
            })?;

    while let Some(entry) = rd
        .next_entry()
        .await
        .map_err(|source| DownloadStoreError::ReadDir {
            path: download_dir.to_path_buf(),
            source,
        })?
    {
        let path = entry.path();
        if !is_primary_part_met_file(&path) {
            continue;
        }

        match load_part_met_with_fallback(&path).await {
            Ok((met, source)) => {
                out.push(RecoveredDownload {
                    part_path: part_path_from_met_path(&path),
                    met_path: path,
                    met,
                    source,
                });
            }
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "failed to recover part metadata");
            }
        }
    }
    out.sort_by_key(|r| r.met.part_number);
    Ok(out)
}

pub async fn load_known_met_entries(path: &Path) -> Result<Vec<KnownMetEntry>> {
    if !native_present(path).await? {
        return Ok(Vec::new());
    }
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|source| DownloadStoreError::ReadFile {
            path: path.to_path_buf(),
            source,
        })?;
    serde_json::from_slice(&bytes).map_err(|source| DownloadStoreError::ParseKnown {
        path: path.to_path_buf(),
        source,
    })
}

pub async fn append_known_met_entry(path: &Path, entry: KnownMetEntry) -> Result<bool> {
    let mut entry = entry;
    entry.file_hash_md4_hex = entry.file_hash_md4_hex.to_ascii_lowercase();
    let mut entries = load_known_met_entries(path).await?;
    if entries.iter().any(|e| {
        e.file_size == entry.file_size
            && e.file_hash_md4_hex
                .eq_ignore_ascii_case(&entry.file_hash_md4_hex)
    }) {
        return Ok(false);
    }
    entries.push(entry);
    save_known_met_entries(path, &entries).await?;
    Ok(true)
}

async fn save_known_met_entries(path: &Path, entries: &[KnownMetEntry]) -> Result<()> {
    native_present(path).await?;
    native_present(&tmp_path(path)).await?;
    let bytes = serde_json::to_vec_pretty(entries)
        .map_err(|source| DownloadStoreError::Serialize { source })?;
    let tmp = tmp_path(path);
    tokio::fs::write(&tmp, &bytes)
        .await
        .map_err(|source| DownloadStoreError::WriteFile {
            path: tmp.clone(),
            source,
        })?;
    tokio::fs::rename(&tmp, path)
        .await
        .map_err(|source| DownloadStoreError::Rename {
            from: tmp,
            to: path.to_path_buf(),
            source,
        })?;
    Ok(())
}

fn is_primary_part_met_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.ends_with(".part.met")
}

fn parse_part_number(path: &Path) -> Option<u16> {
    let name = path.file_name()?.to_str()?;
    // A backup, seed file or interrupted save still owns its slot.
    let (stem, suffix) = name.split_once(".part")?;
    if !suffix.is_empty() && suffix != ".met" && !suffix.starts_with(".met.") {
        return None;
    }
    if !stem.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    stem.parse::<u16>().ok()
}

fn part_path_from_met_path(path: &Path) -> PathBuf {
    let mut p = path.to_path_buf();
    if let Some(name) = path.file_name().and_then(|n| n.to_str())
        && let Some(stem) = name.strip_suffix(".part.met")
    {
        p.set_file_name(format!("{stem}.part"));
        return p;
    }
    p
}

fn backup_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(".bak");
    PathBuf::from(s)
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(".tmp");
    PathBuf::from(s)
}

async fn load_part_met(path: &Path) -> Result<PartMet> {
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|source| DownloadStoreError::ReadFile {
            path: path.to_path_buf(),
            source,
        })?;
    serde_json::from_slice(&bytes).map_err(|source| DownloadStoreError::ParseMet {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        p.push(format!("rust-mule-download-store-{tag}-{nanos}"));
        p
    }

    fn sample_met(part_number: u16) -> PartMet {
        PartMet {
            version: PART_MET_VERSION,
            part_number,
            file_name: format!("file-{part_number}.bin"),
            file_size: 12345,
            file_hash_md4_hex: "0123456789abcdef0123456789abcdef".to_string(),
            state: PartState::Queued,
            downloaded_bytes: 100,
            missing_ranges: vec![ByteRange {
                start: 100,
                end: 12344,
            }],
            inflight_ranges: Vec::new(),
            retry_count: 0,
            last_error: None,
            created_unix_secs: 1,
            updated_unix_secs: 2,
        }
    }

    #[tokio::test]
    async fn native_store_refuses_mixed_primaries_backups_and_temp_files() {
        let root = temp_dir("mixed");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("001.part.met");
        let bak = backup_path(&path);
        let tmp = tmp_path(&path);
        let met = sample_met(1);
        let json = serde_json::to_vec(&met).unwrap();
        for foreign in [&path, &bak, &tmp] {
            for candidate in [&path, &bak, &tmp] {
                std::fs::write(candidate, &json).unwrap();
            }
            let raw = [0xe0, 1, 2, 3];
            std::fs::write(foreign, raw).unwrap();
            assert!(scan_recoverable_downloads(&root).await.unwrap().is_empty());
            assert!(matches!(
                save_part_met(&path, &met).await,
                Err(DownloadStoreError::ForeignMetadata { .. })
            ));
            assert_eq!(std::fs::read(foreign).unwrap(), raw);
        }
        std::fs::write(root.join("002.part.met.bak"), [0xe2]).unwrap();
        std::fs::write(root.join("003.part.met.seeds"), [42]).unwrap();
        assert_eq!(allocate_next_part_number(&root).await.unwrap(), 4);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn known_index_keeps_foreign_primary_and_reuses_native_sibling() {
        let root = temp_dir("mixed-known");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("known.met");
        let alt = root.join("known.met.json");
        let bytes = [0x0f, 0, 0, 0, 0];
        std::fs::write(&path, bytes).unwrap();
        let entry = KnownMetEntry {
            file_name: "a".into(),
            file_size: 10,
            file_hash_md4_hex: "00".repeat(16),
            completed_unix_secs: 42,
        };
        assert!(append_known_met_entry(&path, entry.clone()).await.is_err());
        let selected = native_known_path(&path).await.unwrap();
        assert_eq!(selected, alt);
        append_known_met_entry(&selected, entry.clone())
            .await
            .unwrap();
        assert_eq!(load_known_met_entries(&alt).await.unwrap(), [entry]);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(native_known_path(&path).await.unwrap(), alt);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn save_and_load_part_met_roundtrip() {
        let root = temp_dir("roundtrip");
        tokio::fs::create_dir_all(&root).await.expect("mkdir");
        let path = root.join("001.part.met");

        let met = sample_met(1);
        save_part_met(&path, &met).await.expect("save");
        let (loaded, src) = load_part_met_with_fallback(&path).await.expect("load");
        assert_eq!(src, LoadedMetSource::Primary);
        assert_eq!(loaded, met);

        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn load_falls_back_to_backup_when_primary_is_corrupt() {
        let root = temp_dir("fallback");
        tokio::fs::create_dir_all(&root).await.expect("mkdir");
        let path = root.join("002.part.met");
        let bak = backup_path(&path);

        let met = sample_met(2);
        save_part_met(&bak, &met).await.expect("save bak");
        tokio::fs::write(&path, b"{not-json")
            .await
            .expect("write corrupt");

        let (loaded, src) = load_part_met_with_fallback(&path).await.expect("load");
        assert_eq!(src, LoadedMetSource::Backup);
        assert_eq!(loaded.part_number, 2);
        save_part_met(&path, &loaded).await.unwrap();
        assert_eq!(load_part_met(&bak).await.unwrap(), met);

        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn scan_recovers_primary_part_met_files_only() {
        let root = temp_dir("scan");
        tokio::fs::create_dir_all(&root).await.expect("mkdir");
        let met1 = sample_met(1);
        let met2 = sample_met(2);

        save_part_met(&root.join("001.part.met"), &met1)
            .await
            .expect("save 1");
        save_part_met(&root.join("002.part.met"), &met2)
            .await
            .expect("save 2");
        save_part_met(&root.join("skip.part.met.bak"), &sample_met(3))
            .await
            .expect("save bak");

        let recovered = scan_recoverable_downloads(&root).await.expect("scan");
        assert_eq!(recovered.len(), 2);
        assert_eq!(recovered[0].met.part_number, 1);
        assert_eq!(recovered[1].met.part_number, 2);
        assert_eq!(
            recovered[0]
                .part_path
                .file_name()
                .and_then(|n| n.to_str())
                .expect("name"),
            "001.part"
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn allocate_next_part_number_uses_lowest_free_slot() {
        let root = temp_dir("alloc");
        tokio::fs::create_dir_all(&root).await.expect("mkdir");
        tokio::fs::write(root.join("001.part.met"), b"{}")
            .await
            .expect("write 1");
        tokio::fs::write(root.join("003.part"), b"")
            .await
            .expect("write 3");

        let n = allocate_next_part_number(&root).await.expect("alloc");
        assert_eq!(n, 2);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn allocate_next_part_number_handles_four_digit_parts() {
        let root = temp_dir("alloc-4digit");
        tokio::fs::create_dir_all(&root).await.expect("mkdir");
        for part in 1..=1000u16 {
            tokio::fs::write(root.join(format!("{part}.part")), b"")
                .await
                .expect("write part");
        }

        let n = allocate_next_part_number(&root).await.expect("alloc");
        assert_eq!(n, 1001);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn append_known_met_entry_persists_and_deduplicates_by_hash_and_size() {
        let root = temp_dir("known-met");
        tokio::fs::create_dir_all(&root).await.expect("mkdir");
        let path = root.join("known.met");
        let entry = KnownMetEntry {
            file_name: "a.bin".to_string(),
            file_size: 10,
            file_hash_md4_hex: "0123456789abcdef0123456789abcdef".to_string(),
            completed_unix_secs: 1,
        };

        let inserted = append_known_met_entry(&path, entry.clone())
            .await
            .expect("append");
        assert!(inserted);
        let inserted_again = append_known_met_entry(
            &path,
            KnownMetEntry {
                file_hash_md4_hex: "0123456789ABCDEF0123456789ABCDEF".to_string(),
                ..entry
            },
        )
        .await
        .expect("append again");
        assert!(!inserted_again);

        let loaded = load_known_met_entries(&path).await.expect("load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].file_name, "a.bin");
        let _ = std::fs::remove_dir_all(root);
    }
}
