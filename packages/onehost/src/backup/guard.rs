use std::path::PathBuf;

use crate::hypervisor::traits::Hypervisor;
use crate::storage::QemuImgStorage;

/// Information tracking an individual active snapshot device during live backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveSnapshotInfo {
    pub target_device: String,
    pub base_path: PathBuf,
    pub snapshot_path: PathBuf,
}

/// RAII scope guard guaranteeing that active disk snapshots are collapsed via `blockcommit`
/// and unlinked if backup fails, panics, or is interrupted, preventing dangling `.snap` chains.
pub struct SnapshotCleanupGuard<'a, H: Hypervisor> {
    hypervisor: &'a H,
    storage: &'a QemuImgStorage,
    domain_name: String,
    snapshots: Vec<ActiveSnapshotInfo>,
    armed: bool,
}

impl<'a, H: Hypervisor> SnapshotCleanupGuard<'a, H> {
    /// Creates and arms a new snapshot cleanup guard.
    pub fn new(
        hypervisor: &'a H,
        storage: &'a QemuImgStorage,
        domain_name: impl Into<String>,
        snapshots: Vec<ActiveSnapshotInfo>,
    ) -> Self {
        Self {
            hypervisor,
            storage,
            domain_name: domain_name.into(),
            snapshots,
            armed: true,
        }
    }

    /// Disarms the guard when snapshots have been cleanly committed and unlinked.
    pub fn disarm(&mut self) {
        self.armed = false;
    }

    /// Returns whether the guard is currently armed.
    pub fn is_armed(&self) -> bool {
        self.armed
    }

    /// Returns the active snapshots protected by this guard.
    pub fn snapshots(&self) -> &[ActiveSnapshotInfo] {
        &self.snapshots
    }
}

impl<'a, H: Hypervisor> Drop for SnapshotCleanupGuard<'a, H> {
    fn drop(&mut self) {
        if self.armed {
            tracing::warn!(
                domain_name = %self.domain_name,
                "Snapshot cleanup guard triggered; executing rollback blockcommit on active snapshots"
            );
            let cleanup_results: Vec<_> = self
                .snapshots
                .iter()
                .map(|snapshot| {
                    let blockcommit_result = self.hypervisor.blockcommit(
                        &self.domain_name,
                        &snapshot.target_device,
                        Some(&snapshot.base_path),
                        Some(&snapshot.snapshot_path),
                        true,
                        true,
                    );

                    match &blockcommit_result {
                        Ok(()) => {
                            if let Err(delete_error) =
                                self.storage.delete_image(&snapshot.snapshot_path)
                            {
                                tracing::error!(
                                    domain_name = %self.domain_name,
                                    target_device = %snapshot.target_device,
                                    snapshot_path = %snapshot.snapshot_path.display(),
                                    error = %delete_error,
                                    "Failed to unlink rolled-back snapshot file during cleanup guard drop"
                                );
                            }
                        }
                        Err(error) => {
                            tracing::error!(
                                domain_name = %self.domain_name,
                                target_device = %snapshot.target_device,
                                error = %error,
                                "Failed to execute rollback blockcommit during snapshot cleanup guard drop"
                            );
                        }
                    }

                    blockcommit_result
                })
                .collect();
            drop(cleanup_results);
        }
    }
}
