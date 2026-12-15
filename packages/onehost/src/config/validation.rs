use std::path::PathBuf;
use thiserror::Error;

use crate::config::model::{InstanceUuid, OnehostManifest};

/// Enumerates validation failures for a declared `onehost.json` manifest.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ManifestValidationError {
    #[error(
        "Unsupported manifest version '{actual_version}': this version of onehost strictly requires version '{supported_version}'"
    )]
    UnsupportedManifestVersion {
        supported_version: String,
        actual_version: String,
    },

    #[error("Field '{field_name}' must be an absolute path, but got relative path: {path}")]
    RelativePathNotAllowed { field_name: String, path: PathBuf },

    #[error("Field '{field_name}' must not be empty")]
    EmptyFieldNotAllowed { field_name: String },

    #[error("Instance '{instance_name}' declares invalid RFC-4122 UUID '{raw_uuid}'")]
    InvalidInstanceUuid {
        instance_name: String,
        raw_uuid: String,
    },

    #[error(
        "Duplicate ISO declaration for release tuple '{release_tuple}': each (uup_id, edition, language) may declare only one active ISO revision"
    )]
    DuplicateIsoReleaseTuple { release_tuple: String },

    #[error(
        "Instance '{instance_name}' references undeclared ISO release tuple '{release_tuple}'. Available ISOs: {available_isos:?}"
    )]
    ReferencedIsoNotFound {
        instance_name: String,
        release_tuple: String,
        available_isos: Vec<String>,
    },

    #[error(
        "Instance '{instance_name}' references unknown flavor '{referenced_flavor}'. Available flavors: {available_flavors:?}"
    )]
    ReferencedFlavorNotFound {
        instance_name: String,
        referenced_flavor: String,
        available_flavors: Vec<String>,
    },

    #[error("Instance '{instance_name}' has no storage pool specified (zero implicit defaults)")]
    MissingStoragePool { instance_name: String },
}

/// Validates an in-memory `OnehostManifest` according to strict declarative integrity invariants.
pub fn validate_manifest(manifest: &OnehostManifest) -> Result<(), ManifestValidationError> {
    // 1. Version enforcement (NO backwards compatibility)
    (manifest.version == "1.0").then_some(()).ok_or_else(|| {
        ManifestValidationError::UnsupportedManifestVersion {
            supported_version: "1.0".to_string(),
            actual_version: manifest.version.clone(),
        }
    })?;

    // 2. Storage directory absolute path validation
    let storage = &manifest.storage;
    validate_absolute_path("storage.depot_store_dir", &storage.depot_store_dir)?;
    validate_absolute_path("storage.depot_iso_dir", &storage.depot_iso_dir)?;
    validate_absolute_path("storage.depot_backup_dir", &storage.depot_backup_dir)?;
    validate_absolute_path("storage.nvram_dir", &storage.nvram_dir)?;
    validate_absolute_path("storage.nvram_template", &storage.nvram_template)?;
    validate_absolute_path("storage.ovmf_code", &storage.ovmf_code)?;

    // 3. ISO declaration uniqueness validation
    let seen_iso_tuples = manifest.isos.iter().try_fold(
        std::collections::BTreeSet::new(),
        |mut seen_tuples, iso_tag| {
            let release_tuple = iso_tag.release_tuple();
            if seen_tuples.insert(release_tuple.clone()) {
                Ok(seen_tuples)
            } else {
                Err(ManifestValidationError::DuplicateIsoReleaseTuple { release_tuple })
            }
        },
    )?;

    let available_isos: Vec<String> = manifest
        .isos
        .iter()
        .map(ToString::to_string)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();

    // 4. Flavor validation
    manifest
        .flavors
        .iter()
        .try_fold((), |(), (flavor_name, flavor_config)| {
            validate_absolute_path(
                &format!("flavors.{flavor_name}.oemdrv_path"),
                &flavor_config.oemdrv_path,
            )?;
            flavor_config
                .extra_isos
                .iter()
                .try_fold((), |(), (iso_key, iso_path)| {
                    (!iso_key.trim().is_empty()).then_some(()).ok_or_else(|| {
                        ManifestValidationError::EmptyFieldNotAllowed {
                            field_name: format!("flavors.{flavor_name}.extra_isos key"),
                        }
                    })?;
                    validate_absolute_path(
                        &format!("flavors.{flavor_name}.extra_isos.{iso_key}"),
                        iso_path,
                    )
                })
        })?;

    // 5. Instance validation
    let available_flavors: Vec<String> = manifest
        .flavors
        .keys()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();

    manifest
        .instances
        .iter()
        .try_fold((), |(), (instance_name, instance_config)| {
            (!instance_name.trim().is_empty())
                .then_some(())
                .ok_or_else(|| ManifestValidationError::EmptyFieldNotAllowed {
                    field_name: "instance name key".to_string(),
                })?;

            // Validate UUID syntax (8-4-4-4-12 hex characters)
            validate_rfc4122_uuid(instance_name, &instance_config.uuid)?;

            // Validate template XML path
            validate_absolute_path(
                &format!("instances.{instance_name}.template_xml"),
                &instance_config.template_xml,
            )?;

            // Validate image release tuple has a declared ISO entry
            let release_tuple = instance_config.image.release_tuple();
            seen_iso_tuples
                .contains(&release_tuple)
                .then_some(())
                .ok_or_else(|| ManifestValidationError::ReferencedIsoNotFound {
                    instance_name: instance_name.clone(),
                    release_tuple,
                    available_isos: available_isos.clone(),
                })?;

            // Validate image flavor existence in flavors map
            let referenced_flavor = &instance_config.image.flavor;
            manifest
                .flavors
                .contains_key(referenced_flavor)
                .then_some(())
                .ok_or_else(|| ManifestValidationError::ReferencedFlavorNotFound {
                    instance_name: instance_name.clone(),
                    referenced_flavor: referenced_flavor.clone(),
                    available_flavors: available_flavors.clone(),
                })?;

            // Validate storage pool resolution (zero implicit defaults)
            instance_config.effective_pool(instance_name)?;

            Ok(())
        })?;

    Ok(())
}

fn validate_absolute_path(
    field_name: &str,
    path: &std::path::Path,
) -> Result<(), ManifestValidationError> {
    if path.is_absolute() {
        Ok(())
    } else {
        Err(ManifestValidationError::RelativePathNotAllowed {
            field_name: field_name.to_string(),
            path: path.to_path_buf(),
        })
    }
}

fn validate_rfc4122_uuid(
    instance_name: &str,
    raw_uuid: &str,
) -> Result<(), ManifestValidationError> {
    if InstanceUuid::is_valid_rfc4122(raw_uuid) {
        Ok(())
    } else {
        Err(ManifestValidationError::InvalidInstanceUuid {
            instance_name: instance_name.to_string(),
            raw_uuid: raw_uuid.to_string(),
        })
    }
}
