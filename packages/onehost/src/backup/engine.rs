use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::backup::BackupError;
use crate::backup::archive::BackupAbsent;
use crate::backup::guard::{ActiveSnapshotInfo, SnapshotCleanupGuard};
use crate::backup::model::{
    BackupConsistencyLevel, BackupManifest, BackupOptions, DiskBackupEntry,
};
use crate::config::model::{InstanceUuid, OnehostManifest};
use crate::domain::element::DomainXmlElement;
use crate::domain::template::DomainTemplateEngine;
use crate::hypervisor::traits::{
    BlockDeviceInfo, DiskSnapshotSpecification, DomainState, Hypervisor,
};
use crate::image::tag::ImagePathResolver;
use crate::lifecycle::state::backup_snapshot_filename;
use crate::storage::{QemuImgStorage, StorageError};

/// Engine orchestrating online and offline thin backup workflows.
pub struct BackupEngine<'a, H: Hypervisor> {
    pub hypervisor: &'a H,
    pub storage: &'a QemuImgStorage,
}

impl<'a, H: Hypervisor> BackupEngine<'a, H> {
    /// Creates a new BackupEngine.
    pub fn new(hypervisor: &'a H, storage: &'a QemuImgStorage) -> Self {
        Self {
            hypervisor,
            storage,
        }
    }

    /// Backs up a declared instance atomically into the target backup directory.
    ///
    /// All artifacts (`*.qcow2`, `domain.xml`, `nvram.fd`, `manifest.json`) are staged in a sibling
    /// `.{dir_name}.tmp.{pid}` directory and atomically renamed into `target_backup_directory` only
    /// after commit succeeds. Any failure removes the staging directory cleanly so partial backups
    /// are never exposed to local pruning or off-site Restic uploads.
    pub fn backup_instance(
        &self,
        instance_name: &str,
        target_backup_directory: &Path,
        options: &BackupOptions,
        manifest_config: Option<&OnehostManifest>,
    ) -> Result<BackupManifest, BackupError> {
        let domain_info = self.hypervisor.domain_info(instance_name)?;

        let block_devices = self.hypervisor.list_block_devices(instance_name)?;
        let disk_devices: Vec<BlockDeviceInfo> = block_devices
            .into_iter()
            .filter(|device| device.device_type == "disk" && device.source_file.is_some())
            .collect();

        (!disk_devices.is_empty())
            .then_some(())
            .ok_or_else(|| BackupError::NoDisksFound {
                instance_name: instance_name.to_string(),
            })?;

        let staging_directory = backup_staging_directory(target_backup_directory)?;
        if let Some(parent_directory) = target_backup_directory.parent() {
            std::fs::create_dir_all(parent_directory)?;
        }
        std::fs::create_dir_all(&staging_directory)?;

        let backup_result = self.stage_backup_artifacts(
            instance_name,
            domain_info.state,
            &disk_devices,
            &staging_directory,
            options,
            manifest_config,
        );

        match backup_result {
            Ok(manifest) => {
                if let Err(rename_error) =
                    std::fs::rename(&staging_directory, target_backup_directory)
                {
                    drop(std::fs::remove_dir_all(&staging_directory));
                    return Err(BackupError::StorageError(StorageError::IoError {
                        source: rename_error,
                    }));
                }
                Ok(manifest)
            }
            Err(error) => {
                drop(std::fs::remove_dir_all(&staging_directory));
                Err(error)
            }
        }
    }

    fn stage_backup_artifacts(
        &self,
        instance_name: &str,
        domain_state: DomainState,
        disk_devices: &[BlockDeviceInfo],
        staging_directory: &Path,
        options: &BackupOptions,
        manifest_config: Option<&OnehostManifest>,
    ) -> Result<BackupManifest, BackupError> {
        let (consistency_level, disk_entries) = match domain_state {
            DomainState::Running => {
                self.perform_online_backup(instance_name, disk_devices, staging_directory, options)
            }
            DomainState::Shutoff => {
                self.perform_offline_backup(instance_name, disk_devices, staging_directory, options)
            }
            unsupported_state => Err(BackupError::UnsupportedDomainState {
                instance_name: instance_name.to_string(),
                state: unsupported_state,
            }),
        }?;

        let raw_domain_xml = self.hypervisor.dump_xml(instance_name)?;
        self.storage
            .write_file(&staging_directory.join("domain.xml"), &raw_domain_xml)?;

        let parsed_domain = DomainXmlElement::parse(&raw_domain_xml)?;

        let raw_instance_uuid =
            parsed_domain
                .path_text(&["uuid"])
                .ok_or_else(|| BackupError::MissingInstanceUuid {
                    instance_name: instance_name.to_string(),
                })?;
        let instance_uuid = InstanceUuid::parse(raw_instance_uuid)?;

        let nvram_source_path = parsed_domain
            .path_text(&["os", "nvram"])
            .map(PathBuf::from)
            .ok_or_else(|| BackupError::MissingNvramPath {
                instance_name: instance_name.to_string(),
            })?;

        self.storage
            .initialize_nvram(&nvram_source_path, &staging_directory.join("nvram.fd"))?;

        let instance_declaration =
            manifest_config.and_then(|config| config.instances.get(instance_name));

        let os_disk_target = DomainTemplateEngine::extract_os_disk_target(&raw_domain_xml)?;
        let primary_disk_entry = os_disk_target
            .as_deref()
            .and_then(|target| {
                disk_entries
                    .iter()
                    .find(|disk| disk.target_device == target)
            })
            .or_else(|| disk_entries.iter().find(|disk| disk.backing_file.is_some()));

        let golden_master_filename = primary_disk_entry
            .and_then(|disk| disk.backing_file.as_ref())
            .and_then(|backing_file| backing_file.file_name())
            .and_then(|file_name| file_name.to_str())
            .map(ToString::to_string);

        let base_image_tag = instance_declaration.and_then(|declaration| {
            let declared_filename =
                ImagePathResolver::resolve_base_image_filename(&declaration.image);
            (golden_master_filename.as_deref() == Some(declared_filename.as_str()))
                .then(|| declaration.image.to_string())
        });

        let golden_master_sha256 = primary_disk_entry
            .and_then(|disk| disk.backing_file.as_deref())
            .map(|backing_path| self.storage.compute_file_sha256(backing_path))
            .transpose()?;

        let primary_disk_device = os_disk_target
            .as_deref()
            .and_then(|target| {
                disk_devices
                    .iter()
                    .find(|device| device.target_device == target)
            })
            .or_else(|| disk_devices.first());

        let storage_pool = primary_disk_device
            .and_then(|device| device.source_file.as_deref())
            .and_then(Path::parent)
            .and_then(|directory| {
                self.hypervisor
                    .resolve_pool_name_by_path(directory)
                    .ok()
                    .flatten()
            })
            .or_else(|| {
                instance_declaration.and_then(|declaration| {
                    declaration
                        .effective_pool(instance_name)
                        .ok()
                        .map(ToString::to_string)
                })
            });

        let timestamp = options
            .timestamp
            .clone()
            .unwrap_or_else(generate_utc_timestamp);

        let manifest = BackupManifest {
            instance_name: instance_name.to_string(),
            instance_uuid,
            timestamp,
            consistency_level,
            storage_pool,
            base_image_tag,
            golden_master_filename,
            golden_master_sha256,
            disks: disk_entries,
            domain_xml_filename: "domain.xml".to_string(),
            nvram_filename: "nvram.fd".to_string(),
        };

        let committed = BackupAbsent {
            backup_dir: staging_directory.to_path_buf(),
        }
        .commit_manifest(self.storage, manifest)?;

        Ok(committed.manifest)
    }

    fn recover_dangling_active_snapshots(
        &self,
        instance_name: &str,
        disk_devices: &[BlockDeviceInfo],
    ) -> Result<Vec<BlockDeviceInfo>, BackupError> {
        disk_devices
            .iter()
            .map(|device| match device.source_file.as_deref() {
                Some(source_path)
                    if is_backup_snapshot_path(
                        instance_name,
                        &device.target_device,
                        source_path,
                    ) =>
                {
                    let inspection = self.storage.inspect_image(source_path)?;
                    let backing_file = inspection.backing_file.ok_or_else(|| {
                        BackupError::DanglingSnapshotMissingBackingFile {
                            instance_name: instance_name.to_string(),
                            target_device: device.target_device.clone(),
                            snapshot_path: source_path.to_path_buf(),
                        }
                    })?;

                    tracing::warn!(
                        instance_name = %instance_name,
                        target_device = %device.target_device,
                        snapshot_path = %source_path.display(),
                        backing_file = %backing_file.display(),
                        "Recovering dangling active backup snapshot via blockcommit before backup"
                    );

                    self.hypervisor.blockcommit(
                        instance_name,
                        &device.target_device,
                        Some(&backing_file),
                        Some(source_path),
                        true,
                        true,
                    )?;
                    self.storage.delete_image(source_path)?;

                    Ok(BlockDeviceInfo {
                        target_device: device.target_device.clone(),
                        device_type: device.device_type.clone(),
                        source_file: Some(backing_file),
                    })
                }
                _ => Ok(device.clone()),
            })
            .collect()
    }

    fn remove_unattached_snapshot_files(
        &self,
        instance_name: &str,
        active_snapshots: &[ActiveSnapshotInfo],
        attached_paths: &[PathBuf],
        warning_message: &str,
    ) -> Result<(), BackupError> {
        active_snapshots.iter().try_fold((), |(), snapshot| {
            let is_attached = attached_paths
                .iter()
                .any(|attached_path| attached_path == &snapshot.snapshot_path);
            if snapshot.snapshot_path.exists() && !is_attached {
                tracing::warn!(
                    instance_name = %instance_name,
                    target_device = %snapshot.target_device,
                    snapshot_path = %snapshot.snapshot_path.display(),
                    "{warning_message}"
                );
                self.storage.delete_image(&snapshot.snapshot_path)?;
            }
            Ok::<(), BackupError>(())
        })
    }

    fn perform_online_backup(
        &self,
        instance_name: &str,
        disk_devices: &[BlockDeviceInfo],
        target_backup_directory: &Path,
        options: &BackupOptions,
    ) -> Result<(BackupConsistencyLevel, Vec<DiskBackupEntry>), BackupError> {
        let recovered_devices =
            self.recover_dangling_active_snapshots(instance_name, disk_devices)?;

        let active_snapshots: Vec<ActiveSnapshotInfo> = recovered_devices
            .iter()
            .filter_map(|device| build_active_snapshot_info(instance_name, device))
            .collect();

        let initial_attached_paths: Vec<PathBuf> = recovered_devices
            .iter()
            .filter_map(|device| device.source_file.clone())
            .collect();

        self.remove_unattached_snapshot_files(
            instance_name,
            &active_snapshots,
            &initial_attached_paths,
            "Removing stale unattached backup snapshot before creating new snapshot",
        )?;

        let disk_specifications: Vec<DiskSnapshotSpecification> = active_snapshots
            .iter()
            .map(|snapshot| DiskSnapshotSpecification {
                target_device: snapshot.target_device.clone(),
                snapshot_file_path: snapshot.snapshot_path.clone(),
            })
            .collect();

        let snapshot_name = format!("backup-{instance_name}");

        let consistency_level = if options.quiesce {
            match self.hypervisor.create_snapshot(
                instance_name,
                &snapshot_name,
                &disk_specifications,
                true,
            ) {
                Ok(()) => BackupConsistencyLevel::VssQuiesced,
                Err(quiesce_error) => {
                    tracing::warn!(
                        instance_name = %instance_name,
                        error = %quiesce_error,
                        "VSS quiesced snapshot failed; falling back to crash-consistent snapshot"
                    );

                    let post_quiesce_attached_paths: Vec<PathBuf> = self
                        .hypervisor
                        .list_block_devices(instance_name)?
                        .into_iter()
                        .filter_map(|device| device.source_file)
                        .collect();

                    self.remove_unattached_snapshot_files(
                        instance_name,
                        &active_snapshots,
                        &post_quiesce_attached_paths,
                        "Removing leftover unattached backup snapshot from failed VSS quiesce before crash-consistent retry",
                    )?;

                    self.hypervisor.create_snapshot(
                        instance_name,
                        &snapshot_name,
                        &disk_specifications,
                        false,
                    )?;

                    BackupConsistencyLevel::CrashConsistent
                }
            }
        } else {
            self.hypervisor.create_snapshot(
                instance_name,
                &snapshot_name,
                &disk_specifications,
                false,
            )?;

            BackupConsistencyLevel::CrashConsistent
        };

        let cleanup_guard = SnapshotCleanupGuard::new(
            self.hypervisor,
            self.storage,
            instance_name,
            active_snapshots,
        );

        let disk_entries: Vec<DiskBackupEntry> = cleanup_guard
            .snapshots()
            .iter()
            .map(|snapshot| {
                let archive_filename = format!("{}.qcow2", snapshot.target_device);
                let staging_archive_tmp =
                    target_backup_directory.join(format!(".{archive_filename}.tmp"));
                let final_archive_path = target_backup_directory.join(&archive_filename);

                let inspection_info = self.storage.inspect_image(&snapshot.base_path)?;

                self.storage.convert_thin_backup(
                    &snapshot.base_path,
                    &staging_archive_tmp,
                    inspection_info.backing_file.as_deref(),
                    options.compress,
                )?;

                self.storage
                    .move_file_safely(&staging_archive_tmp, &final_archive_path)?;

                let archive_inspection = self.storage.inspect_image(&final_archive_path)?;

                Ok(DiskBackupEntry {
                    target_device: snapshot.target_device.clone(),
                    archive_filename,
                    virtual_size_bytes: inspection_info.virtual_size_bytes,
                    archive_size_bytes: archive_inspection.actual_size_bytes,
                    backing_file: inspection_info.backing_file,
                })
            })
            .collect::<Result<Vec<DiskBackupEntry>, StorageError>>()?;

        cleanup_guard
            .snapshots()
            .iter()
            .try_fold((), |(), snapshot| {
                self.hypervisor.blockcommit(
                    instance_name,
                    &snapshot.target_device,
                    Some(&snapshot.base_path),
                    Some(&snapshot.snapshot_path),
                    true,
                    true,
                )?;

                self.storage.delete_image(&snapshot.snapshot_path)?;
                Ok::<(), BackupError>(())
            })?;

        cleanup_guard.disarm();

        Ok((consistency_level, disk_entries))
    }

    fn perform_offline_backup(
        &self,
        instance_name: &str,
        disk_devices: &[BlockDeviceInfo],
        target_backup_directory: &Path,
        options: &BackupOptions,
    ) -> Result<(BackupConsistencyLevel, Vec<DiskBackupEntry>), BackupError> {
        let disk_entries: Vec<DiskBackupEntry> = disk_devices
            .iter()
            .map(|device| {
                let source_file_path = device.source_file.as_deref().ok_or_else(|| {
                    BackupError::StorageError(StorageError::SourceFileNotFound {
                        path: PathBuf::from(&device.target_device),
                    })
                })?;

                if is_backup_snapshot_path(instance_name, &device.target_device, source_file_path) {
                    Err(BackupError::DanglingOfflineSnapshot {
                        instance_name: instance_name.to_string(),
                        target_device: device.target_device.clone(),
                        snapshot_path: source_file_path.to_path_buf(),
                    })
                } else {
                    let archive_filename = format!("{}.qcow2", device.target_device);
                    let staging_archive_tmp =
                        target_backup_directory.join(format!(".{archive_filename}.tmp"));
                    let final_archive_path = target_backup_directory.join(&archive_filename);

                    let inspection_info = self.storage.inspect_image(source_file_path)?;

                    self.storage.convert_thin_backup(
                        source_file_path,
                        &staging_archive_tmp,
                        inspection_info.backing_file.as_deref(),
                        options.compress,
                    )?;

                    self.storage
                        .move_file_safely(&staging_archive_tmp, &final_archive_path)?;

                    let archive_inspection = self.storage.inspect_image(&final_archive_path)?;

                    Ok(DiskBackupEntry {
                        target_device: device.target_device.clone(),
                        archive_filename,
                        virtual_size_bytes: inspection_info.virtual_size_bytes,
                        archive_size_bytes: archive_inspection.actual_size_bytes,
                        backing_file: inspection_info.backing_file,
                    })
                }
            })
            .collect::<Result<Vec<DiskBackupEntry>, BackupError>>()?;

        Ok((BackupConsistencyLevel::Offline, disk_entries))
    }
}

fn backup_staging_directory(target_backup_directory: &Path) -> Result<PathBuf, BackupError> {
    let parent_directory = target_backup_directory.parent().ok_or_else(|| {
        BackupError::StorageError(StorageError::DestinationDirectoryNotFound {
            path: target_backup_directory.to_path_buf(),
        })
    })?;
    let dir_name = target_backup_directory
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("backup");
    Ok(parent_directory.join(format!(".{dir_name}.tmp.{}", std::process::id())))
}

fn is_backup_snapshot_path(instance_name: &str, target_device: &str, path: &Path) -> bool {
    let expected_name = backup_snapshot_filename(instance_name, target_device);
    path.file_name().and_then(OsStr::to_str) == Some(expected_name.as_str())
}

fn build_active_snapshot_info(
    instance_name: &str,
    device: &BlockDeviceInfo,
) -> Option<ActiveSnapshotInfo> {
    let base_path = device.source_file.clone()?;
    let parent_directory = base_path.parent().unwrap_or_else(|| Path::new("."));
    let snapshot_path = parent_directory.join(backup_snapshot_filename(
        instance_name,
        &device.target_device,
    ));

    Some(ActiveSnapshotInfo {
        target_device: device.target_device.clone(),
        base_path,
        snapshot_path,
    })
}

fn decompose_epoch_seconds_utc(epoch_seconds: u64) -> (u64, u64, u64, u64, u64, u64) {
    let seconds_in_day = 86_400;
    let day_number = epoch_seconds / seconds_in_day;
    let seconds_remaining = epoch_seconds % seconds_in_day;

    let hour = seconds_remaining / 3600;
    let minute = (seconds_remaining % 3600) / 60;
    let second = seconds_remaining % 60;

    let z = day_number + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };

    (year, month, day, hour, minute, second)
}

fn current_epoch_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn generate_utc_timestamp() -> String {
    format_epoch_seconds_to_iso8601(current_epoch_seconds())
}

fn format_epoch_seconds_to_iso8601(epoch_seconds: u64) -> String {
    let (year, month, day, hour, minute, second) = decompose_epoch_seconds_utc(epoch_seconds);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Pure formatter producing a sortable, filesystem-safe UTC backup directory name
/// (`YYYY-MM-DDTHH-MM-SSZ`).
pub fn format_epoch_seconds_to_backup_dir_name(epoch_seconds: u64) -> String {
    let (year, month, day, hour, minute, second) = decompose_epoch_seconds_utc(epoch_seconds);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}-{minute:02}-{second:02}Z")
}

/// Generates a sortable, filesystem-safe UTC backup directory name for the current wall clock.
pub fn generate_utc_backup_dir_name() -> String {
    format_epoch_seconds_to_backup_dir_name(current_epoch_seconds())
}
