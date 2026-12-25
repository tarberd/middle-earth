use std::path::{Path, PathBuf};

use crate::backup::model::BackupManifest;
use crate::backup::{BackupError, RestoreError};
use crate::storage::{QemuImgStorage, StorageError};

/// Backup directory with no committed `manifest.json` (`BackupAbsent -> BackupCommitted`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupAbsent {
    pub backup_dir: PathBuf,
}

/// Completed, immutable backup archive committed with its `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupCommitted {
    pub backup_dir: PathBuf,
    pub manifest: BackupManifest,
}

/// Canonical observed state of a staged backup archive directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupArchiveState {
    Absent(BackupAbsent),
    Committed(Box<BackupCommitted>),
}

/// Authoritative observer for a backup archive directory.
pub fn observe_backup_archive(
    storage: &QemuImgStorage,
    backup_dir: &Path,
) -> Result<BackupArchiveState, RestoreError> {
    let manifest_path = backup_dir.join("manifest.json");
    match storage.read_file(&manifest_path) {
        Ok(manifest_content) => {
            let manifest: BackupManifest = serde_json::from_str(&manifest_content)?;
            Ok(BackupArchiveState::Committed(Box::new(BackupCommitted {
                backup_dir: backup_dir.to_path_buf(),
                manifest,
            })))
        }
        Err(StorageError::SourceFileNotFound { .. }) => {
            Ok(BackupArchiveState::Absent(BackupAbsent {
                backup_dir: backup_dir.to_path_buf(),
            }))
        }
        Err(storage_error) => Err(RestoreError::from(storage_error)),
    }
}

impl BackupAbsent {
    /// Transition: `BackupAbsent -> BackupCommitted`.
    /// Serializes and writes `manifest.json` as the final commit marker of a backup archive.
    pub fn commit_manifest(
        self,
        storage: &QemuImgStorage,
        manifest: BackupManifest,
    ) -> Result<BackupCommitted, BackupError> {
        let manifest_json = serde_json::to_string_pretty(&manifest)?;
        storage.write_file(&self.backup_dir.join("manifest.json"), &manifest_json)?;
        Ok(BackupCommitted {
            backup_dir: self.backup_dir,
            manifest,
        })
    }
}
