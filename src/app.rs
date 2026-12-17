mod peer_sources;
use crate::{
    config::{Config, SamDatagramTransport},
    download::transfer::peer,
    i2p::sam::{SamClient, SamDatagramSocket, SamDatagramTcp, SamError, SamKadSocket, SamKeys},
    single_instance::SingleInstanceLock,
};
use std::collections::HashMap;
use std::{
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, broadcast, mpsc, watch};
use tokio::time::{Duration, Instant};

pub type AppResult<T> = std::result::Result<T, AppError>;

#[derive(Debug)]
pub enum AppError {
    Config(crate::config::ConfigError),
    SingleInstance(crate::single_instance::SingleInstanceError),
    Kad(crate::kad::KadError),
    UdpKey(crate::kad::udp_key::UdpKeyError),
    Sam(crate::i2p::sam::SamError),
    SamKeys(crate::i2p::sam::keys::SamKeysError),
    B64(crate::i2p::b64::B64Error),
    Token(crate::api::token::TokenError),
    Api(crate::api::ApiError),
    Download(crate::download::DownloadError),
    Nodes(crate::nodes::imule::ImuleNodesError),
    Bootstrap(crate::kad::bootstrap::BootstrapError),
    KadService(crate::kad::service::KadServiceError),
    Http(crate::i2p::http::HttpError),
    Io(std::io::Error),
    AddrParse(std::net::AddrParseError),
    ParseInt(std::num::ParseIntError),
    BrowserOpenFailed,
    InvalidState(String),
}

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Config(source) => write!(f, "{source}"),
            Self::SingleInstance(source) => write!(f, "{source}"),
            Self::Kad(source) => write!(f, "{source}"),
            Self::UdpKey(source) => write!(f, "{source}"),
            Self::Sam(source) => write!(f, "{source}"),
            Self::SamKeys(source) => write!(f, "{source}"),
            Self::B64(source) => write!(f, "{source}"),
            Self::Token(source) => write!(f, "{source}"),
            Self::Api(source) => write!(f, "{source}"),
            Self::Download(source) => write!(f, "{source}"),
            Self::Nodes(source) => write!(f, "{source}"),
            Self::Bootstrap(source) => write!(f, "{source}"),
            Self::KadService(source) => write!(f, "{source}"),
            Self::Http(source) => write!(f, "{source}"),
            Self::Io(source) => write!(f, "{source}"),
            Self::AddrParse(source) => write!(f, "{source}"),
            Self::ParseInt(source) => write!(f, "{source}"),
            Self::BrowserOpenFailed => write!(f, "browser open command failed"),
            Self::InvalidState(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for AppError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Config(source) => Some(source),
            Self::SingleInstance(source) => Some(source),
            Self::Kad(source) => Some(source),
            Self::UdpKey(source) => Some(source),
            Self::Sam(source) => Some(source),
            Self::SamKeys(source) => Some(source),
            Self::B64(source) => Some(source),
            Self::Token(source) => Some(source),
            Self::Api(source) => Some(source),
            Self::Download(source) => Some(source),
            Self::Nodes(source) => Some(source),
            Self::Bootstrap(source) => Some(source),
            Self::KadService(source) => Some(source),
            Self::Http(source) => Some(source),
            Self::Io(source) => Some(source),
            Self::AddrParse(source) => Some(source),
            Self::ParseInt(source) => Some(source),
            Self::BrowserOpenFailed | Self::InvalidState(_) => None,
        }
    }
}

impl From<crate::config::ConfigError> for AppError {
    fn from(value: crate::config::ConfigError) -> Self {
        Self::Config(value)
    }
}
impl From<crate::single_instance::SingleInstanceError> for AppError {
    fn from(value: crate::single_instance::SingleInstanceError) -> Self {
        Self::SingleInstance(value)
    }
}
impl From<crate::kad::KadError> for AppError {
    fn from(value: crate::kad::KadError) -> Self {
        Self::Kad(value)
    }
}
impl From<crate::kad::udp_key::UdpKeyError> for AppError {
    fn from(value: crate::kad::udp_key::UdpKeyError) -> Self {
        Self::UdpKey(value)
    }
}
impl From<crate::i2p::sam::SamError> for AppError {
    fn from(value: crate::i2p::sam::SamError) -> Self {
        Self::Sam(value)
    }
}
impl From<crate::i2p::sam::keys::SamKeysError> for AppError {
    fn from(value: crate::i2p::sam::keys::SamKeysError) -> Self {
        Self::SamKeys(value)
    }
}
impl From<crate::i2p::b64::B64Error> for AppError {
    fn from(value: crate::i2p::b64::B64Error) -> Self {
        Self::B64(value)
    }
}
impl From<crate::api::token::TokenError> for AppError {
    fn from(value: crate::api::token::TokenError) -> Self {
        Self::Token(value)
    }
}
impl From<crate::api::ApiError> for AppError {
    fn from(value: crate::api::ApiError) -> Self {
        Self::Api(value)
    }
}
impl From<crate::download::DownloadError> for AppError {
    fn from(value: crate::download::DownloadError) -> Self {
        Self::Download(value)
    }
}
impl From<crate::nodes::imule::ImuleNodesError> for AppError {
    fn from(value: crate::nodes::imule::ImuleNodesError) -> Self {
        Self::Nodes(value)
    }
}
impl From<crate::kad::bootstrap::BootstrapError> for AppError {
    fn from(value: crate::kad::bootstrap::BootstrapError) -> Self {
        Self::Bootstrap(value)
    }
}
impl From<crate::kad::service::KadServiceError> for AppError {
    fn from(value: crate::kad::service::KadServiceError) -> Self {
        Self::KadService(value)
    }
}
impl From<crate::i2p::http::HttpError> for AppError {
    fn from(value: crate::i2p::http::HttpError) -> Self {
        Self::Http(value)
    }
}
impl From<std::io::Error> for AppError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}
impl From<std::net::AddrParseError> for AppError {
    fn from(value: std::net::AddrParseError) -> Self {
        Self::AddrParse(value)
    }
}
impl From<std::num::ParseIntError> for AppError {
    fn from(value: std::num::ParseIntError) -> Self {
        Self::ParseInt(value)
    }
}

pub async fn run(config: Config, config_path: PathBuf) -> AppResult<()> {
    tracing::info!(
        event = "app_start",
        log = %config.general.log_level,
        data_dir = %config.general.data_dir,
        "starting app"
    );

    // Prevent starting two instances with the same `data/` directory (and thus the same
    // `data/sam.keys`), which causes the router to reject sessions with "duplicate destination".
    let lock_path = Path::new(&config.general.data_dir).join("rust-mule.lock");
    let _instance_lock = SingleInstanceLock::acquire(&lock_path)?;
    crate::download::legacy::check_native_directory(Path::new(&config.general.data_dir))?;
    tracing::info!(
        event = "instance_lock_acquired",
        path = %lock_path.display(),
        "instance lock acquired"
    );

    // Load or create aMule/iMule-compatible KadID.
    let prefs_path =
        std::path::Path::new(&config.general.data_dir).join(&config.kad.preferences_kad_path);
    let kad_prefs = crate::kad::load_or_create_preferences_kad(&prefs_path).await?;
    tracing::info!(
        event = "kad_identity_ready",
        kad_id = %crate::logging::redact_hex(&kad_prefs.kad_id.to_hex_lower()),
        prefs = %prefs_path.display(),
        "Loaded Kademlia identity"
    );

    // Load or create a persistent Kad UDP obfuscation secret, iMule-style.
    //
    // This is intentionally not user-configurable (to prevent low-entropy values).
    if let Some(v) = config.kad.deprecated_udp_key_secret
        && v != 0
    {
        tracing::warn!(
            configured = v,
            "config option kad.udp_key_secret is deprecated and ignored; delete it from config.toml"
        );
    }
    let udp_key_path =
        std::path::Path::new(&config.general.data_dir).join("kad_udp_key_secret.dat");
    let udp_key_secret = crate::kad::udp_key::load_or_create_udp_key_secret(&udp_key_path).await?;
    tracing::info!(
        path = %udp_key_path.display(),
        "Loaded/generated Kad UDP key secret"
    );

    tracing::info!("Loading SAM keys");

    tracing::info!("testing i2p + SAM connectivity");
    let mut sam: SamClient = SamClient::connect(&config.sam.host, config.sam.port)
        .await?
        .with_timeout(Duration::from_secs(config.sam.control_timeout_secs));
    let reply = sam.hello("3.0", "3.3").await?;
    tracing::debug!(reply = %reply.raw, "SAM HELLO reply");

    // Load SAM destination keys.
    //
    // Canonical location is `data/sam.keys` (under `general.data_dir`) so we don't commit secrets
    // in `config.toml`.
    let base_session_name = &config.sam.session_name;
    let sam_keys_path = Path::new(&config.general.data_dir).join("sam.keys");
    let keys = load_or_create_sam_keys(&mut sam, &sam_keys_path, "sam").await?;
    let transfer_keys_path = Path::new(&config.general.data_dir).join("sam.transfer.keys");
    let transfer_keys =
        load_or_create_sam_keys(&mut sam, &transfer_keys_path, "sam transfer").await?;

    tracing::info!(
        priv_len = keys.priv_key.trim().len(),
        pub_len = keys.pub_key.trim().len(),
        path = %sam_keys_path.display(),
        "SAM keys ready"
    );

    let my_dest = decode_sam_destination(&keys.pub_key, "sam")?;
    let transfer_dest = decode_sam_destination(&transfer_keys.pub_key, "sam transfer")?;
    let mut peer_identity = peer::Identity::new(&transfer_dest, my_dest);
    peer_identity.source_exchange = config.sam.peer_source_exchange;
    let mut hash_bytes = [0u8; 4];
    hash_bytes.copy_from_slice(&my_dest[..4]);
    let my_dest_hash: u32 = u32::from_le_bytes(hash_bytes);

    let kad_session_id = format!("{base_session_name}-kad");
    let transfer_session_id = format!("{base_session_name}-transfer");

    // KAD-over-I2P uses SAM `STYLE=DATAGRAM` sessions. We support both UDP-forwarding and
    // iMule-style TCP datagrams.
    let mut kad_sock: SamKadSocket =
        create_kad_socket(&config, &mut sam, &kad_session_id, &keys).await?;

    let data_dir = Path::new(&config.general.data_dir);
    let shared_roots =
        crate::share::canonicalize_share_roots(&config.sharing.share_roots, data_dir)
            .map_err(|err| AppError::InvalidState(err.to_string()))?;
    let shared_index_path = data_dir.join("shared_library.json");
    let shared_library_build =
        crate::share::load_or_rebuild_shared_library(&shared_roots, &shared_index_path)
            .await
            .map_err(|err| AppError::InvalidState(err.to_string()))?;
    let shared_library = Arc::new(tokio::sync::RwLock::new(shared_library_build.library));
    let publish_tracker = Arc::new(crate::publish::SharedPublishTracker::default());
    let upload_service = Arc::new(crate::upload::UploadService::with_limit(
        shared_library.clone(),
        config.sam.max_active_uploads,
    ));
    let transfer_runtime_stats = Arc::new(crate::api::TransferRuntimeStats::default());
    let shared_library_len = shared_library.read().await.len();
    tracing::info!(
        share_roots = shared_roots.len(),
        shared_files = shared_library_len,
        reused_entries = shared_library_build.stats.reused_entries,
        hashed_entries = shared_library_build.stats.hashed_entries,
        cache = %shared_index_path.display(),
        "shared library indexed"
    );

    let (download_handle, _download_status_rx, _download_task) =
        crate::download::service::start_for_storage(data_dir, config.general.download_storage)
            .await?;

    // Command channel used by the (future) GUI/API to instruct the Kad service (search/publish/etc).
    let (kad_cmd_tx, kad_cmd_rx) = mpsc::channel(128);

    if config.kad.service_enabled {
        let download_handle_for_pump = download_handle.clone();
        let kad_cmd_tx_for_pump = kad_cmd_tx.clone();
        let sam_host_for_pump = config.sam.host.clone();
        let sam_port_for_pump = config.sam.port;
        let transfer_session_id_for_pump = transfer_session_id.clone();
        tokio::spawn(async move {
            run_download_transfer_pump(
                download_handle_for_pump,
                kad_cmd_tx_for_pump,
                sam_host_for_pump,
                sam_port_for_pump,
                transfer_session_id_for_pump,
                peer_identity,
            )
            .await;
        });

        let transfer_listener_host = config.sam.host.clone();
        let transfer_listener_port = config.sam.port;
        let transfer_listener_timeout = Duration::from_secs(config.sam.control_timeout_secs);
        let transfer_listener_max_streams = config.sam.max_concurrent_transfer_streams;
        let transfer_listener_session = transfer_session_id.clone();
        let transfer_listener_keys = transfer_keys.clone();
        let transfer_upload_service = Arc::clone(&upload_service);
        let transfer_runtime_stats_for_listener = Arc::clone(&transfer_runtime_stats);
        tokio::spawn(async move {
            run_transfer_accept_loop(
                TransferListenerConfig {
                    sam_host: transfer_listener_host,
                    sam_port: transfer_listener_port,
                    control_timeout: transfer_listener_timeout,
                    max_concurrent_transfer_streams: transfer_listener_max_streams,
                    session_id: transfer_listener_session,
                    keys: transfer_listener_keys,
                    peer_identity,
                },
                transfer_upload_service,
                transfer_runtime_stats_for_listener,
            )
            .await;
        });
    }

    if config.kad.service_enabled && shared_library_len > 0 {
        let kad_cmd_tx_for_publish = kad_cmd_tx.clone();
        let shared_library_for_publish = Arc::clone(&shared_library);
        let publish_tracker_for_publish = Arc::clone(&publish_tracker);
        tokio::spawn(async move {
            let library = shared_library_for_publish.read().await.clone();
            let _ = crate::shared_ops::queue_source_publishes(
                library.files(),
                &kad_cmd_tx_for_publish,
                &publish_tracker_for_publish,
            )
            .await;
            let _ = crate::shared_ops::queue_keyword_publishes(
                library.files(),
                &kad_cmd_tx_for_publish,
                &publish_tracker_for_publish,
            )
            .await;
        });
    }

    // Local HTTP API (REST + SSE) for control plane and future GUI.
    //
    // This is always on and requires a bearer token stored under `data/`.
    let token_path = data_dir.join("api.token");
    let token = crate::api::token::load_or_create_token(&token_path).await?;
    tracing::info!(path = %token_path.display(), "api token ready");
    let debug_token_path = data_dir.join("debug.token");
    let debug_token = crate::api::token::load_or_create_token(&debug_token_path).await?;
    tracing::info!(path = %debug_token_path.display(), "debug token ready");

    let (stx, etx) = crate::api::new_channels();
    let srx = stx.subscribe();
    let api_cfg = config.api.clone();
    let api_port = api_cfg.port;
    tracing::info!(
        event = "ui_available",
        "rust-mule UI available at: http://localhost:{}",
        api_port
    );
    let etx_for_server = etx.clone();
    let cmd_tx_for_server = kad_cmd_tx.clone();
    let download_handle_for_server = download_handle.clone();
    let api_runtime_config = config.clone();
    let config_path_for_server = config_path.clone();
    let token_path_for_server = token_path.clone();
    tokio::spawn(async move {
        let deps = crate::api::ApiServeDeps {
            app_config: api_runtime_config,
            config_path: config_path_for_server,
            token_path: token_path_for_server,
            token,
            debug_token,
            status_rx: srx,
            status_events_tx: etx_for_server,
            kad_cmd_tx: cmd_tx_for_server,
            download_handle: download_handle_for_server,
            shared_library: shared_library.clone(),
            publish_tracker: publish_tracker.clone(),
            upload_service: upload_service.clone(),
            transfer_runtime_stats: transfer_runtime_stats.clone(),
        };
        if let Err(err) = crate::api::serve(&api_cfg, deps).await {
            tracing::error!(error = %err, "api server stopped");
        }
    });
    maybe_auto_open_ui(config.general.auto_open_ui, api_port, token_path.clone());

    let status_tx: Option<watch::Sender<Option<crate::kad::service::KadServiceStatus>>> = Some(stx);
    let status_events_tx: Option<broadcast::Sender<crate::kad::service::KadServiceStatus>> =
        Some(etx);

    let nodes_path = resolve_path(&config.general.data_dir, &config.kad.bootstrap_nodes_path);
    let preferred_nodes_path = nodes_path.clone();

    // Seed files under `data/`.
    //
    // For distributable builds we embed an initseed snapshot in `assets/` (via `include_bytes!`)
    // so we don't depend on repo-local reference folders like `source_ref/` at runtime.
    let initseed_path = data_dir.join("nodes.initseed.dat");
    let fallback_path = data_dir.join("nodes.fallback.dat");
    ensure_nodes_seed_files(&initseed_path, &fallback_path).await;

    // Pick which file we load from (and log why).
    let (nodes_path, nodes_source) =
        pick_nodes_dat(&preferred_nodes_path, &initseed_path, &fallback_path);
    let mut nodes = crate::nodes::imule::nodes_dat_contacts(&nodes_path).await?;
    tracing::info!(
        path = %nodes_path.display(),
        source = nodes_source,
        count = nodes.len(),
        "loaded nodes.dat"
    );

    // If our persisted `data/nodes.dat` ever shrinks to a tiny set (e.g. after a long eviction
    // cycle), re-seed it from repo-bundled reference nodes to avoid getting stuck with too few
    // bootstrap candidates on the next run.
    if nodes_path == preferred_nodes_path && nodes.len() < 50 {
        let original_count = nodes.len();
        let current = crate::kad::routing::RoutingTable::from_nodes(kad_prefs.kad_id, nodes);
        let mut seeds = Vec::new();
        for p in [&initseed_path, &fallback_path] {
            if let Ok(extra) = crate::nodes::imule::nodes_dat_contacts(p).await {
                seeds.extend(extra);
            }
        }
        let out_nodes =
            current.snapshot_with_seeds(seeds, config.kad.service_max_persist_nodes.max(2000));

        if out_nodes.len() >= 50 && out_nodes.len() > original_count {
            tracing::warn!(
                from = original_count,
                to = out_nodes.len(),
                path = %preferred_nodes_path.display(),
                "nodes.dat seed pool was small; re-seeded from initseed/fallback"
            );
            let _ =
                crate::nodes::imule::persist_nodes_dat_v2(&preferred_nodes_path, &out_nodes).await;
        }
        nodes = out_nodes;
    }

    // If we are not using the persisted `data/nodes.dat`, try to refresh over I2P.
    // iMule defaults to `http://www.imule.i2p/nodes2.dat`.
    if nodes_source != "primary" && nodes_source != "custom" {
        match try_download_nodes2_dat(
            &mut sam,
            &config.sam.host,
            config.sam.port,
            base_session_name,
            &keys.priv_key,
            &preferred_nodes_path,
        )
        .await
        {
            Ok(downloaded) => nodes = downloaded,
            Err(err) => {
                tracing::warn!(error = %err, "failed to download nodes2.dat over I2P; continuing with bundled nodes.dat")
            }
        }
    }

    let outcome = crate::kad::bootstrap::bootstrap(
        &mut kad_sock,
        &nodes,
        crate::kad::bootstrap::BootstrapCrypto {
            my_kad_id: kad_prefs.kad_id,
            my_dest_hash,
            udp_key_secret,
            my_dest,
        },
        Default::default(),
    )
    .await?;

    // Merge known nodes + discovered peers, persist once, and optionally continue in a long-lived
    // service loop (crawler + routing table).
    let out_path = resolve_path(&config.general.data_dir, &config.kad.bootstrap_nodes_path);
    let out_nodes = crate::kad::routing::RoutingTable::from_nodes(
        kad_prefs.kad_id,
        nodes.into_iter().chain(outcome.discovered),
    )
    .snapshot_nodes(config.kad.service_max_persist_nodes.max(2000));
    if let Err(err) = crate::nodes::imule::persist_nodes_dat_v2(&out_path, &out_nodes).await {
        tracing::warn!(
            error = %err,
            path = %out_path.display(),
            "failed to persist refreshed nodes.dat"
        );
    } else {
        tracing::info!(
            path = %out_path.display(),
            count = out_nodes.len(),
            "persisted refreshed nodes.dat"
        );
    }

    if config.kad.service_enabled {
        let mut svc = crate::kad::service::KadService::new(kad_prefs.kad_id, kad_cmd_rx);
        let crypto = crate::kad::service::KadServiceCrypto {
            my_kad_id: kad_prefs.kad_id,
            my_dest_hash,
            udp_key_secret,
            my_dest,
            my_transfer_dest: transfer_dest,
        };
        let svc_cfg_defaults = crate::kad::service::KadServiceConfig::default();
        let svc_cfg = crate::kad::service::KadServiceConfig {
            runtime_secs: config.kad.service_runtime_secs,
            crawl_every_secs: config.kad.service_crawl_every_secs,
            persist_every_secs: config.kad.service_persist_every_secs,
            alpha: config.kad.service_alpha,
            req_contacts: config.kad.service_req_contacts,
            max_persist_nodes: config.kad.service_max_persist_nodes,
            max_runtime_nodes: config.kad.service_max_runtime_nodes,
            req_timeout_secs: config.kad.service_req_timeout_secs,
            req_min_interval_secs: config.kad.service_req_min_interval_secs,
            bootstrap_every_secs: config.kad.service_bootstrap_every_secs,
            bootstrap_batch: config.kad.service_bootstrap_batch,
            bootstrap_min_interval_secs: config.kad.service_bootstrap_min_interval_secs,
            hello_every_secs: config.kad.service_hello_every_secs,
            hello_batch: config.kad.service_hello_batch,
            hello_min_interval_secs: config.kad.service_hello_min_interval_secs,
            hello_dual_obfuscated: config.kad.service_hello_dual_obfuscated,
            maintenance_every_secs: config.kad.service_maintenance_every_secs,
            status_every_secs: config.kad.service_status_every_secs,
            max_failures: config.kad.service_max_failures,
            evict_age_secs: config.kad.service_evict_age_secs,

            refresh_interval_secs: config.kad.service_refresh_interval_secs,
            refresh_buckets_per_tick: config.kad.service_refresh_buckets_per_tick,
            refresh_underpopulated_min_contacts: config
                .kad
                .service_refresh_underpopulated_min_contacts,
            refresh_underpopulated_every_secs: config.kad.service_refresh_underpopulated_every_secs,
            refresh_underpopulated_buckets_per_tick: config
                .kad
                .service_refresh_underpopulated_buckets_per_tick,
            refresh_underpopulated_alpha: config.kad.service_refresh_underpopulated_alpha,

            keyword_require_interest: config.kad.service_keyword_require_interest,
            keyword_interest_ttl_secs: config.kad.service_keyword_interest_ttl_secs,
            keyword_results_ttl_secs: config.kad.service_keyword_results_ttl_secs,
            keyword_max_keywords: config.kad.service_keyword_max_keywords,
            keyword_max_total_hits: config.kad.service_keyword_max_total_hits,
            keyword_max_hits_per_keyword: config.kad.service_keyword_max_hits_per_keyword,

            store_keyword_max_keywords: config.kad.service_store_keyword_max_keywords,
            store_keyword_max_total_hits: config.kad.service_store_keyword_max_total_hits,
            store_keyword_evict_age_secs: config.kad.service_store_keyword_evict_age_secs,

            source_store_max_files: config.kad.service_source_store_max_files,
            source_store_max_sources_per_file: config.kad.service_source_store_max_sources_per_file,
            source_store_max_total_sources: config.kad.service_source_store_max_total_sources,

            outbound_shaper_base_delay_ms: svc_cfg_defaults.outbound_shaper_base_delay_ms,
            outbound_shaper_jitter_ms: svc_cfg_defaults.outbound_shaper_jitter_ms,
            outbound_shaper_global_min_interval_ms: svc_cfg_defaults
                .outbound_shaper_global_min_interval_ms,
            outbound_shaper_peer_min_interval_ms: svc_cfg_defaults
                .outbound_shaper_peer_min_interval_ms,
            outbound_shaper_global_max_per_sec: svc_cfg_defaults.outbound_shaper_global_max_per_sec,
            outbound_shaper_peer_max_per_sec: svc_cfg_defaults.outbound_shaper_peer_max_per_sec,
        };

        let mut seed_once = Some(out_nodes);
        let mut backoff = Duration::from_secs(1);
        loop {
            let seed = seed_once.take().unwrap_or_default();
            let res = crate::kad::service::run_service(
                &mut svc,
                &mut kad_sock,
                seed,
                crypto,
                svc_cfg.clone(),
                &out_path,
                status_tx.clone(),
                status_events_tx.clone(),
            )
            .await;

            match res {
                Ok(()) => break,
                Err(err) if is_recoverable_sam_kad_error(&err) => {
                    if matches!(
                        &err,
                        crate::kad::service::KadServiceError::Sam(SamError::FramingDesync { .. })
                    ) {
                        svc.note_sam_framing_desync();
                    }
                    tracing::warn!(
                        error = %err,
                        backoff_secs = backoff.as_secs(),
                        "kad service lost SAM socket; recreating session and continuing"
                    );

                    // Best-effort: persist current routing snapshot before reconnecting.
                    let snap = svc
                        .routing()
                        .snapshot_nodes(config.kad.service_max_persist_nodes);
                    let _ = crate::nodes::imule::persist_nodes_dat_v2(&out_path, &snap).await;

                    tokio::time::sleep(backoff).await;
                    backoff = std::cmp::min(backoff * 2, Duration::from_secs(60));

                    kad_sock = create_kad_socket(&config, &mut sam, &kad_session_id, &keys).await?;
                    continue;
                }
                Err(err) => return Err(AppError::KadService(err)),
            }
        }
    }

    tracing::info!("shutting down gracefully");
    Ok(())
}

async fn run_download_transfer_pump(
    download_handle: crate::download::DownloadServiceHandle,
    kad_cmd_tx: mpsc::Sender<crate::kad::service::KadServiceCommand>,
    sam_host: String,
    sam_port: u16,
    transfer_session_id: String,
    peer_identity: peer::Identity,
) {
    const PUMP_TICK: Duration = Duration::from_secs(2);
    const SEARCH_TIMEOUT: Duration = Duration::from_secs(3);
    const SEARCH_MIN_INTERVAL: Duration = Duration::from_secs(30);
    const MAX_SESSIONS: usize = 4;
    let target = PeerTarget {
        sam_host,
        sam_port,
        transfer_session_id,
        peer_identity,
    };
    let mut sessions = tokio::task::JoinSet::new();
    let mut active = HashMap::<u16, (String, tokio::task::AbortHandle)>::new();
    let mut cursor = 0;

    let mut ticker = tokio::time::interval(PUMP_TICK);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_search_by_file = HashMap::<String, Instant>::new();
    let mut source_round = 0usize;
    let mut exchange = peer_sources::Exchange::default();

    loop {
        ticker.tick().await;

        while let Some(done) = sessions.try_join_next() {
            if let Err(err) = done
                && !err.is_cancelled()
            {
                tracing::warn!(error=%err,"download session task failed");
            }
        }
        let mut downloads = match download_handle.list().await {
            Ok(items) => items,
            Err(err) => {
                tracing::debug!(error = %err, "download transfer pump list failed");
                continue;
            }
        };

        active.retain(|slot, (hash, task)| {
            if task.is_finished() {
                return false;
            }
            if !downloads.iter().any(|d| {
                d.part_number == *slot
                    && d.file_hash_md4_hex == *hash
                    && matches!(
                        d.state,
                        crate::download::PartState::Queued
                            | crate::download::PartState::Downloading
                    )
            }) {
                task.abort();
                return false;
            }
            true
        });
        exchange.retain_downloads(&downloads);
        let pos = downloads.partition_point(|d| d.part_number <= cursor);
        downloads.rotate_left(pos);
        last_search_by_file.retain(|_, at| at.elapsed() < SEARCH_MIN_INTERVAL);
        source_round = source_round.wrapping_add(1);
        for d in downloads {
            if active.len() >= MAX_SESSIONS {
                break;
            }
            if active.contains_key(&d.part_number) || d.missing_ranges == 0 {
                continue;
            }
            match d.state {
                crate::download::PartState::Queued | crate::download::PartState::Downloading => {}
                _ => continue,
            }

            let file_hash = match crate::kad::KadId::from_hex(&d.file_hash_md4_hex) {
                Ok(id) => id,
                Err(_) => continue,
            };
            let file_id = file_hash;
            let file_size = d.file_size;

            let (tx, rx) = tokio::sync::oneshot::channel();
            if kad_cmd_tx
                .send(crate::kad::service::KadServiceCommand::GetSources {
                    file: file_id,
                    respond_to: tx,
                })
                .await
                .is_err()
            {
                continue;
            }

            let sources = match tokio::time::timeout(SEARCH_TIMEOUT, rx).await {
                Ok(Ok(s)) => s,
                _ => continue,
            };
            // Rotate through candidates so an unavailable first source
            // cannot prevent trying a peer with the requested part.
            let Some(candidate) = exchange.select(
                file_id,
                &sources,
                source_round.wrapping_sub(1),
                &peer_identity,
            ) else {
                let file_key = file_id.to_hex_lower();
                let now = Instant::now();
                let should_search = last_search_by_file
                    .get(&file_key)
                    .is_none_or(|t| now.duration_since(*t) >= SEARCH_MIN_INTERVAL);
                if should_search {
                    last_search_by_file.insert(file_key, now);
                    let _ = kad_cmd_tx.try_send(
                        crate::kad::service::KadServiceCommand::SearchSources {
                            file: file_id,
                            file_size,
                        },
                    );
                }
                continue;
            };

            // A ranked peer can wait without stalling unrelated downloads.
            cursor = d.part_number;
            let handle = download_handle.clone();
            let peer = target.clone();
            let slot = d.part_number;
            let selected = d.file_hash_md4_hex.clone();
            let task = sessions.spawn(async move {
                if let Err(err) = peer.download(handle, d, candidate, file_hash).await {
                    tracing::debug!(error=%err,part=slot,"peer session ended");
                }
            });
            active.insert(slot, (selected, task));
        }
    }
}

#[derive(Clone)]
struct PeerTarget {
    sam_host: String,
    sam_port: u16,
    transfer_session_id: String,
    peer_identity: peer::Identity,
}

const QUEUE_WAIT: Duration = Duration::from_secs(120);

impl PeerTarget {
    async fn download(
        &self,
        download_handle: crate::download::DownloadServiceHandle,
        d: crate::download::DownloadSummary,
        candidate: peer_sources::Candidate,
        file_hash: crate::kad::KadId,
    ) -> AppResult<()> {
        const MAX_BLOCKS_PER_SESSION: usize = 4;
        const BLOCK_SIZE: u64 = 64 * 1024;
        const TRANSFER_IO_TIMEOUT: Duration = Duration::from_secs(15);
        let peer_id = candidate.peer_id;
        let peer_dest = crate::i2p::b64::encode(&candidate.dest);
        let needs_hashes = download_handle
            .peer_hashset(d.part_number, file_hash.0, d.file_size, None)
            .await?;
        let (mut stream, available, parts) = tokio::time::timeout(TRANSFER_IO_TIMEOUT, async {
            let mut stream = crate::i2p::sam::SamStream::connect(
                &self.sam_host,
                self.sam_port,
                &self.transfer_session_id,
                &peer_dest,
            )
            .await?;
            let available =
                peer::select_file(&mut stream, &self.peer_identity, file_hash.0, d.file_size)
                    .await
                    .map_err(|e| AppError::InvalidState(e.to_string()))?;
            let parts = if needs_hashes {
                Some(
                    peer::request_hashset(&mut stream, file_hash.0, d.file_size)
                        .await
                        .map_err(|e| AppError::InvalidState(e.to_string()))?,
                )
            } else {
                None
            };
            Ok::<_, AppError>((stream, available, parts))
        })
        .await
        .map_err(|_| AppError::InvalidState("peer negotiation timed out".into()))??;
        if let Some(parts) = parts {
            download_handle
                .peer_hashset(d.part_number, file_hash.0, d.file_size, Some(parts))
                .await?;
        }
        let reply = candidate.reply.filter(|_| available.source_exchange);
        let mut admission = tokio::time::timeout(
            QUEUE_WAIT,
            peer::await_upload(&mut stream, file_hash.0, reply.is_some()),
        )
        .await;
        if let Some(tx) = reply {
            let _ = tx.send(match &mut admission {
                Ok(Ok(hints)) => std::mem::take(hints),
                _ => Vec::new(),
            });
        }
        admission
            .map_err(|_| AppError::InvalidState("upload queue timed out".into()))?
            .map_err(|e| AppError::InvalidState(e.to_string()))?;
        // Only one request is outstanding. Commit each completed lease
        // before requesting the next so slow responses cannot age a batch.
        for _ in 0..MAX_BLOCKS_PER_SESSION {
            let block = match download_handle
                .reserve_blocks_for_peer(d.part_number, peer_id.clone(), 1, BLOCK_SIZE)
                .await
            {
                Ok(blocks) if !blocks.is_empty() => blocks[0],
                _ => break,
            };
            let response = if available.covers(block) {
                tokio::time::timeout(
                    crate::download::service::INFLIGHT_LEASE_TIMEOUT - Duration::from_secs(1),
                    crate::download::transfer::request_block(&mut stream, file_hash.0, block),
                )
                .await
                .map_err(|_| "peer block timeout".to_owned())
                .and_then(|r| r.map_err(|err| err.to_string()))
            } else {
                Err("peer lacks requested part".into())
            };
            let result = match response {
                Ok(packet) => download_handle
                    .ingest_inbound_packet(d.part_number, peer_id.clone(), packet)
                    .await
                    .map_err(|err| err.to_string()),
                Err(err) => Err(err),
            };
            match result {
                Ok(summary) if summary.state == crate::download::PartState::Downloading => (),
                Ok(_) => break,
                Err(err) => {
                    tracing::debug!(error=%err,part=d.part_number,"peer block failed");
                    let _ = download_handle
                        .mark_block_failed_by_peer(d.part_number, peer_id.clone(), block, err)
                        .await;
                    break;
                }
            }
        }
        let _ = tokio::time::timeout(Duration::from_secs(1), peer::cancel(&mut stream)).await;
        Ok(())
    }
}

struct TransferListenerConfig {
    peer_identity: peer::Identity,
    sam_host: String,
    sam_port: u16,
    control_timeout: Duration,
    max_concurrent_transfer_streams: usize,
    session_id: String,
    keys: SamKeys,
}

struct TransferStreamGuard {
    _permit: OwnedSemaphorePermit,
    transfer_runtime_stats: Arc<crate::api::TransferRuntimeStats>,
}

impl TransferStreamGuard {
    fn new(
        permit: OwnedSemaphorePermit,
        transfer_runtime_stats: Arc<crate::api::TransferRuntimeStats>,
    ) -> Self {
        transfer_runtime_stats.increment_active_streams();
        Self {
            _permit: permit,
            transfer_runtime_stats,
        }
    }
}

impl Drop for TransferStreamGuard {
    fn drop(&mut self) {
        self.transfer_runtime_stats.decrement_active_streams();
    }
}

async fn run_transfer_accept_loop(
    config: TransferListenerConfig,
    upload_service: Arc<crate::upload::UploadService>,
    transfer_runtime_stats: Arc<crate::api::TransferRuntimeStats>,
) {
    const TRANSFER_SATURATION_WARN_INTERVAL: Duration = Duration::from_secs(30);
    let mut backoff = Duration::from_secs(1);
    let mut session_owner: Option<SamClient> = None;
    let mut last_saturation_warn_at: Option<Instant> = None;
    let transfer_stream_slots = Arc::new(Semaphore::new(config.max_concurrent_transfer_streams));
    loop {
        if session_owner.is_none() {
            match establish_stream_session_owner(
                &config.sam_host,
                config.sam_port,
                config.control_timeout,
                &config.session_id,
                &config.keys,
            )
            .await
            {
                Ok(owner) => {
                    session_owner = Some(owner);
                    backoff = Duration::from_secs(1);
                }
                Err(err) => {
                    tracing::warn!(
                        session = %config.session_id,
                        error = %err,
                        backoff_secs = backoff.as_secs(),
                        "failed to ensure transfer STREAM session; retrying"
                    );
                    tokio::time::sleep(backoff).await;
                    backoff = std::cmp::min(backoff * 2, Duration::from_secs(30));
                    continue;
                }
            }
        }

        let permit = if let Ok(permit) = Arc::clone(&transfer_stream_slots).try_acquire_owned() {
            permit
        } else {
            transfer_runtime_stats.increment_capacity_waits();
            let now = Instant::now();
            let should_warn = last_saturation_warn_at
                .is_none_or(|last| now.duration_since(last) >= TRANSFER_SATURATION_WARN_INTERVAL);
            if should_warn {
                last_saturation_warn_at = Some(now);
                tracing::warn!(
                    session = %config.session_id,
                    limit = config.max_concurrent_transfer_streams,
                    active = transfer_runtime_stats.snapshot().active_streams,
                    "transfer STREAM capacity reached; waiting before next accept"
                );
            }
            let Ok(permit) = Arc::clone(&transfer_stream_slots).acquire_owned().await else {
                continue;
            };
            permit
        };
        match crate::i2p::sam::SamStream::accept_with_timeout(
            &config.sam_host,
            config.sam_port,
            &config.session_id,
            config.control_timeout,
        )
        .await
        {
            Ok((stream, peer_dest)) => {
                backoff = Duration::from_secs(1);
                let upload_service = Arc::clone(&upload_service);
                let peer_identity = config.peer_identity;
                let guard = TransferStreamGuard::new(permit, Arc::clone(&transfer_runtime_stats));
                tokio::spawn(async move {
                    if let Err(err) = handle_transfer_stream(
                        stream,
                        peer_dest,
                        upload_service,
                        peer_identity,
                        guard,
                    )
                    .await
                    {
                        tracing::debug!(error = %err, "transfer stream handler exited with error");
                    }
                });
            }
            Err(err) => {
                transfer_runtime_stats.increment_accept_errors();
                drop(permit);
                if is_invalid_stream_session(&err) {
                    session_owner = None;
                }
                tracing::warn!(
                    session = %config.session_id,
                    error = %err,
                    backoff_secs = backoff.as_secs(),
                    "transfer STREAM accept failed; retrying"
                );
                tokio::time::sleep(backoff).await;
                backoff = std::cmp::min(backoff * 2, Duration::from_secs(30));
            }
        }
    }
}

async fn handle_transfer_stream(
    mut stream: crate::i2p::sam::SamStream,
    peer_dest: Option<String>,
    upload_service: Arc<crate::upload::UploadService>,
    local: peer::Identity,
    _guard: TransferStreamGuard,
) -> AppResult<()> {
    handle_transfer_io(
        &mut stream,
        peer_dest.as_deref(),
        Arc::clone(&upload_service),
        local,
    )
    .await
}

async fn handle_transfer_io<S>(
    stream: &mut S,
    peer_dest: Option<&str>,
    upload_service: Arc<crate::upload::UploadService>,
    local: peer::Identity,
) -> AppResult<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    const UPLOAD_ACTIVITY_TTL: Duration = Duration::from_secs(15);
    const TRANSFER_IO_TIMEOUT: Duration = Duration::from_secs(30);
    let peer_label = peer_dest.unwrap_or("unknown");

    let hash = tokio::time::timeout(
        TRANSFER_IO_TIMEOUT,
        peer::begin_upload(stream, &local, &upload_service),
    )
    .await
    .map_err(|_| AppError::InvalidState("peer handshake timeout".into()))?
    .map_err(|err| AppError::InvalidState(err.to_string()))?;
    let _slot = tokio::time::timeout(
        QUEUE_WAIT,
        peer::grant_upload(stream, &upload_service, peer_dest, hash),
    )
    .await
    .map_err(|_| AppError::InvalidState("upload queue timeout".into()))?
    .map_err(|err| AppError::InvalidState(err.to_string()))?;
    loop {
        let request =
            match tokio::time::timeout(TRANSFER_IO_TIMEOUT, peer::next_request(stream, hash)).await
            {
                Ok(Ok(Some(request))) => request,
                Ok(Ok(None)) | Err(_) => return Ok(()),
                Ok(Err(crate::download::transfer::TransferError::Io(err)))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    return Ok(());
                }
                Ok(Err(err)) => return Err(AppError::InvalidState(err.to_string())),
            };
        let hash_hex = crate::kad::KadId(request.file_hash).to_hex_lower();

        for block in request.blocks {
            let bytes = upload_service
                .read_block(&hash, block.start, block.end)
                .await?;
            upload_service.note_sending(
                &hash_hex,
                peer_label,
                block.start,
                block.end,
                UPLOAD_ACTIVITY_TTL,
                crate::upload::UploadPayloadSource::SharedFile,
            );
            let sent = tokio::time::timeout(
                TRANSFER_IO_TIMEOUT,
                peer::send_block(stream, hash, block, &bytes),
            )
            .await;
            upload_service.note_terminal(
                &hash_hex,
                peer_label,
                block.start,
                block.end,
                if matches!(&sent, Ok(Ok(()))) {
                    crate::upload::UploadTerminalReason::Completed
                } else {
                    crate::upload::UploadTerminalReason::Dropped
                },
            );
            sent.map_err(|_| AppError::InvalidState("upload write timed out".into()))?
                .map_err(|err| AppError::InvalidState(err.to_string()))?;
        }
    }
}

async fn establish_stream_session_owner(
    sam_host: &str,
    sam_port: u16,
    control_timeout: Duration,
    session_id: &str,
    keys: &SamKeys,
) -> AppResult<SamClient> {
    let mut sam = SamClient::connect_hello(sam_host, sam_port, "3.0", "3.3")
        .await?
        .with_timeout(control_timeout);
    sam.session_create_idempotent(session_id, &keys.priv_key)
        .await?;
    Ok(sam)
}

fn is_invalid_stream_session(err: &SamError) -> bool {
    match err {
        SamError::ReplyError {
            result, message, ..
        } => {
            result.as_deref() == Some("INVALID_ID")
                || message
                    .as_deref()
                    .map(|m| m.to_ascii_uppercase().contains("INVALID_ID"))
                    .unwrap_or(false)
        }
        _ => false,
    }
}

async fn load_or_create_sam_keys(
    sam: &mut SamClient,
    path: &Path,
    label: &str,
) -> AppResult<SamKeys> {
    tracing::info!(path = %path.display(), label, "SAM keys file");
    let sam_keys: Option<SamKeys> = SamKeys::load(path).await?;
    let keys: SamKeys = if let Some(k) = sam_keys {
        k
    } else {
        tracing::info!(
            label,
            "No SAM destination configured; generating new identity"
        );

        let (generated_priv, generated_pub) = sam.dest_generate().await?;
        tracing::info!(
            label,
            priv_len = generated_priv.len(),
            pub_len = generated_pub.len(),
            "DEST generated"
        );

        let keys = SamKeys {
            pub_key: generated_pub,
            priv_key: generated_priv,
        };
        SamKeys::store(path, &keys).await?;
        tracing::info!(path = %path.display(), label, "saved SAM keys");
        keys
    };

    tracing::info!(
        label,
        priv_len = keys.priv_key.trim().len(),
        pub_len = keys.pub_key.trim().len(),
        path = %path.display(),
        "SAM keys ready"
    );
    Ok(keys)
}

fn decode_sam_destination(
    pub_key: &str,
    label: &str,
) -> AppResult<[u8; crate::kad::wire::I2P_DEST_LEN]> {
    let my_dest_bytes = crate::i2p::b64::decode(pub_key)?;
    if my_dest_bytes.len() != crate::kad::wire::I2P_DEST_LEN {
        return Err(AppError::InvalidState(format!(
            "decoded {label} PUB key has wrong length: {} bytes (expected {})",
            my_dest_bytes.len(),
            crate::kad::wire::I2P_DEST_LEN
        )));
    }
    let mut dest = [0u8; crate::kad::wire::I2P_DEST_LEN];
    dest.copy_from_slice(&my_dest_bytes);
    Ok(dest)
}

fn maybe_auto_open_ui(enabled: bool, port: u16, token_path: PathBuf) {
    if !enabled {
        tracing::info!("UI auto-open disabled by config (general.auto_open_ui=false)");
        return;
    }

    tokio::spawn(async move {
        let url = format!("http://localhost:{port}/index.html");
        let ready = wait_for_ui_bootstrap(port, &token_path, Duration::from_secs(30)).await;
        if !ready {
            tracing::warn!(
                port,
                path = %token_path.display(),
                "UI auto-open skipped: API/UI/token did not become ready before timeout"
            );
            return;
        }
        if let Err(err) = open_url_in_default_browser(&url).await {
            tracing::warn!(url = %url, error = %err, "failed to auto-open UI in browser");
            return;
        }
        tracing::info!(url = %url, "opened UI in default browser");
    });
}

async fn wait_for_ui_bootstrap(port: u16, token_path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !token_path.exists() {
            tokio::time::sleep(Duration::from_millis(250)).await;
            continue;
        }

        let api_ok = http_get_status(port, "/api/v1/health")
            .await
            .is_some_and(|s| s == 200);
        let ui_ok = http_get_status(port, "/index.html")
            .await
            .is_some_and(|s| s == 200);
        if api_ok && ui_ok {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    false
}

async fn http_get_status(port: u16, path: &str) -> Option<u16> {
    let mut stream = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .ok()?;
    let req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).await.ok()?;

    let mut buf = [0u8; 256];
    let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf))
        .await
        .ok()?
        .ok()?;
    let line_end = buf[..n].iter().position(|b| *b == b'\n')?;
    let line = std::str::from_utf8(&buf[..line_end]).ok()?.trim();
    let mut parts = line.split_whitespace();
    let _http = parts.next()?;
    parts.next()?.parse::<u16>().ok()
}

async fn open_url_in_default_browser(url: &str) -> AppResult<()> {
    #[cfg(target_os = "windows")]
    let status = tokio::process::Command::new("cmd")
        .arg("/C")
        .arg("start")
        .arg("")
        .arg(url)
        .status()
        .await?;

    #[cfg(target_os = "macos")]
    let status = tokio::process::Command::new("open")
        .arg(url)
        .status()
        .await?;

    #[cfg(all(unix, not(target_os = "macos")))]
    let status = tokio::process::Command::new("xdg-open")
        .arg(url)
        .status()
        .await?;

    if !status.success() {
        return Err(AppError::BrowserOpenFailed);
    }
    Ok(())
}

async fn try_download_nodes2_dat(
    sam: &mut SamClient,
    sam_host: &str,
    sam_port: u16,
    base_session_name: &str,
    _priv_key: &str,
    out: &Path,
) -> AppResult<Vec<crate::nodes::imule::ImuleNode>> {
    let url = "http://www.imule.i2p/nodes2.dat";
    let (host, port, path) = parse_http_url(url)?;
    if port != 80 {
        return Err(AppError::InvalidState(format!(
            "only port 80 is supported for now (got {port})"
        )));
    }

    // Resolve eepsite hostname to destination.
    let dest = match sam.naming_lookup(host).await {
        Ok(d) => d,
        Err(err) if host.starts_with("www.") => {
            let alt = &host["www.".len()..];
            tracing::warn!(
                host,
                alt,
                error = %err,
                "NAMING LOOKUP failed; trying without 'www.'"
            );
            sam.naming_lookup(alt).await?
        }
        Err(err) => return Err(AppError::Sam(err)),
    };

    // Ensure a STREAM session exists for outgoing HTTP.
    //
    // NOTE: SAM typically forbids attaching the same Destination to multiple sessions. Since we
    // already use our configured Destination for the KAD datagram session, create a temporary
    // Destination just for this download (iMule uses separate tcp/udp privkeys as well).
    let stream_id = format!("{base_session_name}-stream");
    let (stream_priv, _stream_pub) = sam.dest_generate().await?;

    let _ = sam.session_destroy(&stream_id).await;
    sam.session_create(
        "STREAM",
        &stream_id,
        &stream_priv,
        ["i2cp.messageReliability=BestEffort"],
    )
    .await?;

    let stream = crate::i2p::sam::SamStream::connect(sam_host, sam_port, &stream_id, &dest).await?;
    let resp =
        crate::i2p::http::http_get_bytes(stream, host, path, Duration::from_secs(60)).await?;

    if resp.status != 200 {
        return Err(AppError::InvalidState(format!(
            "nodes2.dat download returned HTTP {}",
            resp.status
        )));
    }

    // Persist to configured bootstrap path for reproducible future runs.
    if let Some(parent) = out.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let tmp = out.with_extension("tmp");
    tokio::fs::write(&tmp, &resp.body).await?;
    tokio::fs::rename(&tmp, &out).await?;

    let nodes = crate::nodes::imule::parse_nodes_dat(&resp.body)?;

    tracing::info!(url, path = %out.display(), count = nodes.len(), "downloaded fresh nodes.dat over I2P");
    let _ = sam.session_destroy(&stream_id).await;
    Ok(nodes)
}

fn parse_http_url(url: &str) -> AppResult<(&str, u16, &str)> {
    let url = url.strip_prefix("http://").ok_or_else(|| {
        AppError::InvalidState(format!("only http:// URLs are supported (got '{url}')"))
    })?;

    let (host_port, path) = match url.find('/') {
        Some(i) => (&url[..i], &url[i..]),
        None => (url, "/"),
    };

    let (host, port) = if let Some((h, p)) = host_port.split_once(':') {
        (h, p.parse::<u16>()?)
    } else {
        (host_port, 80)
    };
    Ok((host, port, path))
}

fn resolve_path(data_dir: &str, p: &str) -> PathBuf {
    let path = Path::new(p);
    if path.is_absolute() {
        return path.to_path_buf();
    }
    Path::new(data_dir).join(path)
}

fn pick_nodes_dat(preferred: &Path, initseed: &Path, fallback: &Path) -> (PathBuf, &'static str) {
    if preferred.exists() {
        return (preferred.to_path_buf(), "primary");
    }

    // Only fall back automatically for the default `data/nodes.dat` case.
    let preferred_name = preferred.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if preferred_name != "nodes.dat" {
        return (preferred.to_path_buf(), "custom");
    }

    if initseed.exists() {
        return (initseed.to_path_buf(), "initseed");
    }
    if fallback.exists() {
        return (fallback.to_path_buf(), "fallback");
    }

    (preferred.to_path_buf(), "missing")
}

async fn create_kad_socket(
    config: &Config,
    sam: &mut SamClient,
    kad_session_id: &str,
    keys: &SamKeys,
) -> AppResult<SamKadSocket> {
    Ok(match config.sam.datagram_transport {
        SamDatagramTransport::Tcp => {
            let mut dg = SamDatagramTcp::connect(&config.sam.host, config.sam.port)
                .await?
                .with_timeout(Duration::from_secs(config.sam.control_timeout_secs));
            dg.hello("3.0", "3.3").await?;

            let mut attempt = 0u32;
            let mut backoff = Duration::from_secs(1);
            loop {
                attempt += 1;
                let res = dg
                    .session_create_datagram(
                        kad_session_id,
                        &keys.priv_key,
                        ["i2cp.messageReliability=BestEffort"],
                    )
                    .await;

                match res {
                    Ok(_) => break,
                    Err(err) => {
                        // Recoverable-ish: the session already exists (common after a reconnect).
                        let is_dup_id = matches!(
                            &err,
                            crate::i2p::sam::SamError::ReplyError {
                                result: Some(r),
                                ..
                            } if r == "DUPLICATED_ID"
                        );
                        let is_dup_msg = err.to_string().contains("Session already exists")
                            || err.to_string().contains("Duplicate");

                        if is_dup_id || is_dup_msg {
                            tracing::warn!(
                                session = %kad_session_id,
                                "SAM session exists; destroying and retrying"
                            );
                            let _ = dg.session_destroy(kad_session_id).await;
                        } else if err.to_string().contains("duplicate destination")
                            || err.to_string().contains("Failed to build tunnels")
                            || err.to_string().contains("Disconnected from router")
                        {
                            tracing::warn!(
                                session = %kad_session_id,
                                attempt,
                                backoff_secs = backoff.as_secs(),
                                error = %err,
                                "SAM session creation failed; retrying after backoff"
                            );
                            tokio::time::sleep(backoff).await;
                            backoff = std::cmp::min(backoff * 2, Duration::from_secs(60));
                        } else {
                            return Err(AppError::Sam(err));
                        }

                        if attempt >= 8 {
                            return Err(AppError::Sam(err));
                        }
                        continue;
                    }
                }
            }

            tracing::info!(
                session = %kad_session_id,
                transport = "tcp",
                "SAM DATAGRAM session ready"
            );
            SamKadSocket::Tcp(dg)
        }

        SamDatagramTransport::UdpForward => {
            let sam_host_ip: IpAddr = config.sam.host.parse()?;
            let sam_forward_ip: IpAddr = config.sam.forward_host.parse()?;

            if sam_forward_ip.is_loopback() && !sam_host_ip.is_loopback() {
                tracing::warn!(
                    sam_host = %sam_host_ip,
                    forward_host = %sam_forward_ip,
                    "sam.forward_host is loopback but the SAM bridge is remote; UDP forwarding will not reach this process"
                );
            }
            if config.sam.forward_port == 0 && sam_host_ip != sam_forward_ip {
                tracing::warn!(
                    sam_host = %sam_host_ip,
                    forward_host = %sam_forward_ip,
                    "sam.forward_port=0 (ephemeral) with remote SAM bridge; consider setting a fixed forward_port and opening/mapping it for UDP"
                );
            }

            let bind_ip = if sam_forward_ip.is_loopback() {
                IpAddr::V4(Ipv4Addr::LOCALHOST)
            } else {
                IpAddr::V4(Ipv4Addr::UNSPECIFIED)
            };

            let dg: SamDatagramSocket = SamDatagramSocket::bind_for_forwarding(
                kad_session_id.to_string(),
                sam_host_ip,
                config.sam.udp_port,
                bind_ip,
                config.sam.forward_port,
            )
            .await?;

            // Create SAM datagram session (idempotent-ish).
            let mut attempt = 0u32;
            let mut backoff = Duration::from_secs(1);
            loop {
                attempt += 1;
                let res = sam
                    .session_create_datagram_forward(
                        kad_session_id,
                        &keys.priv_key,
                        dg.forward_port()?,
                        sam_forward_ip,
                        ["i2cp.messageReliability=BestEffort"],
                    )
                    .await;

                match res {
                    Ok(_) => break,
                    Err(err) => {
                        let is_dup_id = matches!(
                            &err,
                            crate::i2p::sam::SamError::ReplyError {
                                result: Some(r),
                                ..
                            } if r == "DUPLICATED_ID"
                        );
                        let is_dup_msg = err.to_string().contains("Session already exists")
                            || err.to_string().contains("Duplicate");

                        if is_dup_id || is_dup_msg {
                            tracing::warn!(
                                session = %kad_session_id,
                                "SAM session exists; destroying and retrying"
                            );
                            let _ = sam.session_destroy(kad_session_id).await;
                        } else if err.to_string().contains("duplicate destination")
                            || err.to_string().contains("Failed to build tunnels")
                            || err.to_string().contains("Disconnected from router")
                        {
                            tracing::warn!(
                                session = %kad_session_id,
                                attempt,
                                backoff_secs = backoff.as_secs(),
                                error = %err,
                                "SAM session creation failed; retrying after backoff"
                            );
                            tokio::time::sleep(backoff).await;
                            backoff = std::cmp::min(backoff * 2, Duration::from_secs(60));
                        } else {
                            return Err(AppError::Sam(err));
                        }

                        if attempt >= 8 {
                            return Err(AppError::Sam(err));
                        }
                        continue;
                    }
                }
            }

            tracing::info!(
                session = %kad_session_id,
                transport = "udp_forward",
                forward = %dg.forward_addr()?,
                sam_udp = %dg.sam_udp_addr(),
                "SAM DATAGRAM session ready"
            );
            SamKadSocket::UdpForward(dg)
        }
    })
}

fn is_recoverable_sam_kad_error(err: &crate::kad::service::KadServiceError) -> bool {
    // We treat SAM socket loss / framing desync as recoverable: re-create the session and keep
    // the Kad service running.
    //
    // Prefer typed SAM errors when available, but keep a defensive string fallback since
    // not every path has been migrated yet.
    if let crate::kad::service::KadServiceError::Sam(sam) = err {
        return matches!(
            sam,
            SamError::Closed
                | SamError::Timeout { .. }
                | SamError::Io { .. }
                | SamError::BadFrame { .. }
                | SamError::FramingDesync { .. }
        );
    }

    false
}

async fn ensure_nodes_seed_files(initseed: &Path, fallback: &Path) {
    // We intentionally keep this best-effort: failures should not prevent startup.
    let _ = tokio::fs::create_dir_all(initseed.parent().unwrap_or_else(|| Path::new("data"))).await;

    // Bundled seed snapshot for first-run bootstrapping.
    // This is embedded in the binary so distributed builds don't require extra files.
    const INITSEED_BYTES: &[u8] = include_bytes!("../assets/nodes.initseed.dat");

    if !initseed.exists() {
        let tmp = initseed.with_extension("tmp");
        if tokio::fs::write(&tmp, INITSEED_BYTES).await.is_ok()
            && tokio::fs::rename(&tmp, initseed).await.is_ok()
        {
            tracing::info!(
                dst = %initseed.display(),
                bytes = INITSEED_BYTES.len(),
                "created nodes.initseed.dat from embedded initseed"
            );
        }
    }

    if !fallback.exists() {
        // For now, fallback is just a copy of initseed. We can evolve this later into a
        // "last-known-good" snapshot if desired.
        let src_bytes = if initseed.exists() {
            tokio::fs::read(initseed).await.ok()
        } else {
            Some(INITSEED_BYTES.to_vec())
        };

        if let Some(bytes) = src_bytes {
            let tmp = fallback.with_extension("tmp");
            if tokio::fs::write(&tmp, &bytes).await.is_ok()
                && tokio::fs::rename(&tmp, fallback).await.is_ok()
            {
                tracing::info!(
                    dst = %fallback.display(),
                    bytes = bytes.len(),
                    "created nodes.fallback.dat from initseed"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    mod hashset;
    use super::{handle_transfer_io, peer};
    fn identity() -> peer::Identity {
        peer::Identity::new(&[1; 387], [0; 387])
    }
    use crate::download::service::BlockRange;
    use crate::download::transfer::{PROTOCOL_EDONKEY, TransferPacket, write_packet};
    use crate::share::SharedLibrary;
    use crate::upload::UploadService;
    use std::sync::Arc;
    use tokio::sync::RwLock;

    #[tokio::test]
    async fn transfer_round_trip_verifies_a_real_zero_filled_file() {
        use crate::download::{CreateDownloadRequest, DownloadServiceConfig, PartState};
        use crate::share::{canonicalize_share_roots, index_shared_files};

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("rust-mule-transfer-{}-{nonce}", std::process::id()));
        let shared = root.join("share");
        let data = root.join("data");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(shared.join("zeros.bin"), [0; 5]).unwrap();
        let roots = canonicalize_share_roots(&[shared.display().to_string()], &data).unwrap();
        let library = index_shared_files(&roots).unwrap();
        let file = &library.files()[0];
        let hash = file.file_id.0;
        let cfg = DownloadServiceConfig::from_data_dir(&data);
        let (handle, _status, join) = crate::download::start_service(cfg.clone()).await.unwrap();
        let download = handle
            .create_download(CreateDownloadRequest {
                file_name: "zeros.bin".into(),
                file_size: file.file_size,
                file_hash_md4_hex: file.file_hash_md4_hex.clone(),
            })
            .await
            .unwrap();
        let part = download.part_number;
        let blocks = handle.reserve_blocks(part, 1, 5).await.unwrap();
        let uploads = Arc::new(UploadService::new(Arc::new(RwLock::new(library))));
        let (mut client, mut server) = tokio::io::duplex(1024);
        let handler = tokio::spawn(async move {
            handle_transfer_io(&mut server, Some("peer-b64"), uploads, identity()).await
        });
        peer::select_file(&mut client, &identity(), hash, 5)
            .await
            .unwrap();
        peer::await_upload(&mut client, hash, false).await.unwrap();
        let packet = crate::download::transfer::request_block(&mut client, hash, blocks[0])
            .await
            .unwrap();
        peer::cancel(&mut client).await.unwrap();
        drop(client);
        handler.await.unwrap().unwrap();
        let result = handle
            .ingest_inbound_packet(part, "local".into(), packet)
            .await
            .unwrap();
        assert_eq!(result.state, PartState::Completed);
        assert_eq!(
            std::fs::read(cfg.incoming_dir.join("zeros.bin")).unwrap(),
            [0; 5]
        );
        handle.shutdown().await.unwrap();
        join.await.unwrap().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn transfer_handler_rejects_requests_before_greeting() {
        let upload_service = Arc::new(UploadService::new(Arc::new(RwLock::new(
            SharedLibrary::default(),
        ))));
        let file_hash = [0x33; 16];
        let block = BlockRange { start: 8, end: 11 };
        let request = TransferPacket::requestparts(file_hash, &[block]).expect("request packet");
        let (mut client, mut server) = tokio::io::duplex(1024);

        let handler = tokio::spawn({
            let upload_service = Arc::clone(&upload_service);
            async move {
                handle_transfer_io(&mut server, Some("peer-b64"), upload_service, identity()).await
            }
        });

        write_packet(&mut client, &request)
            .await
            .expect("write request");
        assert!(handler.await.expect("handler join").is_err());
        let mut bytes = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut client, &mut bytes)
            .await
            .unwrap();
        assert!(bytes.is_empty());
        let snapshot =
            upload_service.snapshot_for_hash(&crate::kad::KadId(file_hash).to_hex_lower());
        assert_eq!(snapshot.total_requests, 0);
    }

    #[tokio::test]
    async fn transfer_handler_rejects_unexpected_opcode() {
        let upload_service = Arc::new(UploadService::new(Arc::new(RwLock::new(
            SharedLibrary::default(),
        ))));
        let packet = TransferPacket::new(PROTOCOL_EDONKEY, 0x01, vec![]).expect("packet");
        let (mut client, mut server) = tokio::io::duplex(1024);

        let handler = tokio::spawn({
            let upload_service = Arc::clone(&upload_service);
            async move { handle_transfer_io(&mut server, None, upload_service, identity()).await }
        });

        write_packet(&mut client, &packet)
            .await
            .expect("write packet");
        drop(client);
        let err = handler
            .await
            .expect("handler join")
            .expect_err("unexpected opcode must fail");
        assert!(err.to_string().contains("unexpected transfer opcode 0x01"));
    }
}
