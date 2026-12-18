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

pub(super) struct Opened {
    pub workspace: Workspace,
    pub needs_hashset: HashSet<u16>,
}

pub(super) async fn open(root: PathBuf) -> Result<(Opened, Vec<RecoveredDownload>)> {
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
        let mut needs_hashset = HashSet::new();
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
            if record.part_hashes.is_empty()
                && crate::download::hash::part_count(record.file_size()).is_some_and(|n| n > 0)
            {
                needs_hashset.insert(part_number);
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
        Ok((
            Opened {
                workspace: Arc::new(workspace),
                needs_hashset,
            },
            recovered,
        ))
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

// Keep hashset writes inside the actor. A stale session must not mutate
// another slot, a paused job, or a download that already has live leases.
pub(super) struct HashsetRequest {
    pub part_number: u16,
    pub id: [u8; 16],
    pub size: u64,
    pub parts: Option<Vec<[u8; 16]>>,
    pub reply: oneshot::Sender<Result<bool>>,
}

pub(super) async fn hashset_request(
    request: HashsetRequest,
    downloads: &mut std::collections::BTreeMap<u16, ManagedDownload>,
    legacy: &mut Option<Opened>,
) {
    let HashsetRequest {
        part_number,
        id,
        size,
        parts,
        reply,
    } = request;
    let result = async {
        let d = downloads
            .get_mut(&part_number)
            .ok_or(DownloadError::NotFound(part_number))?;
        if d.met.file_size != size
            || parse_hex_hash(&d.met.file_hash_md4_hex)? != id
            || !matches!(d.met.state, PartState::Queued | PartState::Downloading)
        {
            return Err(DownloadError::InvalidInput("file selection changed".into()));
        }
        let pending = legacy
            .as_mut()
            .filter(|opened| opened.needs_hashset.contains(&part_number));
        let Some(parts) = parts else {
            return Ok(pending.is_some());
        };
        let opened =
            pending.ok_or_else(|| DownloadError::InvalidInput("unsolicited hashset".into()))?;
        if !d.leases.is_empty() || !d.met.inflight_ranges.is_empty() {
            return Err(DownloadError::InvalidInput(
                "cannot install hashes during transfer".into(),
            ));
        }
        let mut gaps = edit(&opened.workspace, &d.met_path, move |ws, slot| {
            ws.install_hashset(slot, parts)
        })
        .await?;
        merge_ranges(&mut gaps);
        d.met.missing_ranges = gaps;
        d.met.downloaded_bytes = received_bytes(&d.met);
        d.met.updated_unix_secs = now_secs();
        opened.needs_hashset.remove(&part_number);
        Ok(false)
    }
    .await;
    let _ = reply.send(result);
}
