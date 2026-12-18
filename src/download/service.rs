mod imule;
use crate::config::DownloadStorage;
use crate::download::errors::{DownloadError, DownloadStoreError};
use crate::download::protocol;
use crate::download::store::{
    ByteRange, KnownMetEntry, PartMet, PartState, RecoveredDownload, allocate_next_part_number,
    append_known_met_entry, load_known_met_entries, merge_ranges, met_path_for_part,
    part_path_for_part, save_part_met, scan_recoverable_downloads, subtract_range,
};
use crate::transfer_rate::{RollingTransferRate, TransferRateSnapshot};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, watch};

pub type Result<T> = std::result::Result<T, DownloadError>;
pub(crate) const INFLIGHT_LEASE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RESERVE_BLOCKS_PER_CALL: usize = 128;
const MAX_INFLIGHT_LEASES_PER_PEER: usize = 32;
const MAX_INFLIGHT_LEASES_PER_DOWNLOAD: usize = 256;
const RETRY_BACKOFF_BASE_MS: u64 = 200;
const RETRY_BACKOFF_MAX_MS: u64 = 5_000;

#[derive(Debug, Clone)]
pub struct DownloadServiceConfig {
    pub download_dir: PathBuf,
    pub incoming_dir: PathBuf,
    pub known_met_path: PathBuf,
}

impl DownloadServiceConfig {
    pub fn from_data_dir(data_dir: &Path) -> Self {
        Self {
            download_dir: data_dir.join("download"),
            incoming_dir: data_dir.join("incoming"),
            known_met_path: data_dir.join("known.met"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadServiceStatus {
    pub running: bool,
    pub queue_len: usize,
    pub recovered_on_start: usize,
    pub reserve_calls_total: u64,
    pub reserve_granted_blocks_total: u64,
    pub reserve_denied_cooldown_total: u64,
    pub reserve_denied_peer_cap_total: u64,
    pub reserve_denied_download_cap_total: u64,
    pub reserve_denied_state_total: u64,
    pub reserve_empty_no_missing_total: u64,
    pub started_at: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadSummary {
    pub part_number: u16,
    pub file_name: String,
    pub file_hash_md4_hex: String,
    pub file_size: u64,
    pub state: PartState,
    pub downloaded_bytes: u64,
    pub rate_bps_5s: u64,
    pub rate_bps_30s: u64,
    pub progress_pct: u8,
    pub missing_ranges: usize,
    pub inflight_ranges: usize,
    pub retry_count: u32,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadDetail {
    pub summary: DownloadSummary,
    pub missing_ranges: Vec<ByteRange>,
    pub inflight_ranges: Vec<ByteRange>,
    pub created_unix_secs: u64,
    pub updated_unix_secs: u64,
}

#[derive(Debug, Clone)]
pub struct CreateDownloadRequest {
    pub file_name: String,
    pub file_size: u64,
    pub file_hash_md4_hex: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockRange {
    pub start: u64,
    pub end: u64,
}

#[derive(Debug, Clone)]
pub struct InboundPacket {
    pub opcode: u8,
    pub payload: Vec<u8>,
}

#[derive(Debug)]
pub enum DownloadCommand {
    Ping {
        reply: oneshot::Sender<()>,
    },
    RecoveredCount {
        reply: oneshot::Sender<usize>,
    },
    Status {
        reply: oneshot::Sender<DownloadServiceStatus>,
    },
    Snapshot {
        reply: oneshot::Sender<(DownloadServiceStatus, Vec<DownloadSummary>)>,
    },
    SnapshotDetailed {
        reply: oneshot::Sender<(DownloadServiceStatus, Vec<DownloadDetail>)>,
    },
    CreateDownload {
        req: CreateDownloadRequest,
        reply: oneshot::Sender<Result<DownloadSummary>>,
    },
    Pause {
        part_number: u16,
        reply: oneshot::Sender<Result<DownloadSummary>>,
    },
    Resume {
        part_number: u16,
        reply: oneshot::Sender<Result<DownloadSummary>>,
    },
    Cancel {
        part_number: u16,
        reply: oneshot::Sender<Result<DownloadSummary>>,
    },
    Delete {
        part_number: u16,
        reply: oneshot::Sender<Result<()>>,
    },
    List {
        reply: oneshot::Sender<Vec<DownloadSummary>>,
    },
    ReserveBlocks {
        part_number: u16,
        peer_id: String,
        max_blocks: usize,
        block_size: u64,
        reply: oneshot::Sender<Result<Vec<BlockRange>>>,
    },
    MarkBlockReceived {
        part_number: u16,
        peer_id: String,
        block: BlockRange,
        reply: oneshot::Sender<Result<DownloadSummary>>,
    },
    MarkBlockFailed {
        part_number: u16,
        peer_id: String,
        block: BlockRange,
        reason: String,
        reply: oneshot::Sender<Result<DownloadSummary>>,
    },
    PeerDisconnected {
        peer_id: String,
        reply: oneshot::Sender<Result<usize>>,
    },
    IngestInboundPacket {
        part_number: u16,
        peer_id: String,
        packet: InboundPacket,
        reply: oneshot::Sender<Result<DownloadSummary>>,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

#[derive(Clone)]
pub struct DownloadServiceHandle {
    tx: mpsc::Sender<DownloadCommand>,
    hashsets: Option<mpsc::Sender<imule::HashsetRequest>>,
}

impl DownloadServiceHandle {
    /// Query a staged slot, or install a solicited set before reserving bytes.
    /// Native downloads keep their whole-file verification path.
    pub(crate) async fn peer_hashset(
        &self,
        part_number: u16,
        id: [u8; 16],
        size: u64,
        parts: Option<Vec<[u8; 16]>>,
    ) -> Result<bool> {
        let Some(sender) = &self.hashsets else {
            return Ok(false);
        };
        let (reply, rx) = oneshot::channel();
        sender
            .send(imule::HashsetRequest {
                part_number,
                id,
                size,
                parts,
                reply,
            })
            .await
            .map_err(|_| DownloadError::ChannelClosed)?;
        rx.await.map_err(|_| DownloadError::ChannelClosed)?
    }

    pub async fn ping(&self) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(DownloadCommand::Ping { reply: tx })
            .await
            .map_err(|_| DownloadError::ChannelClosed)?;
        rx.await.map_err(|_| DownloadError::ChannelClosed)?;
        Ok(())
    }

    pub async fn shutdown(&self) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(DownloadCommand::Shutdown { reply: tx })
            .await
            .map_err(|_| DownloadError::ChannelClosed)?;
        rx.await.map_err(|_| DownloadError::ChannelClosed)?;
        Ok(())
    }

    pub async fn recovered_count(&self) -> Result<usize> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(DownloadCommand::RecoveredCount { reply: tx })
            .await
            .map_err(|_| DownloadError::ChannelClosed)?;
        rx.await.map_err(|_| DownloadError::ChannelClosed)
    }

    pub async fn status(&self) -> Result<DownloadServiceStatus> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(DownloadCommand::Status { reply: tx })
            .await
            .map_err(|_| DownloadError::ChannelClosed)?;
        rx.await.map_err(|_| DownloadError::ChannelClosed)
    }

    pub async fn snapshot(&self) -> Result<(DownloadServiceStatus, Vec<DownloadSummary>)> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(DownloadCommand::Snapshot { reply: tx })
            .await
            .map_err(|_| DownloadError::ChannelClosed)?;
        rx.await.map_err(|_| DownloadError::ChannelClosed)
    }

    pub async fn snapshot_detailed(&self) -> Result<(DownloadServiceStatus, Vec<DownloadDetail>)> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(DownloadCommand::SnapshotDetailed { reply: tx })
            .await
            .map_err(|_| DownloadError::ChannelClosed)?;
        rx.await.map_err(|_| DownloadError::ChannelClosed)
    }

    pub async fn create_download(&self, req: CreateDownloadRequest) -> Result<DownloadSummary> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(DownloadCommand::CreateDownload { req, reply: tx })
            .await
            .map_err(|_| DownloadError::ChannelClosed)?;
        rx.await.map_err(|_| DownloadError::ChannelClosed)?
    }

    pub async fn pause(&self, part_number: u16) -> Result<DownloadSummary> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(DownloadCommand::Pause {
                part_number,
                reply: tx,
            })
            .await
            .map_err(|_| DownloadError::ChannelClosed)?;
        rx.await.map_err(|_| DownloadError::ChannelClosed)?
    }

    pub async fn resume(&self, part_number: u16) -> Result<DownloadSummary> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(DownloadCommand::Resume {
                part_number,
                reply: tx,
            })
            .await
            .map_err(|_| DownloadError::ChannelClosed)?;
        rx.await.map_err(|_| DownloadError::ChannelClosed)?
    }

    pub async fn cancel(&self, part_number: u16) -> Result<DownloadSummary> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(DownloadCommand::Cancel {
                part_number,
                reply: tx,
            })
            .await
            .map_err(|_| DownloadError::ChannelClosed)?;
        rx.await.map_err(|_| DownloadError::ChannelClosed)?
    }

    pub async fn delete(&self, part_number: u16) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(DownloadCommand::Delete {
                part_number,
                reply: tx,
            })
            .await
            .map_err(|_| DownloadError::ChannelClosed)?;
        rx.await.map_err(|_| DownloadError::ChannelClosed)?
    }

    pub async fn list(&self) -> Result<Vec<DownloadSummary>> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(DownloadCommand::List { reply: tx })
            .await
            .map_err(|_| DownloadError::ChannelClosed)?;
        rx.await.map_err(|_| DownloadError::ChannelClosed)
    }

    pub async fn reserve_blocks(
        &self,
        part_number: u16,
        max_blocks: usize,
        block_size: u64,
    ) -> Result<Vec<BlockRange>> {
        self.reserve_blocks_for_peer(part_number, "local".to_string(), max_blocks, block_size)
            .await
    }

    pub async fn reserve_blocks_for_peer(
        &self,
        part_number: u16,
        peer_id: String,
        max_blocks: usize,
        block_size: u64,
    ) -> Result<Vec<BlockRange>> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(DownloadCommand::ReserveBlocks {
                part_number,
                peer_id,
                max_blocks,
                block_size,
                reply: tx,
            })
            .await
            .map_err(|_| DownloadError::ChannelClosed)?;
        rx.await.map_err(|_| DownloadError::ChannelClosed)?
    }

    pub async fn mark_block_received(
        &self,
        part_number: u16,
        block: BlockRange,
    ) -> Result<DownloadSummary> {
        self.mark_block_received_by_peer(part_number, "local".to_string(), block)
            .await
    }

    pub async fn mark_block_received_by_peer(
        &self,
        part_number: u16,
        peer_id: String,
        block: BlockRange,
    ) -> Result<DownloadSummary> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(DownloadCommand::MarkBlockReceived {
                part_number,
                peer_id,
                block,
                reply: tx,
            })
            .await
            .map_err(|_| DownloadError::ChannelClosed)?;
        rx.await.map_err(|_| DownloadError::ChannelClosed)?
    }

    pub async fn mark_block_failed(
        &self,
        part_number: u16,
        block: BlockRange,
        reason: String,
    ) -> Result<DownloadSummary> {
        self.mark_block_failed_by_peer(part_number, "local".to_string(), block, reason)
            .await
    }

    pub async fn mark_block_failed_by_peer(
        &self,
        part_number: u16,
        peer_id: String,
        block: BlockRange,
        reason: String,
    ) -> Result<DownloadSummary> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(DownloadCommand::MarkBlockFailed {
                part_number,
                peer_id,
                block,
                reason,
                reply: tx,
            })
            .await
            .map_err(|_| DownloadError::ChannelClosed)?;
        rx.await.map_err(|_| DownloadError::ChannelClosed)?
    }

    pub async fn peer_disconnected(&self, peer_id: String) -> Result<usize> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(DownloadCommand::PeerDisconnected { peer_id, reply: tx })
            .await
            .map_err(|_| DownloadError::ChannelClosed)?;
        rx.await.map_err(|_| DownloadError::ChannelClosed)?
    }

    pub async fn ingest_inbound_packet(
        &self,
        part_number: u16,
        peer_id: String,
        packet: InboundPacket,
    ) -> Result<DownloadSummary> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(DownloadCommand::IngestInboundPacket {
                part_number,
                peer_id,
                packet,
                reply: tx,
            })
            .await
            .map_err(|_| DownloadError::ChannelClosed)?;
        rx.await.map_err(|_| DownloadError::ChannelClosed)?
    }

    #[cfg(test)]
    pub fn test_handle() -> Self {
        let (tx, rx) = mpsc::channel::<DownloadCommand>(64);
        tokio::spawn(async move {
            let mut rx = rx;
            while let Some(cmd) = rx.recv().await {
                match cmd {
                    DownloadCommand::Ping { reply } => {
                        let _ = reply.send(());
                    }
                    DownloadCommand::RecoveredCount { reply } => {
                        let _ = reply.send(0);
                    }
                    DownloadCommand::Status { reply } => {
                        let _ = reply.send(DownloadServiceStatus {
                            running: false,
                            queue_len: 0,
                            recovered_on_start: 0,
                            reserve_calls_total: 0,
                            reserve_granted_blocks_total: 0,
                            reserve_denied_cooldown_total: 0,
                            reserve_denied_peer_cap_total: 0,
                            reserve_denied_download_cap_total: 0,
                            reserve_denied_state_total: 0,
                            reserve_empty_no_missing_total: 0,
                            started_at: Instant::now(),
                        });
                    }
                    DownloadCommand::Snapshot { reply } => {
                        let _ = reply.send((
                            DownloadServiceStatus {
                                running: false,
                                queue_len: 0,
                                recovered_on_start: 0,
                                reserve_calls_total: 0,
                                reserve_granted_blocks_total: 0,
                                reserve_denied_cooldown_total: 0,
                                reserve_denied_peer_cap_total: 0,
                                reserve_denied_download_cap_total: 0,
                                reserve_denied_state_total: 0,
                                reserve_empty_no_missing_total: 0,
                                started_at: Instant::now(),
                            },
                            Vec::new(),
                        ));
                    }
                    DownloadCommand::SnapshotDetailed { reply } => {
                        let _ = reply.send((
                            DownloadServiceStatus {
                                running: false,
                                queue_len: 0,
                                recovered_on_start: 0,
                                reserve_calls_total: 0,
                                reserve_granted_blocks_total: 0,
                                reserve_denied_cooldown_total: 0,
                                reserve_denied_peer_cap_total: 0,
                                reserve_denied_download_cap_total: 0,
                                reserve_denied_state_total: 0,
                                reserve_empty_no_missing_total: 0,
                                started_at: Instant::now(),
                            },
                            Vec::new(),
                        ));
                    }
                    DownloadCommand::CreateDownload { reply, .. } => {
                        let _ = reply.send(Err(DownloadError::ChannelClosed));
                    }
                    DownloadCommand::Pause { reply, .. } => {
                        let _ = reply.send(Err(DownloadError::ChannelClosed));
                    }
                    DownloadCommand::Resume { reply, .. } => {
                        let _ = reply.send(Err(DownloadError::ChannelClosed));
                    }
                    DownloadCommand::Cancel { reply, .. } => {
                        let _ = reply.send(Err(DownloadError::ChannelClosed));
                    }
                    DownloadCommand::Delete { reply, .. } => {
                        let _ = reply.send(Err(DownloadError::ChannelClosed));
                    }
                    DownloadCommand::List { reply } => {
                        let _ = reply.send(Vec::new());
                    }
                    DownloadCommand::ReserveBlocks { reply, .. } => {
                        let _ = reply.send(Err(DownloadError::ChannelClosed));
                    }
                    DownloadCommand::MarkBlockReceived { reply, .. } => {
                        let _ = reply.send(Err(DownloadError::ChannelClosed));
                    }
                    DownloadCommand::MarkBlockFailed { reply, .. } => {
                        let _ = reply.send(Err(DownloadError::ChannelClosed));
                    }
                    DownloadCommand::PeerDisconnected { reply, .. } => {
                        let _ = reply.send(Err(DownloadError::ChannelClosed));
                    }
                    DownloadCommand::IngestInboundPacket { reply, .. } => {
                        let _ = reply.send(Err(DownloadError::ChannelClosed));
                    }
                    DownloadCommand::Shutdown { reply } => {
                        let _ = reply.send(());
                        break;
                    }
                }
            }
        });
        Self { tx, hashsets: None }
    }
}

type RunningService = (
    DownloadServiceHandle,
    watch::Receiver<DownloadServiceStatus>,
    tokio::task::JoinHandle<Result<()>>,
);

pub async fn start_for_storage(data_dir: &Path, mode: DownloadStorage) -> Result<RunningService> {
    let mut cfg = DownloadServiceConfig::from_data_dir(data_dir);
    match mode {
        DownloadStorage::Native => start_service(cfg).await,
        DownloadStorage::Imule => {
            cfg.download_dir = data_dir.join("imule");
            cfg.known_met_path = cfg.download_dir.join("known.met");
            let (workspace, recovered) = imule::open(cfg.download_dir.clone()).await?;
            ensure_dirs(&cfg).await?;
            let incoming = tokio::fs::symlink_metadata(&cfg.incoming_dir)
                .await
                .map_err(|source| DownloadStoreError::ReadDir {
                    path: cfg.incoming_dir.clone(),
                    source,
                })?;
            if !incoming.is_dir() {
                return Err(DownloadError::InvalidInput(
                    "iMule requires a regular incoming directory".into(),
                ));
            }
            Ok(launch(cfg, recovered, Some(workspace)))
        }
    }
}

pub async fn start_service(mut cfg: DownloadServiceConfig) -> Result<RunningService> {
    for dir in std::iter::once(cfg.download_dir.as_path()).chain(cfg.known_met_path.parent()) {
        super::legacy::check_native_directory(dir).map_err(|source| {
            DownloadStoreError::ReadDir {
                path: dir.to_owned(),
                source,
            }
        })?;
    }
    ensure_dirs(&cfg).await?;
    cfg.known_met_path = super::store::native_known_path(&cfg.known_met_path).await?;
    let recovered = scan_recoverable_downloads(&cfg.download_dir).await?;
    Ok(launch(cfg, recovered, None))
}

fn launch(
    cfg: DownloadServiceConfig,
    recovered: Vec<RecoveredDownload>,
    legacy: Option<imule::Opened>,
) -> RunningService {
    let recovered_count = recovered.len();
    let (tx, rx) = mpsc::channel(128);
    let started_at = Instant::now();
    let (status_tx, status_rx) = watch::channel(DownloadServiceStatus {
        running: true,
        queue_len: recovered_count,
        recovered_on_start: recovered_count,
        reserve_calls_total: 0,
        reserve_granted_blocks_total: 0,
        reserve_denied_cooldown_total: 0,
        reserve_denied_peer_cap_total: 0,
        reserve_denied_download_cap_total: 0,
        reserve_denied_state_total: 0,
        reserve_empty_no_missing_total: 0,
        started_at,
    });
    let (hash_tx, hash_rx) = mpsc::channel(2);
    let hashsets = legacy.is_some().then_some(hash_tx);
    let join = tokio::spawn(run_service(
        rx, status_tx, started_at, recovered, cfg, legacy, hash_rx,
    ));
    (DownloadServiceHandle { tx, hashsets }, status_rx, join)
}

async fn ensure_dirs(cfg: &DownloadServiceConfig) -> Result<()> {
    tokio::fs::create_dir_all(&cfg.download_dir)
        .await
        .map_err(|source| DownloadStoreError::EnsureDir {
            path: cfg.download_dir.clone(),
            source,
        })?;
    tokio::fs::create_dir_all(&cfg.incoming_dir)
        .await
        .map_err(|source| DownloadStoreError::EnsureDir {
            path: cfg.incoming_dir.clone(),
            source,
        })?;
    Ok(())
}

async fn run_service(
    mut rx: mpsc::Receiver<DownloadCommand>,
    status_tx: watch::Sender<DownloadServiceStatus>,
    started_at: Instant,
    recovered: Vec<RecoveredDownload>,
    cfg: DownloadServiceConfig,
    mut legacy: Option<imule::Opened>,
    mut hash_rx: mpsc::Receiver<imule::HashsetRequest>,
) -> Result<()> {
    let DownloadServiceConfig {
        download_dir,
        incoming_dir,
        known_met_path,
    } = cfg;
    let mut downloads = std::collections::BTreeMap::<u16, ManagedDownload>::new();
    for r in recovered {
        let mut met = r.met;
        // In-flight ranges are not safe to resume blindly after restart. Put them
        // back into missing ranges and clear in-flight state.
        if !met.inflight_ranges.is_empty() {
            met.missing_ranges
                .extend(met.inflight_ranges.iter().copied());
            merge_ranges(&mut met.missing_ranges);
            met.inflight_ranges.clear();
            if met.state == PartState::Downloading {
                met.state = PartState::Queued;
            }
        }
        downloads.insert(
            met.part_number,
            ManagedDownload {
                legacy: legacy.as_ref().map(|opened| opened.workspace.clone()),
                met_path: r.met_path,
                part_path: r.part_path,
                met,
                transfer_rate: RollingTransferRate::default(),
                leases: Vec::new(),
                cooldown_until: None,
            },
        );
    }
    let recovered_on_start = downloads.len();
    let mut known_keys = if legacy.is_some() {
        Default::default()
    } else {
        load_known_keys_resilient(&known_met_path).await?
    };
    let mut pipeline_stats = DownloadPipelineStats::default();
    let mut timeout_tick = tokio::time::interval(Duration::from_secs(1));
    timeout_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            Some(request) = hash_rx.recv(), if legacy.is_some() => {
                imule::hashset_request(request,&mut downloads,&mut legacy).await;
            }
            _ = timeout_tick.tick() => {
                let changed = process_timeouts(&mut downloads).await?;
                let finalized = finalize_completed_downloads(
                    &mut downloads,
                    &incoming_dir,
                    &known_met_path,
                    &mut known_keys,
                )
                .await?;
                if changed {
                    publish_status(
                        &status_tx,
                        started_at,
                        downloads.len(),
                        recovered_on_start,
                        pipeline_stats,
                    );
                }
                if finalized {
                    publish_status(
                        &status_tx,
                        started_at,
                        downloads.len(),
                        recovered_on_start,
                        pipeline_stats,
                    );
                }
            }
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { break; };
                match cmd {
                    DownloadCommand::Ping { reply } => {
                        let _ = reply.send(());
                    }
                    DownloadCommand::RecoveredCount { reply } => {
                        let _ = reply.send(recovered_on_start);
                    }
                    DownloadCommand::Status { reply } => {
                        let _ = reply.send(make_status(
                            true,
                            downloads.len(),
                            recovered_on_start,
                            started_at,
                            pipeline_stats,
                        ));
                    }
                    DownloadCommand::Snapshot { reply } => {
                        let _ = reply.send((
                            make_status(
                                true,
                                downloads.len(),
                                recovered_on_start,
                                started_at,
                                pipeline_stats,
                            ),
                            list_summaries(&mut downloads),
                        ));
                    }
                    DownloadCommand::SnapshotDetailed { reply } => {
                        let _ = reply.send((
                            make_status(
                                true,
                                downloads.len(),
                                recovered_on_start,
                                started_at,
                                pipeline_stats,
                            ),
                            list_details(&mut downloads),
                        ));
                    }
                    DownloadCommand::CreateDownload { req, reply } => {
                        if legacy.is_some() {
                            let _ = reply.send(Err(DownloadError::InvalidInput(
                                "staged iMule downloads support only pause and resume".into(),
                            )));
                            continue;
                        }
                        let result = create_download(&mut downloads, &download_dir, req).await;
                        let _ = try_finalize_completed_downloads(
                            &mut downloads,
                            &incoming_dir,
                            &known_met_path,
                            &mut known_keys,
                        )
                        .await;
                        publish_status(
                            &status_tx,
                            started_at,
                            downloads.len(),
                            recovered_on_start,
                            pipeline_stats,
                        );
                        let _ = reply.send(result);
                    }
                    DownloadCommand::Pause { part_number, reply } => {
                        let result = set_state(
                            &mut downloads,
                            part_number,
                            PartState::Paused,
                            &[PartState::Queued, PartState::Downloading],
                        )
                        .await;
                        let _ = try_finalize_completed_downloads(
                            &mut downloads,
                            &incoming_dir,
                            &known_met_path,
                            &mut known_keys,
                        )
                        .await;
                        publish_status(
                            &status_tx,
                            started_at,
                            downloads.len(),
                            recovered_on_start,
                            pipeline_stats,
                        );
                        let _ = reply.send(result);
                    }
                    DownloadCommand::Resume { part_number, reply } => {
                        let result = set_state(
                            &mut downloads,
                            part_number,
                            PartState::Queued,
                            &[PartState::Paused],
                        )
                        .await;
                        let _ = try_finalize_completed_downloads(
                            &mut downloads,
                            &incoming_dir,
                            &known_met_path,
                            &mut known_keys,
                        )
                        .await;
                        publish_status(
                            &status_tx,
                            started_at,
                            downloads.len(),
                            recovered_on_start,
                            pipeline_stats,
                        );
                        let _ = reply.send(result);
                    }
                    DownloadCommand::Cancel { part_number, reply } => {
                        if legacy.is_some() {
                            let _ = reply.send(Err(DownloadError::InvalidInput(
                                "staged iMule downloads support only pause and resume".into(),
                            )));
                            continue;
                        }
                        let result = set_state(
                            &mut downloads,
                            part_number,
                            PartState::Cancelled,
                            &[PartState::Queued, PartState::Paused, PartState::Downloading],
                        )
                        .await;
                        let _ = try_finalize_completed_downloads(
                            &mut downloads,
                            &incoming_dir,
                            &known_met_path,
                            &mut known_keys,
                        )
                        .await;
                        publish_status(
                            &status_tx,
                            started_at,
                            downloads.len(),
                            recovered_on_start,
                            pipeline_stats,
                        );
                        let _ = reply.send(result);
                    }
                    DownloadCommand::Delete { part_number, reply } => {
                        if legacy.is_some() {
                            let _ = reply.send(Err(DownloadError::InvalidInput(
                                "staged iMule downloads support only pause and resume".into(),
                            )));
                            continue;
                        }
                        let result = delete_download(&mut downloads, part_number).await;
                        let _ = try_finalize_completed_downloads(
                            &mut downloads,
                            &incoming_dir,
                            &known_met_path,
                            &mut known_keys,
                        )
                        .await;
                        publish_status(
                            &status_tx,
                            started_at,
                            downloads.len(),
                            recovered_on_start,
                            pipeline_stats,
                        );
                        let _ = reply.send(result);
                    }
                    DownloadCommand::List { reply } => {
                        let _ = reply.send(list_summaries(&mut downloads));
                    }
                    DownloadCommand::ReserveBlocks {
                        part_number,
                        peer_id,
                        max_blocks,
                        block_size,
                        reply,
                    } => {
                        let result =
                            reserve_blocks(
                                &mut downloads,
                                &mut pipeline_stats,
                                part_number,
                                peer_id,
                                max_blocks,
                                block_size,
                            )
                            .await;
                        let _ = try_finalize_completed_downloads(
                            &mut downloads,
                            &incoming_dir,
                            &known_met_path,
                            &mut known_keys,
                        )
                        .await;
                        publish_status(
                            &status_tx,
                            started_at,
                            downloads.len(),
                            recovered_on_start,
                            pipeline_stats,
                        );
                        let _ = reply.send(result);
                    }
                    DownloadCommand::MarkBlockReceived {
                        part_number,
                        peer_id,
                        block,
                        reply,
                    } => {
                        let result = mark_block_received(&mut downloads, part_number, &peer_id, block, None).await;
                        let _ = try_finalize_completed_downloads(
                            &mut downloads,
                            &incoming_dir,
                            &known_met_path,
                            &mut known_keys,
                        )
                        .await;
                        publish_status(
                            &status_tx,
                            started_at,
                            downloads.len(),
                            recovered_on_start,
                            pipeline_stats,
                        );
                        let _ = reply.send(completion_result(result, &downloads));
                    }
                    DownloadCommand::MarkBlockFailed {
                        part_number,
                        peer_id,
                        block,
                        reason,
                        reply,
                    } => {
                        let result = mark_block_failed(&mut downloads, part_number, &peer_id, block, reason).await;
                        let _ = try_finalize_completed_downloads(
                            &mut downloads,
                            &incoming_dir,
                            &known_met_path,
                            &mut known_keys,
                        )
                        .await;
                        publish_status(
                            &status_tx,
                            started_at,
                            downloads.len(),
                            recovered_on_start,
                            pipeline_stats,
                        );
                        let _ = reply.send(result);
                    }
                    DownloadCommand::PeerDisconnected { peer_id, reply } => {
                        let result = peer_disconnected(&mut downloads, &peer_id).await;
                        let _ = try_finalize_completed_downloads(
                            &mut downloads,
                            &incoming_dir,
                            &known_met_path,
                            &mut known_keys,
                        )
                        .await;
                        publish_status(
                            &status_tx,
                            started_at,
                            downloads.len(),
                            recovered_on_start,
                            pipeline_stats,
                        );
                        let _ = reply.send(result);
                    }
                    DownloadCommand::IngestInboundPacket { part_number, peer_id, packet, reply } => {
                        let result = ingest_inbound_packet(&mut downloads, part_number, &peer_id, packet).await;
                        let _ = try_finalize_completed_downloads(
                            &mut downloads,
                            &incoming_dir,
                            &known_met_path,
                            &mut known_keys,
                        )
                        .await;
                        publish_status(
                            &status_tx,
                            started_at,
                            downloads.len(),
                            recovered_on_start,
                            pipeline_stats,
                        );
                        let _ = reply.send(completion_result(result, &downloads));
                    }
                    DownloadCommand::Shutdown { reply } => {
                        let _ = reply.send(());
                        let _ = status_tx.send(make_status(
                            false,
                            downloads.len(),
                            recovered_on_start,
                            started_at,
                            pipeline_stats,
                        ));
                        return Ok(());
                    }
                }
            }
        }
    }

    let _ = status_tx.send(make_status(
        false,
        downloads.len(),
        recovered_on_start,
        started_at,
        pipeline_stats,
    ));
    Ok(())
}

#[derive(Debug, Clone)]
struct ManagedDownload {
    legacy: Option<imule::Workspace>,
    met_path: PathBuf,
    part_path: PathBuf,
    met: PartMet,
    transfer_rate: RollingTransferRate,
    leases: Vec<InflightLease>,
    cooldown_until: Option<tokio::time::Instant>,
}

#[derive(Debug, Clone)]
struct InflightLease {
    range: BlockRange,
    peer_id: String,
    deadline: Instant,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct DownloadPipelineStats {
    reserve_calls_total: u64,
    reserve_granted_blocks_total: u64,
    reserve_denied_cooldown_total: u64,
    reserve_denied_peer_cap_total: u64,
    reserve_denied_download_cap_total: u64,
    reserve_denied_state_total: u64,
    reserve_empty_no_missing_total: u64,
}

fn list_summaries(
    downloads: &mut std::collections::BTreeMap<u16, ManagedDownload>,
) -> Vec<DownloadSummary> {
    downloads.values_mut().map(summary_from_download).collect()
}

fn list_details(
    downloads: &mut std::collections::BTreeMap<u16, ManagedDownload>,
) -> Vec<DownloadDetail> {
    downloads.values_mut().map(detail_from_download).collect()
}

fn summary_from_download(d: &mut ManagedDownload) -> DownloadSummary {
    let progress = d
        .met
        .downloaded_bytes
        .saturating_mul(100)
        .checked_div(d.met.file_size)
        .unwrap_or(0)
        .min(100) as u8;
    let TransferRateSnapshot {
        rate_bps_5s,
        rate_bps_30s,
    } = d.transfer_rate.snapshot();
    DownloadSummary {
        part_number: d.met.part_number,
        file_name: d.met.file_name.clone(),
        file_hash_md4_hex: d.met.file_hash_md4_hex.clone(),
        file_size: d.met.file_size,
        state: d.met.state,
        downloaded_bytes: d.met.downloaded_bytes,
        rate_bps_5s,
        rate_bps_30s,
        progress_pct: progress,
        missing_ranges: d.met.missing_ranges.len(),
        inflight_ranges: d.met.inflight_ranges.len(),
        retry_count: d.met.retry_count,
        last_error: d.met.last_error.clone(),
    }
}

fn detail_from_download(d: &mut ManagedDownload) -> DownloadDetail {
    DownloadDetail {
        summary: summary_from_download(d),
        missing_ranges: d.met.missing_ranges.clone(),
        inflight_ranges: d.met.inflight_ranges.clone(),
        created_unix_secs: d.met.created_unix_secs,
        updated_unix_secs: d.met.updated_unix_secs,
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn retry_backoff_delay(retry_count: u32) -> Duration {
    let shift = retry_count.saturating_sub(1).min(6);
    let factor = 1u64 << shift;
    Duration::from_millis((RETRY_BACKOFF_BASE_MS * factor).min(RETRY_BACKOFF_MAX_MS))
}

async fn create_download(
    downloads: &mut std::collections::BTreeMap<u16, ManagedDownload>,
    download_dir: &Path,
    req: CreateDownloadRequest,
) -> Result<DownloadSummary> {
    let safe_file_name = sanitize_download_file_name(&req.file_name)?;
    if req.file_size == 0 {
        return Err(DownloadError::InvalidInput(
            "file_size must be > 0".to_string(),
        ));
    }

    let part_number = allocate_next_part_number(download_dir).await?;
    let met_path = met_path_for_part(download_dir, part_number);
    let part_path = part_path_for_part(download_dir, part_number);
    let mut file = tokio::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&part_path)
        .await
        .map_err(|source| DownloadStoreError::WriteFile {
            path: part_path.clone(),
            source,
        })?;
    tokio::io::AsyncWriteExt::flush(&mut file)
        .await
        .map_err(|source| DownloadStoreError::WriteFile {
            path: part_path.clone(),
            source,
        })?;
    file.set_len(req.file_size)
        .await
        .map_err(|source| DownloadStoreError::WriteFile {
            path: part_path.clone(),
            source,
        })?;

    let ts = now_secs();
    let met = PartMet {
        version: crate::download::store::PART_MET_VERSION,
        part_number,
        file_name: safe_file_name,
        file_size: req.file_size,
        file_hash_md4_hex: req.file_hash_md4_hex,
        state: PartState::Queued,
        downloaded_bytes: 0,
        missing_ranges: vec![ByteRange {
            start: 0,
            end: req.file_size - 1,
        }],
        inflight_ranges: Vec::new(),
        retry_count: 0,
        last_error: None,
        created_unix_secs: ts,
        updated_unix_secs: ts,
    };
    save_part_met(&met_path, &met).await?;
    downloads.insert(
        part_number,
        ManagedDownload {
            legacy: None,
            met_path,
            part_path,
            met: met.clone(),
            transfer_rate: RollingTransferRate::default(),
            leases: Vec::new(),
            cooldown_until: None,
        },
    );
    Ok(summary_from_download(
        downloads.get_mut(&part_number).expect("inserted"),
    ))
}

// Legacy leases and retry timers are transient. Only durable gap and
// pause changes go through the workspace writer.
async fn save_native(d: &ManagedDownload) -> Result<()> {
    if d.legacy.is_none() {
        save_part_met(&d.met_path, &d.met).await?;
    }
    Ok(())
}

async fn set_state(
    downloads: &mut std::collections::BTreeMap<u16, ManagedDownload>,
    part_number: u16,
    next: PartState,
    allowed_prev: &[PartState],
) -> Result<DownloadSummary> {
    let d = downloads
        .get_mut(&part_number)
        .ok_or(DownloadError::NotFound(part_number))?;
    let prev = d.met.state;
    if !allowed_prev.contains(&prev) {
        return Err(DownloadError::InvalidTransition {
            part_number,
            from: prev,
            to: next,
        });
    }
    if let Some(ws) = &d.legacy {
        imule::edit(ws, &d.met_path, move |workspace, slot| {
            workspace.set_paused(slot, next == PartState::Paused)
        })
        .await?;
    }
    d.met.state = next;
    d.met.updated_unix_secs = now_secs();
    save_native(d).await?;
    Ok(summary_from_download(d))
}

async fn reserve_blocks(
    downloads: &mut std::collections::BTreeMap<u16, ManagedDownload>,
    pipeline_stats: &mut DownloadPipelineStats,
    part_number: u16,
    peer_id: String,
    max_blocks: usize,
    block_size: u64,
) -> Result<Vec<BlockRange>> {
    if max_blocks == 0 {
        return Ok(Vec::new());
    }
    if max_blocks > MAX_RESERVE_BLOCKS_PER_CALL {
        return Err(DownloadError::InvalidInput(format!(
            "max_blocks must be <= {MAX_RESERVE_BLOCKS_PER_CALL}"
        )));
    }
    if block_size == 0 {
        return Err(DownloadError::InvalidInput(
            "block_size must be > 0".to_string(),
        ));
    }

    let d = downloads
        .get_mut(&part_number)
        .ok_or(DownloadError::NotFound(part_number))?;
    pipeline_stats.reserve_calls_total = pipeline_stats.reserve_calls_total.saturating_add(1);
    if let Some(until) = d.cooldown_until {
        if tokio::time::Instant::now() < until {
            pipeline_stats.reserve_denied_cooldown_total = pipeline_stats
                .reserve_denied_cooldown_total
                .saturating_add(1);
            return Ok(Vec::new());
        }
        d.cooldown_until = None;
    }
    match d.met.state {
        PartState::Queued | PartState::Downloading => {}
        other => {
            pipeline_stats.reserve_denied_state_total =
                pipeline_stats.reserve_denied_state_total.saturating_add(1);
            return Err(DownloadError::InvalidTransition {
                part_number,
                from: other,
                to: PartState::Downloading,
            });
        }
    }

    let peer_leases = d.leases.iter().filter(|l| l.peer_id == peer_id).count();
    if peer_leases >= MAX_INFLIGHT_LEASES_PER_PEER {
        pipeline_stats.reserve_denied_peer_cap_total = pipeline_stats
            .reserve_denied_peer_cap_total
            .saturating_add(1);
        return Ok(Vec::new());
    }
    if d.leases.len() >= MAX_INFLIGHT_LEASES_PER_DOWNLOAD {
        pipeline_stats.reserve_denied_download_cap_total = pipeline_stats
            .reserve_denied_download_cap_total
            .saturating_add(1);
        return Ok(Vec::new());
    }
    let budget = max_blocks
        .min(MAX_INFLIGHT_LEASES_PER_PEER - peer_leases)
        .min(MAX_INFLIGHT_LEASES_PER_DOWNLOAD - d.leases.len());

    let mut out = Vec::new();
    let deadline = Instant::now() + INFLIGHT_LEASE_TIMEOUT;
    for _ in 0..budget {
        let Some(first) = d.met.missing_ranges.first().copied() else {
            break;
        };
        let len = first.end.saturating_sub(first.start) + 1;
        let take = len.min(block_size);
        let block = BlockRange {
            start: first.start,
            end: first.start + take - 1,
        };
        d.met.missing_ranges = subtract_range(&d.met.missing_ranges, block.start, block.end);
        d.met.inflight_ranges.push(ByteRange {
            start: block.start,
            end: block.end,
        });
        d.leases.push(InflightLease {
            range: block,
            peer_id: peer_id.clone(),
            deadline,
        });
        out.push(block);
    }

    if !out.is_empty() {
        d.met.state = PartState::Downloading;
        d.met.updated_unix_secs = now_secs();
        d.met.last_error = None;
        d.cooldown_until = None;
        save_native(d).await?;
        pipeline_stats.reserve_granted_blocks_total = pipeline_stats
            .reserve_granted_blocks_total
            .saturating_add(out.len() as u64);
    } else {
        pipeline_stats.reserve_empty_no_missing_total = pipeline_stats
            .reserve_empty_no_missing_total
            .saturating_add(1);
    }
    Ok(out)
}

async fn mark_block_received(
    downloads: &mut std::collections::BTreeMap<u16, ManagedDownload>,
    part_number: u16,
    peer_id: &str,
    block: BlockRange,
    data: Option<&[u8]>,
) -> Result<DownloadSummary> {
    let d = downloads
        .get_mut(&part_number)
        .ok_or(DownloadError::NotFound(part_number))?;
    if !matches!(d.met.state, PartState::Queued | PartState::Downloading)
        || block.end >= d.met.file_size
    {
        return Err(DownloadError::InvalidInput(
            "download cannot accept this block".into(),
        ));
    }
    let now = Instant::now();
    let lease = d
        .leases
        .iter()
        .position(|l| l.peer_id == peer_id && l.range == block && l.deadline > now)
        .ok_or_else(|| DownloadError::InvalidInput("block is not leased by this peer".into()))?;

    // Only this actor mutates leases. Keep the reservation on I/O failure.
    let saved = if let Some(ws) = &d.legacy {
        Some(imule::receive(ws, d, block, data).await?)
    } else {
        if let Some(bytes) = data {
            persist_part_block(&d.part_path, block.start, bytes).await?;
        }
        None
    };
    d.leases.remove(lease);
    remove_inflight(&mut d.met.inflight_ranges, block.start, block.end);
    if let Some(mut gaps) = saved {
        // A newly closed part can fail verification. Keep all other leases.
        if gaps
            .iter()
            .any(|r| r.start <= block.end && block.start <= r.end)
        {
            for range in &d.met.inflight_ranges {
                gaps = subtract_range(&gaps, range.start, range.end);
            }
            d.met.missing_ranges = gaps;
            d.met.downloaded_bytes = received_bytes(&d.met);
            d.met.state = PartState::Queued;
            d.met.retry_count = d.met.retry_count.saturating_add(1);
            d.met.updated_unix_secs = now_secs();
            d.met.last_error = Some("iMule part hash mismatch".into());
            d.cooldown_until =
                Some(tokio::time::Instant::now() + retry_backoff_delay(d.met.retry_count));
            return Err(DownloadError::InvalidInput(
                "iMule part hash mismatch".into(),
            ));
        }
    }

    d.met.downloaded_bytes = received_bytes(&d.met);
    d.transfer_rate
        .note_bytes(block.end.saturating_sub(block.start).saturating_add(1));
    if d.met.missing_ranges.is_empty() && d.met.inflight_ranges.is_empty() {
        d.met.state = PartState::Completing;
    } else if d.met.state == PartState::Queued {
        d.met.state = PartState::Downloading;
    }
    d.met.updated_unix_secs = now_secs();
    d.met.last_error = None;
    save_native(d).await?;
    Ok(summary_from_download(d))
}

async fn mark_block_failed(
    downloads: &mut std::collections::BTreeMap<u16, ManagedDownload>,
    part_number: u16,
    peer_id: &str,
    block: BlockRange,
    reason: String,
) -> Result<DownloadSummary> {
    let d = downloads
        .get_mut(&part_number)
        .ok_or(DownloadError::NotFound(part_number))?;
    if !release_lease(d, peer_id, block) {
        return Err(DownloadError::InvalidInput(
            "block is not leased by this peer".to_string(),
        ));
    }
    remove_inflight(&mut d.met.inflight_ranges, block.start, block.end);
    d.met.missing_ranges.push(ByteRange {
        start: block.start,
        end: block.end,
    });
    merge_ranges(&mut d.met.missing_ranges);
    d.met.retry_count = d.met.retry_count.saturating_add(1);
    d.met.last_error = Some(reason);
    d.met.state = if d.met.state == PartState::Paused {
        PartState::Paused
    } else {
        PartState::Queued
    };
    d.met.downloaded_bytes = received_bytes(&d.met);
    d.met.updated_unix_secs = now_secs();
    d.cooldown_until = Some(tokio::time::Instant::now() + retry_backoff_delay(d.met.retry_count));
    save_native(d).await?;
    Ok(summary_from_download(d))
}

async fn peer_disconnected(
    downloads: &mut std::collections::BTreeMap<u16, ManagedDownload>,
    peer_id: &str,
) -> Result<usize> {
    let mut reclaimed = 0usize;
    for d in downloads.values_mut() {
        let mut changed = false;
        let mut i = 0usize;
        while i < d.leases.len() {
            if d.leases[i].peer_id == peer_id {
                let lease = d.leases.remove(i);
                reclaimed = reclaimed.saturating_add(1);
                remove_inflight(
                    &mut d.met.inflight_ranges,
                    lease.range.start,
                    lease.range.end,
                );
                d.met.missing_ranges.push(ByteRange {
                    start: lease.range.start,
                    end: lease.range.end,
                });
                changed = true;
            } else {
                i += 1;
            }
        }
        if changed {
            merge_ranges(&mut d.met.missing_ranges);
            d.met.retry_count = d.met.retry_count.saturating_add(1);
            d.met.last_error = Some(format!("peer disconnected: {peer_id}"));
            if d.met.state == PartState::Downloading {
                d.met.state = PartState::Queued;
            }
            d.met.downloaded_bytes = received_bytes(&d.met);
            d.met.updated_unix_secs = now_secs();
            d.cooldown_until =
                Some(tokio::time::Instant::now() + retry_backoff_delay(d.met.retry_count));
            save_native(d).await?;
        }
    }
    Ok(reclaimed)
}

async fn process_timeouts(
    downloads: &mut std::collections::BTreeMap<u16, ManagedDownload>,
) -> Result<bool> {
    let now = Instant::now();
    let mut changed_any = false;
    for d in downloads.values_mut() {
        let mut changed = false;
        let mut i = 0usize;
        while i < d.leases.len() {
            if d.leases[i].deadline <= now {
                let lease = d.leases.remove(i);
                remove_inflight(
                    &mut d.met.inflight_ranges,
                    lease.range.start,
                    lease.range.end,
                );
                d.met.missing_ranges.push(ByteRange {
                    start: lease.range.start,
                    end: lease.range.end,
                });
                changed = true;
            } else {
                i += 1;
            }
        }
        if changed {
            merge_ranges(&mut d.met.missing_ranges);
            d.met.retry_count = d.met.retry_count.saturating_add(1);
            d.met.last_error = Some("block timeout".to_string());
            if d.met.state == PartState::Downloading {
                d.met.state = PartState::Queued;
            }
            d.met.downloaded_bytes = received_bytes(&d.met);
            d.met.updated_unix_secs = now_secs();
            d.cooldown_until =
                Some(tokio::time::Instant::now() + retry_backoff_delay(d.met.retry_count));
            save_native(d).await?;
            changed_any = true;
        }
    }
    Ok(changed_any)
}

async fn ingest_inbound_packet(
    downloads: &mut std::collections::BTreeMap<u16, ManagedDownload>,
    part_number: u16,
    peer_id: &str,
    packet: InboundPacket,
) -> Result<DownloadSummary> {
    let d = downloads
        .get(&part_number)
        .ok_or(DownloadError::NotFound(part_number))?;
    let expected_hash = parse_hex_hash(&d.met.file_hash_md4_hex)?;

    let (block, block_data) = match packet.opcode {
        protocol::OP_SENDINGPART => {
            let p = protocol::decode_sendingpart_payload(&packet.payload).map_err(|e| {
                DownloadError::InvalidInput(format!("invalid sendingpart payload: {e}"))
            })?;
            if p.file_hash != expected_hash {
                return Err(DownloadError::InvalidInput(
                    "sendingpart file hash mismatch".to_string(),
                ));
            }
            (
                BlockRange {
                    start: p.start,
                    end: p.end_exclusive - 1,
                },
                p.data,
            )
        }
        protocol::OP_COMPRESSEDPART => {
            let p = protocol::decode_compressedpart_payload(&packet.payload).map_err(|e| {
                DownloadError::InvalidInput(format!("invalid compressedpart payload: {e}"))
            })?;
            if p.file_hash != expected_hash {
                return Err(DownloadError::InvalidInput(
                    "compressedpart file hash mismatch".to_string(),
                ));
            }
            if p.compressed_total() == 0 || p.compressed_data.len() != p.compressed_total() {
                return Err(DownloadError::InvalidInput(
                    "compressedpart length mismatch".into(),
                ));
            }
            // Never inflate before authorizing this peer, offset and output bound.
            let block = d
                .leases
                .iter()
                .find(|lease| {
                    lease.peer_id == peer_id
                        && lease.range.start == p.start
                        && lease.deadline > Instant::now()
                })
                .ok_or_else(|| {
                    DownloadError::InvalidInput(
                        "compressed block is not leased by this peer".into(),
                    )
                })?
                .range;
            let (_, limit) = protocol::checked_block_range(block.start, block.end)
                .map_err(|e| DownloadError::InvalidInput(e.to_string()))?;
            let data =
                crate::kad::packed::inflate_transfer(&p.compressed_data, limit).map_err(|e| {
                    DownloadError::InvalidInput(format!("invalid compressedpart zlib payload: {e}"))
                })?;
            if data.len() != limit {
                return Err(DownloadError::InvalidInput(
                    "compressedpart does not fill its lease".into(),
                ));
            }
            (block, data)
        }
        other => {
            return Err(DownloadError::InvalidInput(format!(
                "unsupported inbound opcode 0x{other:02x}"
            )));
        }
    };
    mark_block_received(downloads, part_number, peer_id, block, Some(&block_data)).await
}

async fn persist_part_block(path: &Path, start: u64, data: &[u8]) -> Result<()> {
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .await
        .map_err(|source| DownloadStoreError::WriteFile {
            path: path.to_path_buf(),
            source,
        })?;
    file.seek(std::io::SeekFrom::Start(start))
        .await
        .map_err(|source| DownloadStoreError::WriteFile {
            path: path.to_path_buf(),
            source,
        })?;
    file.write_all(data)
        .await
        .map_err(|source| DownloadStoreError::WriteFile {
            path: path.to_path_buf(),
            source,
        })?;
    file.flush()
        .await
        .map_err(|source| DownloadStoreError::WriteFile {
            path: path.to_path_buf(),
            source,
        })?;
    Ok(())
}

async fn delete_download(
    downloads: &mut std::collections::BTreeMap<u16, ManagedDownload>,
    part_number: u16,
) -> Result<()> {
    let (met_path, part_path) = {
        let d = downloads
            .get(&part_number)
            .ok_or(DownloadError::NotFound(part_number))?;
        (d.met_path.clone(), d.part_path.clone())
    };
    super::store::check_native_part(&met_path).await?;
    if met_path.exists() {
        tokio::fs::remove_file(&met_path).await.map_err(|source| {
            DownloadStoreError::WriteFile {
                path: met_path.clone(),
                source,
            }
        })?;
    }
    let bak = {
        let mut p = met_path.as_os_str().to_os_string();
        p.push(".bak");
        PathBuf::from(p)
    };
    if bak.exists() {
        tokio::fs::remove_file(&bak)
            .await
            .map_err(|source| DownloadStoreError::WriteFile { path: bak, source })?;
    }
    if part_path.exists() {
        tokio::fs::remove_file(&part_path).await.map_err(|source| {
            DownloadStoreError::WriteFile {
                path: part_path.clone(),
                source,
            }
        })?;
    }
    let _ = downloads.remove(&part_number);
    Ok(())
}

fn publish_status(
    status_tx: &watch::Sender<DownloadServiceStatus>,
    started_at: Instant,
    queue_len: usize,
    recovered_on_start: usize,
    pipeline_stats: DownloadPipelineStats,
) {
    let _ = status_tx.send(make_status(
        true,
        queue_len,
        recovered_on_start,
        started_at,
        pipeline_stats,
    ));
}

fn make_status(
    running: bool,
    queue_len: usize,
    recovered_on_start: usize,
    started_at: Instant,
    pipeline_stats: DownloadPipelineStats,
) -> DownloadServiceStatus {
    DownloadServiceStatus {
        running,
        queue_len,
        recovered_on_start,
        reserve_calls_total: pipeline_stats.reserve_calls_total,
        reserve_granted_blocks_total: pipeline_stats.reserve_granted_blocks_total,
        reserve_denied_cooldown_total: pipeline_stats.reserve_denied_cooldown_total,
        reserve_denied_peer_cap_total: pipeline_stats.reserve_denied_peer_cap_total,
        reserve_denied_download_cap_total: pipeline_stats.reserve_denied_download_cap_total,
        reserve_denied_state_total: pipeline_stats.reserve_denied_state_total,
        reserve_empty_no_missing_total: pipeline_stats.reserve_empty_no_missing_total,
        started_at,
    }
}

// The actor finalizes before replying. Do not return a stale 100% summary
// if verification failed after the last write.
fn completion_result(
    result: Result<DownloadSummary>,
    downloads: &std::collections::BTreeMap<u16, ManagedDownload>,
) -> Result<DownloadSummary> {
    let mut summary = result?;
    if summary.state == PartState::Completing {
        match downloads.get(&summary.part_number) {
            Some(d) if d.met.state == PartState::Error => {
                return Err(DownloadError::InvalidInput(
                    d.met
                        .last_error
                        .clone()
                        .unwrap_or_else(|| "download verification failed".into()),
                ));
            }
            None => summary.state = PartState::Completed,
            _ => {}
        }
    }
    Ok(summary)
}

async fn finalize_completed_downloads(
    downloads: &mut std::collections::BTreeMap<u16, ManagedDownload>,
    incoming_dir: &Path,
    known_met_path: &Path,
    known_keys: &mut std::collections::HashSet<(String, u64)>,
) -> Result<bool> {
    let mut completed = Vec::<u16>::new();
    let mut changed = false;

    for (part_number, d) in downloads.iter_mut() {
        if d.met.state == PartState::Completed {
            completed.push(*part_number);
            changed = true;
            continue;
        }
        if d.met.state != PartState::Completing {
            continue;
        }
        if !d.met.missing_ranges.is_empty() || !d.met.inflight_ranges.is_empty() {
            continue;
        }
        let verified = if d.met.downloaded_bytes != d.met.file_size {
            Err(DownloadError::InvalidInput(
                "completion size mismatch".into(),
            ))
        } else if let Some(ws) = &d.legacy {
            imule::publish(ws, d, incoming_dir).await
        } else {
            finalize_single_download(d, incoming_dir).await
        };
        if let Err(err) = verified {
            tracing::warn!(part_number, error = %err, "retaining incomplete download");
            d.met.last_error = Some(err.to_string());
            d.met.state = PartState::Error;
            d.met.updated_unix_secs = now_secs();
            save_native(d).await?;
            changed = true;
            continue;
        }

        if d.legacy.is_none() {
            persist_known_entry(d, known_met_path, known_keys).await?;
        }
        d.met.state = PartState::Completed;
        d.met.updated_unix_secs = now_secs();
        save_native(d).await?;
        completed.push(*part_number);
        changed = true;
    }

    for part_number in completed {
        if downloads
            .get(&part_number)
            .is_some_and(|d| d.legacy.is_some())
        {
            downloads.remove(&part_number);
        } else {
            let _ = delete_download_metadata_only(downloads, part_number).await?;
        }
    }

    Ok(changed)
}

async fn try_finalize_completed_downloads(
    downloads: &mut std::collections::BTreeMap<u16, ManagedDownload>,
    incoming_dir: &Path,
    known_met_path: &Path,
    known_keys: &mut std::collections::HashSet<(String, u64)>,
) -> bool {
    match finalize_completed_downloads(downloads, incoming_dir, known_met_path, known_keys).await {
        Ok(changed) => changed,
        Err(error) => {
            tracing::warn!(error = %error, "download finalization failed after command");
            false
        }
    }
}

async fn persist_known_entry(
    d: &ManagedDownload,
    known_met_path: &Path,
    known_keys: &mut std::collections::HashSet<(String, u64)>,
) -> Result<()> {
    let normalized_hash = canonicalize_hash_hex(&d.met.file_hash_md4_hex);
    let key = (normalized_hash.clone(), d.met.file_size);
    if known_keys.contains(&key) {
        return Ok(());
    }
    let inserted = append_known_met_entry(
        known_met_path,
        KnownMetEntry {
            file_name: d.met.file_name.clone(),
            file_size: d.met.file_size,
            file_hash_md4_hex: normalized_hash,
            completed_unix_secs: now_secs(),
        },
    )
    .await?;
    if inserted {
        known_keys.insert(key);
    }
    Ok(())
}

async fn finalize_single_download(d: &ManagedDownload, incoming_dir: &Path) -> Result<()> {
    let safe_file_name = sanitize_download_file_name(&d.met.file_name)?;
    let expected = parse_hex_hash(&d.met.file_hash_md4_hex)?;
    if !tokio::fs::try_exists(&d.part_path)
        .await
        .map_err(|source| DownloadStoreError::ReadFile {
            path: d.part_path.clone(),
            source,
        })?
    {
        // A crash can leave a completed rename with the old .part.met.
        if matching_incoming_file(
            incoming_dir,
            &safe_file_name,
            d.met.part_number,
            d.met.file_size,
            expected,
        )
        .await?
        .is_some()
        {
            return Ok(());
        }
        return Err(DownloadError::InvalidInput(
            "no verified file for interrupted completion".into(),
        ));
    }
    if !file_matches(&d.part_path, d.met.file_size, expected).await? {
        return Err(DownloadError::InvalidInput(
            "download size or eD2k hash mismatch".into(),
        ));
    }
    let target = unique_incoming_path(incoming_dir, &safe_file_name, d.met.part_number).await?;
    match tokio::fs::rename(&d.part_path, &target).await {
        Ok(_) => Ok(()),
        Err(source) if source.kind() == std::io::ErrorKind::CrossesDevices => {
            copy_verified_download(&d.part_path, &target, d.met.file_size, expected).await
        }
        Err(source) => Err(DownloadStoreError::Rename {
            from: d.part_path.clone(),
            to: target,
            source,
        }
        .into()),
    }
}

// A cross-device rename needs a separate copy. Only expose the final
// filename once the destination file itself has passed verification.
async fn copy_verified_download(
    part: &Path,
    target: &Path,
    size: u64,
    expected: [u8; 16],
) -> Result<()> {
    let mut nonce = [0_u8; 16];
    getrandom::getrandom(&mut nonce).map_err(|err| DownloadStoreError::WriteFile {
        path: target.to_owned(),
        source: std::io::Error::other(err.to_string()),
    })?;
    let staging = target.with_file_name(format!(
        ".rust-mule-{:032x}.part",
        u128::from_le_bytes(nonce)
    ));
    let mut input =
        tokio::fs::File::open(part)
            .await
            .map_err(|source| DownloadStoreError::ReadFile {
                path: part.to_owned(),
                source,
            })?;
    let mut output = tokio::fs::File::create_new(&staging)
        .await
        .map_err(|source| DownloadStoreError::WriteFile {
            path: staging.clone(),
            source,
        })?;
    let copied = async {
        tokio::io::copy(&mut input, &mut output).await?;
        output.flush().await?;
        output.sync_all().await
    }
    .await;
    drop(input);
    drop(output);
    let published: Result<()> = async {
        copied.map_err(|source| DownloadStoreError::Copy {
            from: part.to_owned(),
            to: staging.clone(),
            source,
        })?;
        if !file_matches(&staging, size, expected).await? {
            return Err(DownloadError::InvalidInput(
                "copied download size or eD2k hash mismatch".into(),
            ));
        }
        tokio::fs::rename(&staging, target)
            .await
            .map_err(|source| DownloadStoreError::Rename {
                from: staging.clone(),
                to: target.to_owned(),
                source,
            })?;
        Ok(())
    }
    .await;
    if let Err(err) = published {
        if let Err(cleanup) = tokio::fs::remove_file(&staging).await {
            tracing::warn!(error = %cleanup, "failed to clean up staged download");
        }
        return Err(err);
    }
    if let Err(source) = tokio::fs::remove_file(part).await {
        if let Err(cleanup) = tokio::fs::remove_file(target).await {
            tracing::warn!(error = %cleanup, "failed to roll back copied download");
        }
        return Err(DownloadStoreError::WriteFile {
            path: part.to_owned(),
            source,
        }
        .into());
    }
    Ok(())
}

async fn delete_download_metadata_only(
    downloads: &mut std::collections::BTreeMap<u16, ManagedDownload>,
    part_number: u16,
) -> Result<bool> {
    let Some(d) = downloads.get(&part_number) else {
        return Ok(false);
    };
    super::store::check_native_part(&d.met_path).await?;
    if d.met_path.exists() {
        tokio::fs::remove_file(&d.met_path)
            .await
            .map_err(|source| DownloadStoreError::WriteFile {
                path: d.met_path.clone(),
                source,
            })?;
    }
    let bak = {
        let mut p = d.met_path.as_os_str().to_os_string();
        p.push(".bak");
        PathBuf::from(p)
    };
    if bak.exists() {
        tokio::fs::remove_file(&bak)
            .await
            .map_err(|source| DownloadStoreError::WriteFile { path: bak, source })?;
    }
    downloads.remove(&part_number);
    Ok(true)
}

async fn unique_incoming_path(
    incoming_dir: &Path,
    file_name: &str,
    part_number: u16,
) -> Result<PathBuf> {
    let base = incoming_dir.join(file_name);
    if !tokio::fs::try_exists(&base)
        .await
        .map_err(|source| DownloadStoreError::ReadFile {
            path: base.clone(),
            source,
        })?
    {
        return Ok(base);
    }
    let fallback = incoming_dir.join(format!("{file_name}.{part_number:03}.completed"));
    if !tokio::fs::try_exists(&fallback)
        .await
        .map_err(|source| DownloadStoreError::ReadFile {
            path: fallback.clone(),
            source,
        })?
    {
        return Ok(fallback);
    }
    let mut counter: u32 = 1;
    loop {
        let candidate =
            incoming_dir.join(format!("{file_name}.{part_number:03}.completed.{counter}"));
        if !tokio::fs::try_exists(&candidate).await.map_err(|source| {
            DownloadStoreError::ReadFile {
                path: candidate.clone(),
                source,
            }
        })? {
            return Ok(candidate);
        }
        counter = counter.saturating_add(1);
    }
}

async fn file_matches(path: &Path, size: u64, expected: [u8; 16]) -> Result<bool> {
    let owned = path.to_owned();
    tokio::task::spawn_blocking(move || -> std::io::Result<bool> {
        let meta = std::fs::symlink_metadata(&owned)?;
        if !meta.is_file() || meta.len() != size {
            return Ok(false);
        }
        let file = std::fs::File::open(owned)?;
        Ok(crate::download::hash::file_id(file)? == expected)
    })
    .await?
    .map_err(|source| {
        DownloadStoreError::ReadFile {
            path: path.to_owned(),
            source,
        }
        .into()
    })
}

async fn matching_incoming_file(
    incoming_dir: &Path,
    file_name: &str,
    part_number: u16,
    size: u64,
    expected: [u8; 16],
) -> Result<Option<PathBuf>> {
    let fallback = format!("{file_name}.{part_number:03}.completed");
    let numbered = format!("{fallback}.");
    let read_error = |source| DownloadStoreError::ReadDir {
        path: incoming_dir.to_owned(),
        source,
    };
    let mut entries = tokio::fs::read_dir(incoming_dir)
        .await
        .map_err(read_error)?;
    while let Some(entry) = entries.next_entry().await.map_err(read_error)? {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let candidate = name == file_name
            || name == fallback
            || name
                .strip_prefix(&numbered)
                .is_some_and(|suffix| suffix.parse::<u32>().is_ok());
        if candidate && file_matches(&entry.path(), size, expected).await? {
            return Ok(Some(entry.path()));
        }
    }
    Ok(None)
}

async fn load_known_keys_resilient(
    known_met_path: &Path,
) -> Result<std::collections::HashSet<(String, u64)>> {
    match load_known_met_entries(known_met_path).await {
        Ok(entries) => Ok(entries
            .into_iter()
            .map(|e| (canonicalize_hash_hex(&e.file_hash_md4_hex), e.file_size))
            .collect()),
        Err(DownloadStoreError::ParseKnown { .. }) => {
            let quarantine = quarantined_known_met_path(known_met_path);
            match tokio::fs::rename(known_met_path, &quarantine).await {
                Ok(_) => tracing::warn!(
                    path = %known_met_path.display(),
                    quarantined = %quarantine.display(),
                    "known.met parse failed; quarantined and continuing with empty known set"
                ),
                Err(source) => tracing::warn!(
                    path = %known_met_path.display(),
                    quarantined = %quarantine.display(),
                    error = %source,
                    "known.met parse failed; quarantine rename failed; continuing with empty known set"
                ),
            }
            Ok(std::collections::HashSet::new())
        }
        Err(err) => Err(err.into()),
    }
}

fn quarantined_known_met_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(format!(".corrupt.{}", now_secs()));
    PathBuf::from(os)
}

fn canonicalize_hash_hex(hash: &str) -> String {
    hash.to_ascii_lowercase()
}

fn sanitize_download_file_name(input: &str) -> Result<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(DownloadError::InvalidInput(
            "file_name must not be empty".to_string(),
        ));
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err(DownloadError::InvalidInput(
            "file_name must be a relative basename".to_string(),
        ));
    }
    let mut comps = path.components();
    let first = comps.next();
    if first.is_none() || comps.next().is_some() {
        return Err(DownloadError::InvalidInput(
            "file_name must be a plain file name".to_string(),
        ));
    }
    match first {
        Some(std::path::Component::Normal(name)) => {
            let Some(name) = name.to_str() else {
                return Err(DownloadError::InvalidInput(
                    "file_name must be valid UTF-8".to_string(),
                ));
            };
            if name.is_empty() {
                return Err(DownloadError::InvalidInput(
                    "file_name must not be empty".to_string(),
                ));
            }
            Ok(name.to_string())
        }
        _ => Err(DownloadError::InvalidInput(
            "file_name must be a plain file name".to_string(),
        )),
    }
}

fn received_bytes(met: &PartMet) -> u64 {
    met.file_size
        .saturating_sub(total_missing(&met.missing_ranges))
        .saturating_sub(total_missing(&met.inflight_ranges))
}

fn total_missing(ranges: &[ByteRange]) -> u64 {
    ranges
        .iter()
        .map(|r| r.end.saturating_sub(r.start) + 1)
        .sum()
}

fn remove_inflight(inflight: &mut Vec<ByteRange>, start: u64, end: u64) {
    if let Some(idx) = inflight
        .iter()
        .position(|r| r.start == start && r.end == end)
    {
        inflight.remove(idx);
    }
}

fn release_lease(d: &mut ManagedDownload, peer_id: &str, block: BlockRange) -> bool {
    if let Some(idx) = d
        .leases
        .iter()
        .position(|l| l.peer_id == peer_id && l.range == block)
    {
        d.leases.remove(idx);
        true
    } else {
        false
    }
}

fn parse_hex_hash(s: &str) -> Result<[u8; 16]> {
    if s.len() != 32 {
        return Err(DownloadError::InvalidInput(
            "file hash must be 32 hex chars".to_string(),
        ));
    }
    let mut out = [0u8; 16];
    for (idx, chunk) in s.as_bytes().chunks_exact(2).enumerate() {
        let pair = std::str::from_utf8(chunk)
            .map_err(|_| DownloadError::InvalidInput("file hash must be valid hex".to_string()))?;
        out[idx] = u8::from_str_radix(pair, 16)
            .map_err(|_| DownloadError::InvalidInput("file hash must be valid hex".to_string()))?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    mod staged;
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        p.push(format!("rust-mule-download-{tag}-{nanos}"));
        p
    }

    #[tokio::test]
    async fn start_service_creates_download_and_incoming_dirs() {
        let root = temp_dir("dirs");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        let (handle, _status_rx, join) = start_service(cfg.clone()).await.expect("start");

        assert!(cfg.download_dir.exists());
        assert!(cfg.incoming_dir.exists());

        handle.shutdown().await.expect("shutdown");
        join.await.expect("join").expect("service");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn service_ping_and_shutdown_flow() {
        let root = temp_dir("flow");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        let (handle, mut status_rx, join) = start_service(cfg).await.expect("start");

        handle.ping().await.expect("ping");
        assert!(status_rx.borrow().running);
        assert_eq!(status_rx.borrow().queue_len, 0);
        assert_eq!(handle.recovered_count().await.expect("recovered count"), 0);

        handle.shutdown().await.expect("shutdown");
        status_rx.changed().await.expect("status changed");
        assert!(!status_rx.borrow().running);

        join.await.expect("join").expect("service");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn service_recovers_existing_part_met_entries_on_start() {
        let root = temp_dir("recover");
        tokio::fs::create_dir_all(root.join("download"))
            .await
            .expect("mkdir download");

        let m1 = crate::download::store::PartMet {
            version: crate::download::store::PART_MET_VERSION,
            part_number: 1,
            file_name: "a.bin".to_string(),
            file_size: 10,
            file_hash_md4_hex: "0123456789abcdef0123456789abcdef".to_string(),
            state: crate::download::store::PartState::Queued,
            downloaded_bytes: 0,
            missing_ranges: vec![ByteRange { start: 0, end: 9 }],
            inflight_ranges: Vec::new(),
            retry_count: 0,
            last_error: None,
            created_unix_secs: 1,
            updated_unix_secs: 1,
        };
        let m2 = crate::download::store::PartMet {
            version: crate::download::store::PART_MET_VERSION,
            part_number: 2,
            file_name: "b.bin".to_string(),
            file_size: 20,
            file_hash_md4_hex: "fedcba9876543210fedcba9876543210".to_string(),
            state: crate::download::store::PartState::Paused,
            downloaded_bytes: 5,
            missing_ranges: vec![ByteRange { start: 5, end: 19 }],
            inflight_ranges: Vec::new(),
            retry_count: 0,
            last_error: None,
            created_unix_secs: 1,
            updated_unix_secs: 2,
        };

        crate::download::store::save_part_met(&root.join("download/001.part.met"), &m1)
            .await
            .expect("save m1");
        crate::download::store::save_part_met(&root.join("download/002.part.met"), &m2)
            .await
            .expect("save m2");

        let cfg = DownloadServiceConfig::from_data_dir(&root);
        let (handle, status_rx, join) = start_service(cfg).await.expect("start");
        assert_eq!(status_rx.borrow().queue_len, 2);
        assert_eq!(status_rx.borrow().recovered_on_start, 2);
        assert_eq!(handle.recovered_count().await.expect("count"), 2);

        handle.shutdown().await.expect("shutdown");
        join.await.expect("join").expect("service");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn service_create_pause_resume_cancel_delete_list_flow() {
        let root = temp_dir("flow2");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        let (handle, status_rx, join) = start_service(cfg).await.expect("start");

        let created = handle
            .create_download(CreateDownloadRequest {
                file_name: "movie.avi".to_string(),
                file_size: 1234,
                file_hash_md4_hex: "0123456789abcdef0123456789abcdef".to_string(),
            })
            .await
            .expect("create");
        assert_eq!(created.part_number, 1);
        assert_eq!(created.state, PartState::Queued);
        assert_eq!(created.progress_pct, 0);
        assert_eq!(status_rx.borrow().queue_len, 1);

        let paused = handle.pause(1).await.expect("pause");
        assert_eq!(paused.state, PartState::Paused);

        let resumed = handle.resume(1).await.expect("resume");
        assert_eq!(resumed.state, PartState::Queued);

        let cancelled = handle.cancel(1).await.expect("cancel");
        assert_eq!(cancelled.state, PartState::Cancelled);

        let listed = handle.list().await.expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].state, PartState::Cancelled);

        handle.delete(1).await.expect("delete");
        let listed2 = handle.list().await.expect("list2");
        assert!(listed2.is_empty());

        handle.shutdown().await.expect("shutdown");
        join.await.expect("join").expect("service");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn service_recovers_persisted_state_after_restart() {
        let root = temp_dir("restart");
        let cfg = DownloadServiceConfig::from_data_dir(&root);

        let (handle1, _status1, join1) = start_service(cfg.clone()).await.expect("start1");
        let d = handle1
            .create_download(CreateDownloadRequest {
                file_name: "resume.iso".to_string(),
                file_size: 4096,
                file_hash_md4_hex: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            })
            .await
            .expect("create");
        handle1.pause(d.part_number).await.expect("pause");
        handle1.shutdown().await.expect("shutdown1");
        join1.await.expect("join1").expect("svc1");

        let (handle2, _status2, join2) = start_service(cfg).await.expect("start2");
        let list = handle2.list().await.expect("list2");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].part_number, d.part_number);
        assert_eq!(list[0].state, PartState::Paused);
        handle2.shutdown().await.expect("shutdown2");
        join2.await.expect("join2").expect("svc2");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(start_paused = true)]
    async fn transfer_reserve_fail_retry_and_receive_updates_progress() {
        let root = temp_dir("transfer");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        let (handle, _status, join) = start_service(cfg).await.expect("start");
        let d = handle
            .create_download(CreateDownloadRequest {
                file_name: "sample.bin".to_string(),
                file_size: 1000,
                file_hash_md4_hex: "00112233445566778899aabbccddeeff".to_string(),
            })
            .await
            .expect("create");

        let blocks = handle
            .reserve_blocks(d.part_number, 2, 200)
            .await
            .expect("reserve");
        assert_eq!(blocks.len(), 2);

        let failed = handle
            .mark_block_failed(d.part_number, blocks[0], "timeout".to_string())
            .await
            .expect("failed");
        assert_eq!(failed.retry_count, 1);
        assert_eq!(failed.state, PartState::Queued);
        assert_eq!(failed.last_error.as_deref(), Some("timeout"));

        let again = handle
            .reserve_blocks(d.part_number, 1, 200)
            .await
            .expect("reserve again immediate");
        assert!(again.is_empty());

        tokio::time::advance(Duration::from_millis(RETRY_BACKOFF_BASE_MS)).await;
        let again = handle
            .reserve_blocks(d.part_number, 1, 200)
            .await
            .expect("reserve again after cooldown");
        assert_eq!(again.len(), 1);

        let got = handle
            .mark_block_received(d.part_number, again[0])
            .await
            .expect("received");
        assert!(got.progress_pct > 0);
        assert_eq!(got.inflight_ranges, 1);

        handle.shutdown().await.expect("shutdown");
        join.await.expect("join").expect("svc");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn reserve_blocks_rejects_excessive_max_blocks() {
        let root = temp_dir("reserve-cap");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        let (handle, _status, join) = start_service(cfg).await.expect("start");
        let d = handle
            .create_download(CreateDownloadRequest {
                file_name: "cap.bin".to_string(),
                file_size: 1000,
                file_hash_md4_hex: "00112233445566778899aabbccddeeff".to_string(),
            })
            .await
            .expect("create");

        let err = handle
            .reserve_blocks(d.part_number, MAX_RESERVE_BLOCKS_PER_CALL + 1, 200)
            .await
            .expect_err("must reject too many blocks");
        assert!(matches!(err, DownloadError::InvalidInput(_)));

        handle.shutdown().await.expect("shutdown");
        join.await.expect("join").expect("svc");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn reserve_blocks_caps_inflight_leases_per_peer() {
        let root = temp_dir("reserve-peer-cap");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        let (handle, _status, join) = start_service(cfg).await.expect("start");
        let d = handle
            .create_download(CreateDownloadRequest {
                file_name: "cap-peer.bin".to_string(),
                file_size: 10_000,
                file_hash_md4_hex: "00112233445566778899aabbccddeeff".to_string(),
            })
            .await
            .expect("create");

        let first = handle
            .reserve_blocks_for_peer(d.part_number, "peer-a".to_string(), 128, 10)
            .await
            .expect("first reserve");
        assert_eq!(first.len(), MAX_INFLIGHT_LEASES_PER_PEER);

        let second = handle
            .reserve_blocks_for_peer(d.part_number, "peer-a".to_string(), 8, 10)
            .await
            .expect("second reserve");
        assert!(second.is_empty());

        handle.shutdown().await.expect("shutdown");
        join.await.expect("join").expect("svc");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn reserve_blocks_peer_cap_increments_denied_counter() {
        let root = temp_dir("reserve-peer-cap-counter");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        let (handle, _status, join) = start_service(cfg).await.expect("start");
        let d = handle
            .create_download(CreateDownloadRequest {
                file_name: "cap-peer-counter.bin".to_string(),
                file_size: 10_000,
                file_hash_md4_hex: "00112233445566778899aabbccddeeff".to_string(),
            })
            .await
            .expect("create");

        let first = handle
            .reserve_blocks_for_peer(d.part_number, "peer-a".to_string(), 128, 10)
            .await
            .expect("first reserve");
        assert_eq!(first.len(), MAX_INFLIGHT_LEASES_PER_PEER);
        let second = handle
            .reserve_blocks_for_peer(d.part_number, "peer-a".to_string(), 1, 10)
            .await
            .expect("second reserve");
        assert!(second.is_empty());

        let status = handle.status().await.expect("status");
        assert_eq!(status.reserve_denied_peer_cap_total, 1);
        assert_eq!(status.reserve_denied_cooldown_total, 0);
        assert_eq!(status.reserve_denied_download_cap_total, 0);

        handle.shutdown().await.expect("shutdown");
        join.await.expect("join").expect("svc");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn reserve_blocks_download_cap_increments_denied_counter() {
        let root = temp_dir("reserve-download-cap-counter");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        let (handle, _status, join) = start_service(cfg).await.expect("start");
        let d = handle
            .create_download(CreateDownloadRequest {
                file_name: "cap-download-counter.bin".to_string(),
                file_size: 10_000,
                file_hash_md4_hex: "00112233445566778899aabbccddeeff".to_string(),
            })
            .await
            .expect("create");

        for idx in 0..(MAX_INFLIGHT_LEASES_PER_DOWNLOAD / MAX_INFLIGHT_LEASES_PER_PEER) {
            let peer = format!("peer-{idx}");
            let lease_batch = handle
                .reserve_blocks_for_peer(d.part_number, peer, 128, 1)
                .await
                .expect("fill reserve");
            assert_eq!(lease_batch.len(), MAX_INFLIGHT_LEASES_PER_PEER);
        }

        let denied = handle
            .reserve_blocks_for_peer(d.part_number, "peer-overflow".to_string(), 1, 1)
            .await
            .expect("overflow reserve");
        assert!(denied.is_empty());

        let status = handle.status().await.expect("status");
        assert_eq!(status.reserve_denied_download_cap_total, 1);
        assert_eq!(status.reserve_denied_cooldown_total, 0);
        assert_eq!(status.reserve_denied_peer_cap_total, 0);

        handle.shutdown().await.expect("shutdown");
        join.await.expect("join").expect("svc");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test(start_paused = true)]
    async fn mark_block_failed_enforces_short_retry_cooldown() {
        let root = temp_dir("retry-cooldown");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        let (handle, _status, join) = start_service(cfg).await.expect("start");
        let d = handle
            .create_download(CreateDownloadRequest {
                file_name: "cooldown.bin".to_string(),
                file_size: 1_000,
                file_hash_md4_hex: "00112233445566778899aabbccddeeff".to_string(),
            })
            .await
            .expect("create");
        let blocks = handle
            .reserve_blocks_for_peer(d.part_number, "peer-a".to_string(), 1, 100)
            .await
            .expect("reserve");
        assert_eq!(blocks.len(), 1);

        handle
            .mark_block_failed_by_peer(
                d.part_number,
                "peer-a".to_string(),
                blocks[0],
                "timeout".to_string(),
            )
            .await
            .expect("mark failed");

        let immediate = handle
            .reserve_blocks_for_peer(d.part_number, "peer-a".to_string(), 1, 100)
            .await
            .expect("reserve immediate");
        assert!(immediate.is_empty());
        let status = handle.status().await.expect("status");
        assert_eq!(status.reserve_denied_cooldown_total, 1);
        assert_eq!(status.reserve_denied_peer_cap_total, 0);
        assert_eq!(status.reserve_denied_download_cap_total, 0);

        tokio::time::advance(Duration::from_millis(RETRY_BACKOFF_BASE_MS)).await;
        let after = handle
            .reserve_blocks_for_peer(d.part_number, "peer-a".to_string(), 1, 100)
            .await
            .expect("reserve after cooldown");
        assert_eq!(after.len(), 1);

        handle.shutdown().await.expect("shutdown");
        join.await.expect("join").expect("svc");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn restart_reclaims_inflight_back_into_missing() {
        let root = temp_dir("reclaim");
        let cfg = DownloadServiceConfig::from_data_dir(&root);

        let (handle1, _status1, join1) = start_service(cfg.clone()).await.expect("start1");
        let d = handle1
            .create_download(CreateDownloadRequest {
                file_name: "reclaim.bin".to_string(),
                file_size: 500,
                file_hash_md4_hex: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string(),
            })
            .await
            .expect("create");
        let _ = handle1
            .reserve_blocks(d.part_number, 1, 100)
            .await
            .expect("reserve");
        handle1.shutdown().await.expect("shutdown1");
        join1.await.expect("join1").expect("svc1");

        let (handle2, _status2, join2) = start_service(cfg).await.expect("start2");
        let list = handle2.list().await.expect("list");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].inflight_ranges, 0);
        assert_eq!(list[0].state, PartState::Queued);

        handle2.shutdown().await.expect("shutdown2");
        join2.await.expect("join2").expect("svc2");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn peer_disconnected_reclaims_only_that_peers_leases() {
        let root = temp_dir("peer-drop");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        let (handle, _status, join) = start_service(cfg).await.expect("start");
        let d = handle
            .create_download(CreateDownloadRequest {
                file_name: "peer.bin".to_string(),
                file_size: 600,
                file_hash_md4_hex: "11111111111111111111111111111111".to_string(),
            })
            .await
            .expect("create");

        let a = handle
            .reserve_blocks_for_peer(d.part_number, "peer-a".to_string(), 1, 100)
            .await
            .expect("reserve a");
        let b = handle
            .reserve_blocks_for_peer(d.part_number, "peer-b".to_string(), 1, 100)
            .await
            .expect("reserve b");
        assert_eq!(a.len(), 1);
        assert_eq!(b.len(), 1);

        let reclaimed = handle
            .peer_disconnected("peer-a".to_string())
            .await
            .expect("disconnect");
        assert_eq!(reclaimed, 1);

        let list = handle.list().await.expect("list");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].inflight_ranges, 1);
        assert_eq!(list[0].retry_count, 1);

        handle.shutdown().await.expect("shutdown");
        join.await.expect("join").expect("svc");
        let _ = std::fs::remove_dir_all(&root);
    }

    const HELLO_HASH: &str = "866437cb7a794bce2b727acc0362ee27";

    fn hello_download() -> CreateDownloadRequest {
        CreateDownloadRequest {
            file_name: "sample.bin".into(),
            file_size: 5,
            file_hash_md4_hex: HELLO_HASH.into(),
        }
    }

    fn part_packet(start: u64, data: &[u8]) -> InboundPacket {
        InboundPacket {
            opcode: protocol::OP_SENDINGPART,
            payload: protocol::encode_sendingpart_payload(
                hex_hash(HELLO_HASH),
                start,
                start + data.len() as u64,
                data,
            )
            .unwrap(),
        }
    }

    #[tokio::test]
    async fn rejected_responses_never_change_the_part_or_consume_a_valid_lease() {
        let root = temp_dir("lease");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        let (handle, _, join) = start_service(cfg.clone()).await.unwrap();
        let id = handle
            .create_download(hello_download())
            .await
            .unwrap()
            .part_number;
        let path = part_path_for_part(&cfg.download_dir, id);
        handle
            .reserve_blocks_for_peer(id, "a".into(), 2, 3)
            .await
            .unwrap();
        let got = handle
            .ingest_inbound_packet(id, "a".into(), part_packet(0, b"hel"))
            .await
            .unwrap();
        assert_eq!(got.downloaded_bytes, 3);
        for (peer, packet) in [
            ("a", part_packet(0, b"bad")), // duplicate
            ("b", part_packet(3, b"xx")),  // wrong peer
            ("a", part_packet(2, b"xxx")), // overlapping range
        ] {
            assert!(
                handle
                    .ingest_inbound_packet(id, peer.into(), packet)
                    .await
                    .is_err()
            );
            assert_eq!(std::fs::read(&path).unwrap(), b"hel\0\0");
            assert_eq!(handle.list().await.unwrap()[0].inflight_ranges, 1);
        }
        assert_eq!(handle.peer_disconnected("a".into()).await.unwrap(), 1);
        assert!(
            handle
                .ingest_inbound_packet(id, "a".into(), part_packet(3, b"lo"))
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"hel\0\0");
        handle.shutdown().await.unwrap();
        join.await.unwrap().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn failed_write_keeps_reservation_and_expired_lease_cannot_write() {
        let dir = temp_dir("expired");
        std::fs::create_dir(&dir).unwrap();
        let mut downloads = std::collections::BTreeMap::new();
        let id = create_download(&mut downloads, &dir, hello_download())
            .await
            .unwrap()
            .part_number;
        reserve_blocks(
            &mut downloads,
            &mut DownloadPipelineStats::default(),
            id,
            "a".into(),
            1,
            5,
        )
        .await
        .unwrap();
        let path = part_path_for_part(&dir, id);
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(
            ingest_inbound_packet(&mut downloads, id, "a", part_packet(0, b"hello")).await,
            Err(DownloadError::Store(_))
        ));
        assert_eq!(downloads[&id].leases.len(), 1);
        std::fs::write(&path, b"prior").unwrap();
        downloads.get_mut(&id).unwrap().leases[0].deadline = Instant::now();
        assert!(
            ingest_inbound_packet(&mut downloads, id, "a", part_packet(0, b"hello"))
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"prior");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn copy_fallback_only_publishes_a_verified_copy() {
        let root = temp_dir("verified-copy");
        let incoming = root.join("incoming");
        std::fs::create_dir_all(&incoming).unwrap();
        let part = root.join("001.part");
        let target = incoming.join("hello.bin");
        let expected = hex_hash(HELLO_HASH);
        std::fs::write(&part, b"wrong").unwrap();
        assert!(
            copy_verified_download(&part, &target, 5, expected)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(&part).unwrap(), b"wrong");
        assert_eq!(std::fs::read_dir(&incoming).unwrap().count(), 0);

        std::fs::write(&part, b"hello").unwrap();
        copy_verified_download(&part, &target, 5, expected)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"hello");
        assert!(!part.exists());
        assert_eq!(std::fs::read_dir(&incoming).unwrap().count(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn corrupt_completion_stays_out_of_incoming_and_known_even_after_restart() {
        let root = temp_dir("mismatch");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        let (handle, _, join) = start_service(cfg.clone()).await.unwrap();
        let id = handle
            .create_download(hello_download())
            .await
            .unwrap()
            .part_number;
        handle.reserve_blocks(id, 1, 5).await.unwrap();
        let result = handle
            .ingest_inbound_packet(id, "local".into(), part_packet(0, &[0; 5]))
            .await;
        assert!(result.unwrap_err().to_string().contains("hash mismatch"));
        handle.shutdown().await.unwrap();
        join.await.unwrap().unwrap();

        let (handle, _, join) = start_service(cfg.clone()).await.unwrap();
        let list = handle.list().await.unwrap();
        assert_eq!(list[0].state, PartState::Error);
        assert!(
            list[0]
                .last_error
                .as_ref()
                .unwrap()
                .contains("hash mismatch")
        );
        assert!(part_path_for_part(&cfg.download_dir, id).is_file());
        assert!(!cfg.incoming_dir.join("sample.bin").exists());
        assert!(
            load_known_met_entries(&cfg.known_met_path)
                .await
                .unwrap()
                .is_empty()
        );
        handle.shutdown().await.unwrap();
        join.await.unwrap().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn recovery_checks_content_even_when_a_matching_name_already_exists() {
        let root = temp_dir("existing");
        std::fs::create_dir(&root).unwrap();
        let expected = hex_hash(HELLO_HASH);
        std::fs::write(root.join("sample.bin"), b"other").unwrap();
        assert!(
            matching_incoming_file(&root, "sample.bin", 1, 5, expected)
                .await
                .unwrap()
                .is_none()
        );
        std::fs::write(root.join("sample.bin.001.completed.1"), b"hello").unwrap();
        assert!(
            matching_incoming_file(&root, "sample.bin", 1, 5, expected)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            matching_incoming_file(&root, "sample.bin", 1, 4, expected)
                .await
                .unwrap()
                .is_none()
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn ingest_sendingpart_marks_reserved_block_received() {
        let root = temp_dir("ingest");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        let (handle, _status, join) = start_service(cfg).await.expect("start");
        let d = handle
            .create_download(CreateDownloadRequest {
                file_name: "ingest.bin".to_string(),
                file_size: 256,
                file_hash_md4_hex: "0123456789abcdef0123456789abcdef".to_string(),
            })
            .await
            .expect("create");
        let reserved = handle
            .reserve_blocks_for_peer(d.part_number, "peer-a".to_string(), 1, 64)
            .await
            .expect("reserve");
        assert_eq!(reserved.len(), 1);
        let block = reserved[0];

        let mut payload = Vec::new();
        payload.extend_from_slice(&hex_hash("0123456789abcdef0123456789abcdef"));
        payload.extend_from_slice(&block.start.to_le_bytes());
        payload.extend_from_slice(&(block.end + 1).to_le_bytes());
        payload.extend_from_slice(&vec![0xAA; (block.end - block.start + 1) as usize]);

        let got = handle
            .ingest_inbound_packet(
                d.part_number,
                "peer-a".to_string(),
                InboundPacket {
                    opcode: protocol::OP_SENDINGPART,
                    payload,
                },
            )
            .await
            .expect("ingest");
        assert_eq!(got.inflight_ranges, 0);
        assert!(got.progress_pct > 0);
        assert!(got.rate_bps_5s > 0);
        assert!(got.rate_bps_30s > 0);

        handle.shutdown().await.expect("shutdown");
        join.await.expect("join").expect("svc");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn ingest_compressedpart_decompresses_persists_then_finalizes_and_records_known() {
        let root = temp_dir("ingest-compressed");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        let (handle, _status, join) = start_service(cfg.clone()).await.expect("start");
        let d = handle
            .create_download(CreateDownloadRequest {
                file_name: "ingest-compressed.bin".to_string(),
                file_size: 5,
                file_hash_md4_hex: HELLO_HASH.to_string(),
            })
            .await
            .expect("create");
        let reserved = handle
            .reserve_blocks_for_peer(d.part_number, "peer-a".to_string(), 1, 5)
            .await
            .expect("reserve");
        assert_eq!(reserved.len(), 1);
        assert_eq!(reserved[0], BlockRange { start: 0, end: 4 });

        // zlib-compressed "hello"
        let compressed = vec![
            0x78, 0x9c, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x07, 0x00, 0x06, 0x2c, 0x02, 0x15,
        ];
        let mut payload = Vec::new();
        payload.extend_from_slice(&hex_hash(HELLO_HASH));
        payload.extend_from_slice(&0u64.to_le_bytes());
        payload.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        payload.extend_from_slice(&compressed);

        let got = handle
            .ingest_inbound_packet(
                d.part_number,
                "peer-a".to_string(),
                InboundPacket {
                    opcode: protocol::OP_COMPRESSEDPART,
                    payload,
                },
            )
            .await
            .expect("ingest");
        assert_eq!(got.inflight_ranges, 0);
        assert_eq!(got.progress_pct, 100);

        for _ in 0..50 {
            if cfg.incoming_dir.join("ingest-compressed.bin").exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let incoming_path = cfg.incoming_dir.join("ingest-compressed.bin");
        let bytes = tokio::fs::read(&incoming_path)
            .await
            .expect("read incoming");
        assert_eq!(&bytes, b"hello");
        let list = handle.list().await.expect("list");
        assert!(list.is_empty());
        let known = crate::download::store::load_known_met_entries(&cfg.known_met_path)
            .await
            .expect("known");
        assert_eq!(known.len(), 1);
        assert_eq!(known[0].file_hash_md4_hex, HELLO_HASH);

        handle.shutdown().await.expect("shutdown");
        join.await.expect("join").expect("svc");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn startup_finalize_completing_download_deduplicates_known_met() {
        let root = temp_dir("startup-known");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        tokio::fs::create_dir_all(&cfg.download_dir)
            .await
            .expect("mkdir download");
        tokio::fs::create_dir_all(&cfg.incoming_dir)
            .await
            .expect("mkdir incoming");

        crate::download::store::append_known_met_entry(
            &cfg.known_met_path,
            crate::download::store::KnownMetEntry {
                file_name: "startup.bin".to_string(),
                file_size: 5,
                file_hash_md4_hex: HELLO_HASH.to_string(),
                completed_unix_secs: 1,
            },
        )
        .await
        .expect("seed known");

        let part_path = part_path_for_part(&cfg.download_dir, 1);
        tokio::fs::write(&part_path, b"hello")
            .await
            .expect("write part");
        let met = PartMet {
            version: crate::download::store::PART_MET_VERSION,
            part_number: 1,
            file_name: "startup.bin".to_string(),
            file_size: 5,
            file_hash_md4_hex: HELLO_HASH.to_string(),
            state: PartState::Completing,
            downloaded_bytes: 5,
            missing_ranges: Vec::new(),
            inflight_ranges: Vec::new(),
            retry_count: 0,
            last_error: None,
            created_unix_secs: 1,
            updated_unix_secs: 1,
        };
        let met_path = met_path_for_part(&cfg.download_dir, 1);
        crate::download::store::save_part_met(&met_path, &met)
            .await
            .expect("save met");

        let (handle, _status, join) = start_service(cfg.clone()).await.expect("start");
        for _ in 0..50 {
            if !met_path.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let known = crate::download::store::load_known_met_entries(&cfg.known_met_path)
            .await
            .expect("known");
        assert_eq!(known.len(), 1);
        assert_eq!(known[0].file_name, "startup.bin");
        assert!(!met_path.exists());
        assert!(cfg.incoming_dir.join("startup.bin").exists());
        assert!(handle.list().await.expect("list").is_empty());

        handle.shutdown().await.expect("shutdown");
        join.await.expect("join").expect("svc");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn startup_preserves_binary_metadata_payload_and_seeds() {
        use crate::download::legacy::{Record, encode_part};
        let root = temp_dir("startup-legacy");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        std::fs::create_dir_all(&cfg.download_dir).unwrap();
        let record = Record::new(
            42,
            [7; 16],
            "example",
            16,
            &[ByteRange { start: 8, end: 15 }],
        )
        .unwrap();
        let bytes = encode_part(&record).unwrap();
        let originals = [
            (cfg.known_met_path.clone(), vec![0x0e, 0, 0, 0, 0]),
            (cfg.download_dir.join("001.part.met"), bytes.clone()),
            (cfg.download_dir.join("001.part.met.bak"), bytes),
            (cfg.download_dir.join("001.part"), vec![65; 8]),
            (cfg.download_dir.join("001.part.met.seeds"), vec![0; 387]),
        ];
        for (path, data) in &originals {
            std::fs::write(path, data).unwrap();
        }
        let (handle, status, join) = start_service(cfg.clone()).await.unwrap();
        handle.ping().await.unwrap();
        assert_eq!(status.borrow().recovered_on_start, 0);
        handle.shutdown().await.unwrap();
        join.await.unwrap().unwrap();
        for (path, data) in &originals {
            assert_eq!(std::fs::read(path).unwrap(), *data);
        }
        assert_eq!(std::fs::read_dir(&cfg.download_dir).unwrap().count(), 4);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 3);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn startup_quarantines_corrupt_known_met_and_continues() {
        let root = temp_dir("startup-corrupt-known");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        tokio::fs::create_dir_all(&cfg.download_dir)
            .await
            .expect("mkdir download");
        tokio::fs::create_dir_all(&cfg.incoming_dir)
            .await
            .expect("mkdir incoming");
        tokio::fs::write(&cfg.known_met_path, b"{not-json")
            .await
            .expect("seed corrupt known");

        let (handle, _status, join) = start_service(cfg.clone()).await.expect("start");

        let mut found_quarantine = false;
        for _ in 0..50 {
            if !cfg.known_met_path.exists() {
                let mut rd = tokio::fs::read_dir(root.as_path()).await.expect("read dir");
                while let Some(entry) = rd.next_entry().await.expect("next entry") {
                    let name = entry.file_name();
                    if let Some(name_str) = name.to_str()
                        && name_str.starts_with("known.met.corrupt.")
                    {
                        found_quarantine = true;
                        break;
                    }
                }
            }
            if found_quarantine {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        assert!(!cfg.known_met_path.exists());
        assert!(found_quarantine);

        let known = crate::download::store::load_known_met_entries(&cfg.known_met_path)
            .await
            .expect("known");
        assert!(known.is_empty());

        handle.shutdown().await.expect("shutdown");
        join.await.expect("join").expect("svc");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn create_download_rejects_path_traversal_file_names() {
        let root = temp_dir("invalid-name");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        let (handle, _status, join) = start_service(cfg).await.expect("start");

        let err = handle
            .create_download(CreateDownloadRequest {
                file_name: "../escape.bin".to_string(),
                file_size: 5,
                file_hash_md4_hex: "0123456789abcdef0123456789abcdef".to_string(),
            })
            .await
            .expect_err("must reject traversal");
        assert!(matches!(err, DownloadError::InvalidInput(_)));

        handle.shutdown().await.expect("shutdown");
        join.await.expect("join").expect("svc");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn ingest_compressedpart_rejects_invalid_zlib_and_keeps_inflight() {
        let root = temp_dir("ingest-compressed-invalid");
        let cfg = DownloadServiceConfig::from_data_dir(&root);
        let (handle, _status, join) = start_service(cfg).await.expect("start");
        let d = handle
            .create_download(CreateDownloadRequest {
                file_name: "ingest-compressed-invalid.bin".to_string(),
                file_size: 5,
                file_hash_md4_hex: "0123456789abcdef0123456789abcdef".to_string(),
            })
            .await
            .expect("create");
        let reserved = handle
            .reserve_blocks_for_peer(d.part_number, "peer-a".to_string(), 1, 5)
            .await
            .expect("reserve");
        assert_eq!(reserved, vec![BlockRange { start: 0, end: 4 }]);

        let mut payload = Vec::new();
        payload.extend_from_slice(&hex_hash("0123456789abcdef0123456789abcdef"));
        payload.extend_from_slice(&0u64.to_le_bytes());
        payload.extend_from_slice(&8u32.to_le_bytes());
        payload.extend_from_slice(b"not-zlib");

        let err = handle
            .ingest_inbound_packet(
                d.part_number,
                "peer-a".to_string(),
                InboundPacket {
                    opcode: protocol::OP_COMPRESSEDPART,
                    payload,
                },
            )
            .await
            .expect_err("invalid zlib must fail");
        assert!(matches!(err, DownloadError::InvalidInput(_)));

        let list = handle.list().await.expect("list");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].inflight_ranges, 1);
        assert_eq!(list[0].downloaded_bytes, 0);
        assert_eq!(list[0].rate_bps_5s, 0);
        assert_eq!(list[0].rate_bps_30s, 0);

        handle.shutdown().await.expect("shutdown");
        join.await.expect("join").expect("svc");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn delete_download_keeps_state_when_disk_delete_fails() {
        let root = temp_dir("delete-fail");
        tokio::fs::create_dir_all(&root).await.expect("mkdir");

        let met_path = root.join("001.part.met");
        tokio::fs::create_dir_all(&met_path)
            .await
            .expect("mkdir met path");
        let part_path = root.join("001.part");
        tokio::fs::write(&part_path, b"test")
            .await
            .expect("write part");

        let met = PartMet {
            version: crate::download::store::PART_MET_VERSION,
            part_number: 1,
            file_name: "x.bin".to_string(),
            file_size: 4,
            file_hash_md4_hex: "0123456789abcdef0123456789abcdef".to_string(),
            state: PartState::Queued,
            downloaded_bytes: 0,
            missing_ranges: vec![ByteRange { start: 0, end: 3 }],
            inflight_ranges: Vec::new(),
            retry_count: 0,
            last_error: None,
            created_unix_secs: 1,
            updated_unix_secs: 1,
        };

        let mut downloads = std::collections::BTreeMap::new();
        downloads.insert(
            1,
            ManagedDownload {
                legacy: None,
                met_path: met_path.clone(),
                part_path: part_path.clone(),
                met,
                transfer_rate: RollingTransferRate::default(),
                leases: Vec::new(),
                cooldown_until: None,
            },
        );

        let err = delete_download(&mut downloads, 1)
            .await
            .expect_err("delete should fail");
        assert!(matches!(err, DownloadError::Store(_)));
        assert!(downloads.contains_key(&1));

        let _ = std::fs::remove_dir_all(&root);
    }

    fn hex_hash(input: &str) -> [u8; 16] {
        let mut out = [0u8; 16];
        for (idx, chunk) in input.as_bytes().chunks_exact(2).enumerate() {
            let pair = std::str::from_utf8(chunk).expect("utf8");
            out[idx] = u8::from_str_radix(pair, 16).expect("hex");
        }
        out
    }
}
