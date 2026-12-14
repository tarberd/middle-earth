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

pub use applier::DomainLifecycleApplier;
pub use destroyer::{DestroyOptions, DomainLifecycleDestroyer};
pub use planner::{
    DanglingSnapshotAlert, DomainLifecyclePlanner, InstancePlanAction, OnehostPlan,
    PrerequisiteImageBuildAction, TemplateResolver,
};

/// Enumerates errors that can occur during domain lifecycle planning, application, or destruction.
#[derive(Debug, Error)]
pub enum LifecycleError {
    #[error("Lifecycle policy violation for '{instance_name}': {details}")]
    LifecyclePolicyViolation {
        instance_name: String,
        details: String,
    },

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

    #[error("Configuration error: {details}")]
    ConfigurationError { details: String },

    #[error(
        "Hypervisor is not quiescent: managed domain(s) {active_domains:?} must be shut off before planning or applying changes"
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
}

/// Finds the primary OS disk source path from a domain's attached block devices.
pub fn find_primary_disk_path(attached_devices: &[BlockDeviceInfo]) -> Option<PathBuf> {
    attached_devices
        .iter()
        .find(|device| device.target_device == "sda" || device.device_type == "disk")
        .and_then(|device| device.source_file.clone())
}

/// Checks whether a hypervisor domain carries the Onehost managed metadata marker,
/// handling transient domains where `--inactive` XML is unavailable.
pub fn is_hypervisor_domain_managed<H: Hypervisor>(
    hypervisor: &H,
    domain_name: &str,
) -> Result<bool, LifecycleError> {
    let maybe_xml = match hypervisor.dump_xml(domain_name, true) {
        Ok(xml) => Ok(Some(xml)),
        Err(HypervisorError::DomainNotFound { .. }) => Ok(None),
        Err(HypervisorError::CommandExecutionFailed { .. }) => {
            match hypervisor.dump_xml(domain_name, false) {
                Ok(active_xml) => Ok(Some(active_xml)),
                Err(HypervisorError::DomainNotFound { .. }) => Ok(None),
                Err(error) => Err(LifecycleError::from(error)),
            }
        }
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
