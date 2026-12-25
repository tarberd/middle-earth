use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::domain::diff::DomainXmlDiffer;
use crate::domain::template::DomainTemplateEngine;
use crate::hypervisor::traits::{BlockDeviceInfo, DomainInfo, Hypervisor, HypervisorError};
use crate::lifecycle::{LifecycleError, find_primary_disk_path};
use crate::storage::{ImageInspectionInfo, QemuImgStorage, StorageError};

/// Returns the canonical external snapshot filename used during live backups.
pub fn backup_snapshot_filename(instance_name: &str, target_device: &str) -> String {
    format!("{instance_name}.{target_device}.snap")
}

/// Returns true when a block device source path represents a dangling `.snap` backup overlay.
pub fn is_dangling_snapshot_path(path: &Path) -> bool {
    path.extension().and_then(OsStr::to_str) == Some("snap")
}

/// Observed dangling external backup snapshot attached to a domain block device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DanglingSnapshotInfo {
    pub target_device: String,
    pub snapshot_path: PathBuf,
    pub backing_file: Option<PathBuf>,
}

/// Why a defined domain's primary OS storage cannot be treated as a clean `Base <- Overlay` chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrokenStorageReason {
    /// Domain XML has no `<metadata><onehost:instance os-disk='...'/>` declaration.
    MissingOsDiskMetadata,
    /// Declared `os-disk` target device is not attached with a file source in libvirt.
    DetachedOsDisk { target_device: String },
    /// Attached OS disk source path does not exist on the host filesystem.
    MissingOverlayFile {
        target_device: String,
        path: PathBuf,
    },
}

/// Canonical observed storage-chain state for a defined libvirt domain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObservedStorageState {
    /// One or more `.snap` overlays remain attached from an interrupted live backup.
    DanglingSnapshot {
        snapshots: Vec<DanglingSnapshotInfo>,
    },
    /// Primary OS disk metadata, attachment, or overlay file is missing.
    Broken { reason: BrokenStorageReason },
    /// Clean `Base <- Overlay` storage chain verified on disk.
    CleanOverlay {
        target_device: String,
        overlay_path: PathBuf,
        inspection: ImageInspectionInfo,
    },
}

/// Complete live snapshot of a defined libvirt domain observed from hypervisor and storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedDomain {
    pub info: DomainInfo,
    pub is_managed: bool,
    pub current_xml: String,
    pub attached_devices: Vec<BlockDeviceInfo>,
    pub os_disk_target: Option<String>,
    pub storage: ObservedStorageState,
}

impl ObservedDomain {
    /// Returns the attached OS disk source path if `os_disk_target` is declared and attached.
    pub fn primary_disk_path(&self) -> Option<PathBuf> {
        self.os_disk_target
            .as_deref()
            .and_then(|target| find_primary_disk_path(&self.attached_devices, target))
    }
}

/// Authoritative observed lifecycle state of a single instance on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObservedInstanceState {
    /// Domain is not defined in libvirt.
    Absent,
    /// Domain is defined in libvirt with observed execution state, XML, and storage chain.
    Defined(Box<ObservedDomain>),
}

/// Resolved manifest-desired specification for a declared instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesiredInstance {
    pub instance_name: String,
    pub concrete_xml: String,
    pub target_pool: String,
    pub overlay_path: PathBuf,
    pub base_cache_path: PathBuf,
    pub golden_master_path: PathBuf,
    pub nvram_path: PathBuf,
    pub nvram_template_path: PathBuf,
}

/// Source state: declared instance is absent from libvirt (`Absent -> Converged` via `create`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbsentState {
    #[serde(flatten)]
    pub desired: DesiredInstance,
}

/// Source state: clean overlay in target pool with drifted domain XML (`XmlDrifted -> Converged`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct XmlDriftedState {
    pub instance_name: String,
    pub concrete_xml: String,
    pub diff_summary: String,
}

/// Source state: clean overlay on matching base image in a different storage pool (`PoolDrifted -> Converged`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolDriftedState {
    pub instance_name: String,
    pub source_pool: String,
    pub target_pool: String,
    pub source_overlay_path: PathBuf,
    pub target_overlay_path: PathBuf,
    pub target_base_cache_path: PathBuf,
    pub golden_master_path: PathBuf,
    pub concrete_xml: String,
}

/// Source state: base image drifted or overlay must be replaced (`BaseImageDrifted | BrokenStorage -> Converged`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecreateState {
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_overlay_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_pool: Option<String>,
    #[serde(flatten)]
    pub desired: DesiredInstance,
}

/// Source state: declared instance has broken OS disk metadata, attachment, or missing overlay file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokenStorageState {
    pub reason: BrokenStorageReason,
    pub desired: DesiredInstance,
    pub current_xml: String,
}

/// Source state: declared instance has dangling `.snap` backup overlay(s) attached
/// (`DanglingSnapshot (Shutoff) -> CleanOverlay` via `recover_offline`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DanglingSnapshotState {
    pub instance_name: String,
    pub snapshots: Vec<DanglingSnapshotInfo>,
    pub current_xml: String,
}

/// Target state: dangling backup snapshot(s) have been committed into their backing overlay(s)
/// and domain XML updated; re-run `plan` to evaluate drift against the clean overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanOverlayState {
    pub instance_name: String,
}

/// Source state: managed libvirt domain removed from manifest (`Orphan -> Removed` via `delete`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrphanState {
    pub instance_name: String,
    pub target_pool: Option<String>,
    pub overlay_path: Option<PathBuf>,
}

/// Target / steady state: instance matches declared configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConvergedState {
    pub instance_name: String,
}

/// Target state: orphan instance has been removed from libvirt and storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedState {
    pub instance_name: String,
}

/// Manifest-relative canonical state of a declared instance before mapping to a plan action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconciledInstanceState {
    Absent(AbsentState),
    Converged(ConvergedState),
    XmlDrifted(XmlDriftedState),
    PoolDrifted(PoolDriftedState),
    BaseImageDrifted(RecreateState),
    BrokenStorage(Box<BrokenStorageState>),
    DanglingSnapshot(Box<DanglingSnapshotState>),
}

/// Pure manifest-relative classifier: compares `ObservedInstanceState` against `DesiredInstance`.
pub fn classify_instance<F>(
    observed: ObservedInstanceState,
    desired: DesiredInstance,
    expected_base_filename: &str,
    resolve_pool_name: F,
) -> Result<ReconciledInstanceState, LifecycleError>
where
    F: Fn(&Path) -> Option<String>,
{
    match observed {
        ObservedInstanceState::Absent => {
            Ok(ReconciledInstanceState::Absent(AbsentState { desired }))
        }
        ObservedInstanceState::Defined(domain) => {
            if !domain.is_managed {
                Err(LifecycleError::UnmanagedDomainConflict {
                    instance_name: desired.instance_name,
                })
            } else {
                match domain.storage {
                    ObservedStorageState::DanglingSnapshot { snapshots } => {
                        Ok(ReconciledInstanceState::DanglingSnapshot(Box::new(
                            DanglingSnapshotState {
                                instance_name: desired.instance_name,
                                snapshots,
                                current_xml: domain.current_xml,
                            },
                        )))
                    }
                    ObservedStorageState::Broken {
                        reason: BrokenStorageReason::MissingOsDiskMetadata,
                    } => Err(LifecycleError::MissingOsDiskMetadata {
                        instance_name: desired.instance_name,
                    }),
                    ObservedStorageState::Broken { reason } => Ok(
                        ReconciledInstanceState::BrokenStorage(Box::new(BrokenStorageState {
                            reason,
                            desired,
                            current_xml: domain.current_xml,
                        })),
                    ),
                    ObservedStorageState::CleanOverlay {
                        overlay_path: active_disk_path,
                        inspection,
                        ..
                    } => classify_clean_overlay_state(
                        &active_disk_path,
                        inspection.backing_file.as_deref(),
                        &domain.current_xml,
                        desired,
                        expected_base_filename,
                        resolve_pool_name,
                    ),
                }
            }
        }
    }
}

/// Returns true when an overlay's backing file matches the declared Base Image.
pub fn backing_matches_desired_base(
    backing_file: Option<&Path>,
    desired: &DesiredInstance,
    expected_base_filename: &str,
) -> bool {
    backing_file.is_some_and(|backing_file_path| {
        backing_file_path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == expected_base_filename)
            || backing_file_path == desired.base_cache_path.as_path()
            || backing_file_path == desired.golden_master_path.as_path()
    })
}

/// Pure classifier for a verified `CleanOverlay` chain against `DesiredInstance`.
fn classify_clean_overlay_state<F>(
    active_disk_path: &Path,
    backing_file: Option<&Path>,
    current_xml: &str,
    desired: DesiredInstance,
    expected_base_filename: &str,
    resolve_pool_name: F,
) -> Result<ReconciledInstanceState, LifecycleError>
where
    F: Fn(&Path) -> Option<String>,
{
    if !backing_matches_desired_base(backing_file, &desired, expected_base_filename) {
        let (previous_overlay_path, previous_pool) =
            if active_disk_path != desired.overlay_path.as_path() {
                (
                    Some(active_disk_path.to_path_buf()),
                    active_disk_path.parent().and_then(&resolve_pool_name),
                )
            } else {
                (None, None)
            };

        Ok(ReconciledInstanceState::BaseImageDrifted(RecreateState {
            reason: format!(
                "Base image changed to '{expected_base_filename}' (forces replacement)"
            ),
            previous_overlay_path,
            previous_pool,
            desired,
        }))
    } else if active_disk_path.parent() != desired.overlay_path.parent() {
        let active_disk_directory = active_disk_path.parent();
        let source_pool = active_disk_directory
            .and_then(&resolve_pool_name)
            .or_else(|| {
                active_disk_directory
                    .map(|directory_path| directory_path.to_string_lossy().to_string())
            })
            .unwrap_or_else(|| "unknown".to_string());

        Ok(ReconciledInstanceState::PoolDrifted(PoolDriftedState {
            instance_name: desired.instance_name,
            source_pool,
            target_pool: desired.target_pool,
            source_overlay_path: active_disk_path.to_path_buf(),
            target_overlay_path: desired.overlay_path,
            target_base_cache_path: desired.base_cache_path,
            golden_master_path: desired.golden_master_path,
            concrete_xml: desired.concrete_xml,
        }))
    } else {
        let domain_diff_result =
            DomainXmlDiffer::compare_domain_xmls(&desired.concrete_xml, current_xml)?;
        if domain_diff_result.has_drift {
            Ok(ReconciledInstanceState::XmlDrifted(XmlDriftedState {
                instance_name: desired.instance_name,
                concrete_xml: desired.concrete_xml,
                diff_summary: domain_diff_result.summary(),
            }))
        } else {
            Ok(ReconciledInstanceState::Converged(ConvergedState {
                instance_name: desired.instance_name,
            }))
        }
    }
}

/// Single authoritative state classifier observing hypervisor domain and host storage state.
pub fn observe_instance<H: Hypervisor>(
    hypervisor: &H,
    storage: &QemuImgStorage,
    instance_name: &str,
) -> Result<ObservedInstanceState, LifecycleError> {
    match hypervisor.domain_info(instance_name) {
        Err(HypervisorError::DomainNotFound { .. }) => Ok(ObservedInstanceState::Absent),
        Err(error) => Err(LifecycleError::from(error)),
        Ok(domain_info) => {
            let current_xml = hypervisor.dump_xml(instance_name)?;
            let attached_devices = hypervisor.list_block_devices(instance_name)?;
            let is_managed = DomainTemplateEngine::is_onehost_managed_domain(&current_xml)?;
            let os_disk_target = DomainTemplateEngine::extract_os_disk_target(&current_xml)?;

            let dangling_snapshots: Vec<DanglingSnapshotInfo> = attached_devices
                .iter()
                .filter_map(|device| {
                    device
                        .source_file
                        .as_ref()
                        .filter(|source_path| is_dangling_snapshot_path(source_path))
                        .map(|snapshot_path| {
                            let backing_file = storage
                                .inspect_image(snapshot_path)
                                .ok()
                                .and_then(|inspection| inspection.backing_file);
                            DanglingSnapshotInfo {
                                target_device: device.target_device.clone(),
                                snapshot_path: snapshot_path.clone(),
                                backing_file,
                            }
                        })
                })
                .collect();

            let storage_state = if !dangling_snapshots.is_empty() {
                Ok(ObservedStorageState::DanglingSnapshot {
                    snapshots: dangling_snapshots,
                })
            } else {
                match os_disk_target.as_deref() {
                    None => Ok(ObservedStorageState::Broken {
                        reason: BrokenStorageReason::MissingOsDiskMetadata,
                    }),
                    Some(target_device) => {
                        match find_primary_disk_path(&attached_devices, target_device) {
                            None => Ok(ObservedStorageState::Broken {
                                reason: BrokenStorageReason::DetachedOsDisk {
                                    target_device: target_device.to_string(),
                                },
                            }),
                            Some(overlay_path) => match storage.inspect_image(&overlay_path) {
                                Ok(inspection) => Ok(ObservedStorageState::CleanOverlay {
                                    target_device: target_device.to_string(),
                                    overlay_path,
                                    inspection,
                                }),
                                Err(StorageError::SourceFileNotFound { .. }) => {
                                    Ok(ObservedStorageState::Broken {
                                        reason: BrokenStorageReason::MissingOverlayFile {
                                            target_device: target_device.to_string(),
                                            path: overlay_path,
                                        },
                                    })
                                }
                                Err(storage_error) => Err(LifecycleError::from(storage_error)),
                            },
                        }
                    }
                }
            }?;

            Ok(ObservedInstanceState::Defined(Box::new(ObservedDomain {
                info: domain_info,
                is_managed,
                current_xml,
                attached_devices,
                os_disk_target,
                storage: storage_state,
            })))
        }
    }
}
