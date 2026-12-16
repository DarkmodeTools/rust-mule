pub mod errors;
pub mod hash;
pub mod legacy;
pub mod protocol;
pub mod service;
pub mod store;
pub mod transfer;
pub mod types;

pub use errors::{DownloadError, DownloadStoreError};
pub use service::{
    CreateDownloadRequest, DownloadCommand, DownloadServiceConfig, DownloadServiceHandle,
    DownloadServiceStatus, DownloadSummary, start_service,
};
pub use store::{
    ByteRange, KnownMetEntry, LoadedMetSource, PART_MET_VERSION, PartMet, PartState,
    RecoveredDownload,
};
pub use types::DownloadId;
