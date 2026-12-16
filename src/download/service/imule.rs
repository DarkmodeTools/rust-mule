//! Adapter for explicitly staged iMule downloads. Never pass their paths
//! to the native JSON writer, quarantine or cleanup code.
use super::*;
use crate::download::{
    PART_MET_VERSION,
    legacy::{LegacyWorkspace, slot_name},
};
use crate::kad::KadId;
use std::collections::HashSet;
use std::io;
use std::sync::Arc;

pub(super) type Workspace = Arc<LegacyWorkspace>;

pub(super) async fn open(root: PathBuf) -> Result<(Workspace, Vec<RecoveredDownload>)> {
    tokio::task::spawn_blocking(move || {
        let read_error = |source| DownloadStoreError::ReadDir {
            path: root.clone(),
            source,
        };
        let mut workspace = LegacyWorkspace::open(&root).map_err(read_error)?;
        let published: HashSet<_> = workspace
            .known()
            .map_err(read_error)?
            .records
            .into_iter()
            .map(|r| (r.file_hash, r.file_size()))
            .collect();
        let mut numbers = HashSet::new();
        let mut slots = Vec::new();
        for slot in workspace.slots() {
            let number = slot
                .parse::<u16>()
                .ok()
                .filter(|&n| n != 0 && numbers.insert(n))
                .ok_or_else(|| {
                    DownloadError::InvalidInput(format!("invalid or duplicate iMule slot {slot}"))
                })?;
            slots.push((slot.to_owned(), number));
        }
        let mut recovered = Vec::new();
        for (slot, part_number) in slots {
            let part = workspace.repair(&slot).map_err(read_error)?;
            let record = &part.record;
            let state = if part.complete_and_verified() {
                if published.contains(&(record.file_hash, record.file_size())) {
                    continue;
                }
                PartState::Completing
            } else if record.paused().map_err(read_error)? {
                PartState::Paused
            } else {
                PartState::Queued
            };
            #[cfg(not(unix))]
            if state != PartState::Completing {
                workspace.detach_payload(&slot).map_err(read_error)?;
            }
            let mut missing_ranges = record.missing_ranges().to_vec();
            merge_ranges(&mut missing_ranges);
            recovered.push(RecoveredDownload {
                met_path: root.join(format!("{slot}.part.met")),
                part_path: root.join(format!("{slot}.part")),
                source: part.source,
                met: PartMet {
                    version: PART_MET_VERSION,
                    part_number,
                    file_name: sanitize_download_file_name(record.file_name())?,
                    file_size: record.file_size(),
                    file_hash_md4_hex: KadId(record.file_hash).to_hex_lower(),
                    state,
                    downloaded_bytes: part.available_bytes(),
                    missing_ranges,
                    inflight_ranges: Vec::new(),
                    retry_count: 0,
                    last_error: None,
                    created_unix_secs: u64::from(record.modified),
                    updated_unix_secs: now_secs(),
                },
            });
        }
        Ok((Arc::new(workspace), recovered))
    })
    .await?
}

pub(super) async fn edit<T: Send + 'static>(
    workspace: &Workspace,
    met_path: &Path,
    apply: impl FnOnce(&LegacyWorkspace, &str) -> io::Result<T> + Send + 'static,
) -> Result<T> {
    let workspace = workspace.clone();
    let path = met_path.to_owned();
    tokio::task::spawn_blocking(move || {
        slot_name(&path)
            .and_then(|slot| apply(&workspace, slot))
            .map_err(|source| DownloadStoreError::WriteFile { path, source }.into())
    })
    .await?
}

pub(super) async fn receive(
    workspace: &Workspace,
    d: &ManagedDownload,
    block: BlockRange,
    data: Option<&[u8]>,
) -> Result<Vec<ByteRange>> {
    let bytes = data
        .ok_or_else(|| DownloadError::InvalidInput("iMule progress requires payload bytes".into()))?
        .to_vec();
    let mut gaps = d.met.missing_ranges.clone();
    gaps.extend_from_slice(&d.met.inflight_ranges);
    merge_ranges(&mut gaps);
    edit(workspace, &d.met_path, move |ws, slot| {
        ws.receive(
            slot,
            &gaps,
            ByteRange {
                start: block.start,
                end: block.end,
            },
            &bytes,
        )
    })
    .await
}

pub(super) async fn publish(
    workspace: &Workspace,
    d: &ManagedDownload,
    incoming: &Path,
) -> Result<()> {
    let m = &d.met;
    let existing = matching_incoming_file(
        incoming,
        &m.file_name,
        m.part_number,
        m.file_size,
        parse_hex_hash(&m.file_hash_md4_hex)?,
    )
    .await?;
    let found = existing.is_some();
    let target = match existing {
        Some(path) => path,
        None => unique_incoming_path(incoming, &m.file_name, m.part_number).await?,
    };
    edit(workspace, &d.met_path, move |ws, slot| {
        ws.publish_download(slot, &target, found)
    })
    .await
}
