pub mod archive;
pub mod engine;
pub mod guard;
pub mod model;
pub mod restore;

use std::path::PathBuf;
use thiserror::Error;

use crate::config::validation::ManifestValidationError;
use crate::domain::element::DomainXmlParseError;
use crate::hypervisor::traits::{DomainState, HypervisorError};
use crate::storage::StorageError;

pub use archive::{BackupAbsent, BackupArchiveState, BackupCommitted, observe_backup_archive};
pub use engine::{
    BackupEngine, format_epoch_seconds_to_backup_dir_name, generate_utc_backup_dir_name,
};
pub use guard::{ActiveSnapshotInfo, SnapshotCleanupGuard};
pub use model::{
    BackupConsistencyLevel, BackupManifest, BackupOptions, DiskBackupEntry, RestoreOptions,
};
pub use restore::RestoreEngine;

/// Enumerates errors that can occur during backup operations.
#[derive(Debug, Error)]
pub enum BackupError {
    #[error("Hypervisor error during backup: {0}")]
    HypervisorError(#[from] HypervisorError),

    #[error("Storage error during backup: {0}")]
    StorageError(#[from] StorageError),

    #[error("Instance '{instance_name}' has no attached disks with backing storage")]
    NoDisksFound { instance_name: String },

    #[error("Domain '{instance_name}' is in unsupported state '{state:?}' for backup")]
    UnsupportedDomainState {
        instance_name: String,
        state: DomainState,
    },

    #[error("Failed to parse domain XML: {0}")]
    XmlParseError(#[from] DomainXmlParseError),

    #[error("Failed to serialize backup manifest to JSON: {0}")]
    JsonSerializationError(#[from] serde_json::Error),

    #[error("Domain XML for '{instance_name}' is missing NVRAM path")]
    MissingNvramPath { instance_name: String },

    #[error("Domain XML for '{instance_name}' is missing UUID element")]
    MissingInstanceUuid { instance_name: String },

    #[error("Invalid instance UUID: {0}")]
    InvalidInstanceUuid(#[from] ManifestValidationError),

    #[error(
        "Dangling active backup snapshot '{snapshot_path}' for '{instance_name}' ({target_device}) has no backing file to recover onto"
    )]
    DanglingSnapshotMissingBackingFile {
        instance_name: String,
        target_device: String,
        snapshot_path: PathBuf,
    },

    #[error(
        "Offline domain '{instance_name}' ({target_device}) is still attached to dangling backup snapshot '{snapshot_path}'; start the domain to auto-recover or commit the snapshot before offline backup"
    )]
    DanglingOfflineSnapshot {
        instance_name: String,
        target_device: String,
        snapshot_path: PathBuf,
    },

    #[error("I/O error during backup: {0}")]
    IoError(#[from] std::io::Error),
}

/// Enumerates errors that can occur during restore operations.
#[derive(Debug, Error)]
pub enum RestoreError {
    #[error("Hypervisor error during restore: {0}")]
    HypervisorError(#[from] HypervisorError),

    #[error("Storage error during restore: {0}")]
    StorageError(#[from] StorageError),

    #[error("Domain '{instance_name}' already exists in hypervisor")]
    DomainAlreadyExists { instance_name: String },

    #[error(
        "Cannot overwrite active domain '{instance_name}' in state '{state:?}': shut it down before restoring"
    )]
    DomainNotShutoff {
        instance_name: String,
        state: DomainState,
    },

    #[error("Storage pool could not be resolved for restore: no target pool specified")]
    UnresolvedStoragePool,

    #[error("Base image not found at '{path}'")]
    BaseImageNotFound { path: PathBuf },

    #[error(
        "Backup manifest references base image '{filename}' without required golden_master_sha256 checksum"
    )]
    MissingBaseImageChecksum { filename: String },

    #[error(
        "Base image SHA-256 checksum mismatch at '{path}': expected '{expected}', found '{actual}'"
    )]
    BaseImageChecksumMismatch {
        path: PathBuf,
        expected: String,
        actual: String,
    },

    #[error("Failed to parse backup manifest JSON: {0}")]
    ManifestParseError(#[from] serde_json::Error),

    #[error("Failed to parse domain XML: {0}")]
    XmlParseError(#[from] DomainXmlParseError),

    #[error("Backup manifest has empty disks list for '{instance_name}'")]
    EmptyDisks { instance_name: String },

    #[error("Domain XML is missing required NVRAM path")]
    MissingNvramPath,

    #[error(
        "Domain XML in backup for instance '{instance_name}' is missing <metadata><onehost:instance os-disk='...'/>"
    )]
    MissingOsDiskMetadata { instance_name: String },

    #[error("I/O error during restore: {0}")]
    IoError(#[from] std::io::Error),
}
