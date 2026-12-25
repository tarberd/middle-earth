use std::ffi::OsStr;
use std::path::{Path, PathBuf};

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
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// Single authoritative state classifier observing hypervisor domain and host storage state.
pub fn observe_instance<H: Hypervisor>(
    hypervisor: &H,
    storage: &QemuImgStorage,
    instance_name: &str,
) -> Result<ObservedInstanceState, LifecycleError> {
    let domain_info = match hypervisor.domain_info(instance_name) {
        Ok(info) => info,
        Err(HypervisorError::DomainNotFound { .. }) => return Ok(ObservedInstanceState::Absent),
        Err(error) => return Err(LifecycleError::from(error)),
    };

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
        ObservedStorageState::DanglingSnapshot {
            snapshots: dangling_snapshots,
        }
    } else {
        match os_disk_target.as_deref() {
            None => ObservedStorageState::Broken {
                reason: BrokenStorageReason::MissingOsDiskMetadata,
            },
            Some(target_device) => match find_primary_disk_path(&attached_devices, target_device) {
                None => ObservedStorageState::Broken {
                    reason: BrokenStorageReason::DetachedOsDisk {
                        target_device: target_device.to_string(),
                    },
                },
                Some(overlay_path) => match storage.inspect_image(&overlay_path) {
                    Ok(inspection) => ObservedStorageState::CleanOverlay {
                        target_device: target_device.to_string(),
                        overlay_path,
                        inspection,
                    },
                    Err(StorageError::SourceFileNotFound { .. }) => ObservedStorageState::Broken {
                        reason: BrokenStorageReason::MissingOverlayFile {
                            target_device: target_device.to_string(),
                            path: overlay_path,
                        },
                    },
                    Err(storage_error) => return Err(LifecycleError::from(storage_error)),
                },
            },
        }
    };

    Ok(ObservedInstanceState::Defined(Box::new(ObservedDomain {
        info: domain_info,
        is_managed,
        current_xml,
        attached_devices,
        os_disk_target,
        storage: storage_state,
    })))
}
