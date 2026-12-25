use std::collections::BTreeSet;
use std::path::PathBuf;
use thiserror::Error;

use crate::config::validation::ManifestValidationError;
use crate::domain::diff::DomainXmlDiffError;
use crate::domain::element::DomainXmlParseError;
use crate::domain::template::{DomainTemplateEngine, DomainTemplateSynthesisError};
use crate::hypervisor::traits::{BlockDeviceInfo, Hypervisor, HypervisorError};
use crate::image::builder::ImageBuilderError;
use crate::image::tag::{FlavorResolutionError, ImageTagParseError};
use crate::storage::StorageError;

pub mod applier;
pub mod destroyer;
pub mod planner;
pub mod state;
pub mod transitions;

pub use applier::DomainLifecycleApplier;
pub use destroyer::{DestroyOptions, DomainLifecycleDestroyer};
pub use planner::{
    DanglingSnapshotAlert, DomainLifecyclePlanner, InstancePlanAction, OnehostPlan,
    PrerequisiteImageBuildAction, TemplateResolver,
};
pub use state::{
    AbsentState, BrokenStorageReason, BrokenStorageState, CleanOverlayState, ConvergedState,
    DanglingSnapshotInfo, DanglingSnapshotState, DesiredInstance, ObservedDomain,
    ObservedInstanceState, ObservedStorageState, OrphanState, PoolDriftedState,
    ReconciledInstanceState, RecreateState, RemovedState, XmlDriftedState,
    backing_matches_desired_base, backup_snapshot_filename, classify_instance,
    is_dangling_snapshot_path, observe_instance,
};
pub use transitions::QuiescentHypervisor;

/// Enumerates errors that can occur during domain lifecycle planning, application, or destruction.
#[derive(Debug, Error)]
pub enum LifecycleError {
    #[error("Hypervisor error: {source}")]
    HypervisorError {
        #[from]
        source: HypervisorError,
    },

    #[error("Storage error: {source}")]
    StorageError {
        #[from]
        source: StorageError,
    },

    #[error("Domain synthesis error: {source}")]
    DomainSynthesisError {
        #[from]
        source: DomainTemplateSynthesisError,
    },

    #[error("Domain diff error: {source}")]
    DomainDiffError {
        #[from]
        source: DomainXmlDiffError,
    },

    #[error("Image tag parse error: {source}")]
    ImageTagParseError {
        #[from]
        source: ImageTagParseError,
    },

    #[error("Flavor resolution error: {source}")]
    FlavorResolutionError {
        #[from]
        source: FlavorResolutionError,
    },

    #[error("Instance '{instance_name}' is not declared in manifest")]
    InstanceNotDeclared { instance_name: String },

    #[error("Manifest validation error: {source}")]
    ManifestValidationError {
        #[from]
        source: ManifestValidationError,
    },

    #[error(
        "Hypervisor is not quiescent: managed domain(s) {active_domains:?} must be shut off before applying changes"
    )]
    HypervisorNotQuiescent { active_domains: Vec<String> },

    #[error("Domain XML parse error: {source}")]
    DomainXmlParseError {
        #[from]
        source: DomainXmlParseError,
    },

    #[error(
        "Execution plan requires {count} prerequisite base image build(s); supply manifest via apply_with_manifest"
    )]
    ManifestRequiredForPrerequisiteBuilds { count: usize },

    #[error("Image build error: {source}")]
    ImageBuilderError {
        #[from]
        source: ImageBuilderError,
    },

    #[error("I/O error during lifecycle management: {source}")]
    IoError {
        #[from]
        source: std::io::Error,
    },

    #[error("Failed to shut down domain '{instance_name}': {reason}")]
    DomainShutdownFailed {
        instance_name: String,
        reason: String,
    },

    #[error(
        "Failed to recover dangling backup snapshot '{snapshot_path}' for instance '{instance_name}' ({target_device}): {reason}"
    )]
    DanglingSnapshotRecoveryFailed {
        instance_name: String,
        target_device: String,
        snapshot_path: PathBuf,
        reason: String,
    },

    #[error(
        "Domain '{instance_name}' already exists in libvirt without <onehost:instance/> metadata; refusing to modify an unmanaged domain"
    )]
    UnmanagedDomainConflict { instance_name: String },

    #[error(
        "Managed domain '{instance_name}' is missing required 'os-disk' attribute in <onehost:instance/> metadata"
    )]
    MissingOsDiskMetadata { instance_name: String },
}

/// Finds the primary OS disk source path from a domain's attached block devices matching `os_disk_target`.
pub fn find_primary_disk_path(
    attached_devices: &[BlockDeviceInfo],
    os_disk_target: &str,
) -> Option<PathBuf> {
    attached_devices
        .iter()
        .find(|device| device.device_type == "disk" && device.target_device == os_disk_target)
        .and_then(|device| device.source_file.clone())
}

/// Checks whether a hypervisor domain carries the Onehost managed metadata marker.
pub fn is_hypervisor_domain_managed<H: Hypervisor>(
    hypervisor: &H,
    domain_name: &str,
) -> Result<bool, LifecycleError> {
    let maybe_xml = match hypervisor.dump_xml(domain_name) {
        Ok(xml) => Ok(Some(xml)),
        Err(HypervisorError::DomainNotFound { .. }) => Ok(None),
        Err(error) => Err(LifecycleError::from(error)),
    }?;

    match maybe_xml {
        Some(domain_xml) => DomainTemplateEngine::is_onehost_managed_domain(&domain_xml)
            .map_err(LifecycleError::from),
        None => Ok(false),
    }
}

/// Verifies that every declared instance and every Onehost-tagged domain on the hypervisor is shut off.
pub fn ensure_hypervisor_quiescent<H: Hypervisor>(
    hypervisor: &H,
    declared_instance_names: impl IntoIterator<Item = String>,
) -> Result<(), LifecycleError> {
    let defined_domains = hypervisor.list_domains()?;
    let tagged_domains: Vec<String> = defined_domains
        .into_iter()
        .map(|domain_name| {
            is_hypervisor_domain_managed(hypervisor, &domain_name)
                .map(|is_managed| is_managed.then_some(domain_name))
        })
        .collect::<Result<Vec<Option<String>>, LifecycleError>>()?
        .into_iter()
        .flatten()
        .collect();

    let managed_domains: BTreeSet<String> = declared_instance_names
        .into_iter()
        .chain(tagged_domains)
        .collect();

    let active_domains: Vec<String> = managed_domains
        .into_iter()
        .map(|domain_name| match hypervisor.domain_info(&domain_name) {
            Ok(info) if !info.state.is_quiescent() => Ok(Some(domain_name)),
            Ok(_) | Err(HypervisorError::DomainNotFound { .. }) => Ok(None),
            Err(error) => Err(LifecycleError::from(error)),
        })
        .collect::<Result<Vec<Option<String>>, LifecycleError>>()?
        .into_iter()
        .flatten()
        .collect();

    if active_domains.is_empty() {
        Ok(())
    } else {
        Err(LifecycleError::HypervisorNotQuiescent { active_domains })
    }
}
