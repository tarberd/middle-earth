use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::backup::RestoreError;
use crate::backup::model::{BackupManifest, RestoreOptions};
use crate::config::model::OnehostManifest;
use crate::domain::element::DomainXmlElement;
use crate::domain::template::DomainTemplateEngine;
use crate::hypervisor::traits::{DomainState, Hypervisor, HypervisorError};
use crate::storage::QemuImgStorage;

/// Engine orchestrating single-command disaster recovery and instance restoration from backups.
pub struct RestoreEngine<'a, H: Hypervisor> {
    pub hypervisor: &'a H,
    pub storage: &'a QemuImgStorage,
}

impl<'a, H: Hypervisor> RestoreEngine<'a, H> {
    /// Creates a new RestoreEngine.
    pub fn new(hypervisor: &'a H, storage: &'a QemuImgStorage) -> Self {
        Self {
            hypervisor,
            storage,
        }
    }

    /// Restores a backed-up instance from a backup directory into the designated storage pool.
    pub fn restore_instance(
        &self,
        backup_directory: &Path,
        options: &RestoreOptions,
        manifest_config: Option<&OnehostManifest>,
    ) -> Result<(), RestoreError> {
        let manifest_content = self
            .storage
            .read_file(&backup_directory.join("manifest.json"))?;

        let manifest: BackupManifest = serde_json::from_str(&manifest_content)?;

        (!manifest.disks.is_empty())
            .then_some(())
            .ok_or_else(|| RestoreError::EmptyDisks {
                instance_name: manifest.instance_name.clone(),
            })?;

        match self.hypervisor.domain_info(&manifest.instance_name) {
            Ok(info) if info.state != DomainState::Shutoff => Err(RestoreError::DomainNotShutoff {
                instance_name: manifest.instance_name.clone(),
                state: info.state,
            }),
            Ok(_) if !options.allow_overwrite => Err(RestoreError::DomainAlreadyExists {
                instance_name: manifest.instance_name.clone(),
            }),
            Ok(_) | Err(HypervisorError::DomainNotFound { .. }) => Ok(()),
            Err(error) => Err(RestoreError::from(error)),
        }?;

        let target_pool = options
            .target_pool
            .as_deref()
            .or(manifest.storage_pool.as_deref())
            .or_else(|| {
                manifest_config.and_then(|config| {
                    config
                        .instances
                        .get(&manifest.instance_name)
                        .and_then(|instance| instance.effective_pool(&manifest.instance_name).ok())
                })
            })
            .ok_or(RestoreError::UnresolvedStoragePool)?;

        let pool_directory_path = self.hypervisor.resolve_pool_path(target_pool)?;

        let verify_checksum = |candidate_path: &Path| -> Result<(), RestoreError> {
            match manifest.golden_master_sha256.as_deref() {
                Some(expected_sha256) => {
                    let actual_sha256 = self.storage.compute_file_sha256(candidate_path)?;
                    (actual_sha256 == expected_sha256)
                        .then_some(())
                        .ok_or_else(|| RestoreError::BaseImageChecksumMismatch {
                            path: candidate_path.to_path_buf(),
                            expected: expected_sha256.to_string(),
                            actual: actual_sha256,
                        })
                }
                None => Ok(()),
            }
        };

        let maybe_base_cache_path = if let Some(ref golden_master_filename) =
            manifest.golden_master_filename
        {
            let base_cache_path = pool_directory_path.join(golden_master_filename);

            let is_already_cached = self.storage.inspect_image(&base_cache_path).is_ok();
            if is_already_cached {
                verify_checksum(&base_cache_path)?;
            } else {
                let depot_store_directory = options.depot_store_dir.as_deref().or_else(|| {
                    manifest_config.map(|config| config.storage.depot_store_dir.as_path())
                });

                let depot_master_path = depot_store_directory
                    .map(|directory| directory.join(golden_master_filename))
                    .ok_or_else(|| RestoreError::BaseImageNotFound {
                        path: base_cache_path.clone(),
                    })?;

                let depot_master_exists = self.storage.inspect_image(&depot_master_path).is_ok();
                depot_master_exists.then_some(()).ok_or_else(|| {
                    RestoreError::BaseImageNotFound {
                        path: depot_master_path.clone(),
                    }
                })?;

                verify_checksum(&depot_master_path)?;

                self.storage
                    .copy_base_image(&depot_master_path, &base_cache_path)?;
            }

            Some(base_cache_path)
        } else {
            None
        };

        let domain_xml = self
            .storage
            .read_file(&backup_directory.join(&manifest.domain_xml_filename))?;

        let parsed_domain = DomainXmlElement::parse(&domain_xml)?;
        let os_disk_target = DomainTemplateEngine::extract_os_disk_target(&domain_xml)?
            .ok_or_else(|| RestoreError::MissingOsDiskMetadata {
                instance_name: manifest.instance_name.clone(),
            })?;

        let restored_disk_paths: HashMap<String, PathBuf> = manifest
            .disks
            .iter()
            .map(|disk_entry| {
                let archive_path = backup_directory.join(&disk_entry.archive_filename);
                let destination_overlay_path = if disk_entry.target_device == os_disk_target {
                    pool_directory_path.join(format!("{}.qcow2", manifest.instance_name))
                } else {
                    pool_directory_path.join(format!(
                        "{}-{}.qcow2",
                        manifest.instance_name, disk_entry.target_device
                    ))
                };

                let backing_path = disk_entry
                    .backing_file
                    .as_ref()
                    .and(maybe_base_cache_path.as_deref());

                self.storage.restore_thin_backup(
                    &archive_path,
                    &destination_overlay_path,
                    backing_path,
                )?;

                Ok((disk_entry.target_device.clone(), destination_overlay_path))
            })
            .collect::<Result<HashMap<String, PathBuf>, RestoreError>>()?;

        let target_nvram_path = if let Some(ref nvram_directory) = options.nvram_dir {
            nvram_directory.join(format!("{}_VARS.fd", manifest.instance_name))
        } else {
            parsed_domain
                .path_text(&["os", "nvram"])
                .map(PathBuf::from)
                .ok_or(RestoreError::MissingNvramPath)?
        };

        self.storage.initialize_nvram(
            &backup_directory.join(&manifest.nvram_filename),
            &target_nvram_path,
        )?;

        let rewritten_domain =
            rewrite_domain_xml_for_restore(parsed_domain, &restored_disk_paths, &target_nvram_path);
        self.hypervisor
            .define_domain(&rewritten_domain.to_xml_string(0))?;

        self.hypervisor.pool_refresh(target_pool)?;

        Ok(())
    }
}

fn rewrite_domain_xml_for_restore(
    parsed_domain: DomainXmlElement,
    restored_disk_paths: &HashMap<String, PathBuf>,
    target_nvram_path: &Path,
) -> DomainXmlElement {
    let rendered_nvram = target_nvram_path.to_string_lossy().into_owned();
    parsed_domain.transform_children(|child| match child.tag_name.as_str() {
        "os" => Some(child.transform_children(|os_child| {
            if os_child.tag_name == "nvram" {
                Some(os_child.with_replaced_text(&rendered_nvram))
            } else {
                Some(os_child)
            }
        })),
        "devices" => Some(child.transform_children(|device_child| {
            if device_child.tag_name == "disk" && device_child.has_attribute_value("device", "disk")
            {
                let target_override = device_child
                    .child_attribute("target", "dev")
                    .and_then(|target_dev| restored_disk_paths.get(target_dev))
                    .map(|path| path.to_string_lossy().into_owned());

                match target_override {
                    Some(new_source_path) => Some(device_child.transform_children(|disk_child| {
                        if disk_child.tag_name == "source" {
                            Some(disk_child.with_attribute("file", &new_source_path))
                        } else {
                            Some(disk_child)
                        }
                    })),
                    None => Some(device_child),
                }
            } else {
                Some(device_child)
            }
        })),
        _ => Some(child),
    })
}
