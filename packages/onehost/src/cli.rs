use clap::{Args, Parser, Subcommand};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use thiserror::Error;

use crate::backup::{
    BackupEngine, BackupError, BackupOptions, RestoreEngine, RestoreError, RestoreOptions,
    generate_utc_backup_dir_name,
};
use crate::config::loader::{ManifestLoadError, ManifestLoader};
use crate::config::model::OnehostManifest;
use crate::config::validation::ManifestValidationError;
use crate::domain::element::DomainXmlElement;
use crate::domain::template::{
    DomainTemplateEngine, DomainTemplateInjectionParameters, DomainTemplateSynthesisError,
};
use crate::hypervisor::traits::{DomainState, Hypervisor, HypervisorError};
use crate::image::builder::{
    ImageBuildOptions, ImageBuildOutcome, ImageBuilder, ImageBuilderError,
};
use crate::image::iso_builder::BaseIsoBuilder;
use crate::image::tag::{ImageTagParseError, ImageTagSpecification};
use crate::image::uup::UupPackageFetcher;
use crate::lifecycle::{
    DestroyOptions, DomainLifecycleApplier, DomainLifecycleDestroyer, DomainLifecyclePlanner,
    InstancePlanAction, LifecycleError, ObservedInstanceState, OnehostPlan,
    ensure_hypervisor_quiescent, find_primary_disk_path, observe_instance,
};
use crate::lock::{ProcessLockError, ProcessLockGuard};
use crate::storage::{QemuImgStorage, StorageError};
use crate::xdg::XdgBaseDirectories;

/// Command-line interface definition for the onehost tool.
#[derive(Parser, Debug)]
#[command(
    name = "onehost",
    about = "Declarative Windows Libvirt/KVM lifecycle management and disaster recovery tool",
    version
)]
pub struct Cli {
    /// Path to the onehost.json declarative manifest
    #[arg(short, long, global = true, value_name = "PATH")]
    pub manifest: Option<PathBuf>,

    /// Emit machine-readable JSON output to stdout
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Commands,
}

/// Supported subcommands for onehost.
#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum Commands {
    /// Inspect live infrastructure and emit an execution plan against declared manifest
    Plan(PlanArgs),

    /// Reconcile live hypervisor and storage state to match declared manifest
    Apply(ApplyArgs),

    /// Gracefully shutdown and undefine a domain, optionally unlinking storage overlays
    Destroy(DestroyArgs),

    /// Perform a crash-consistent or live VSS-quiesced thin backup of an instance
    Backup(BackupArgs),

    /// Restore an instance from a staged backup directory with full disaster recovery
    Restore(RestoreArgs),

    /// Build and manage golden master QCOW2 images
    Image(ImageCommand),

    /// Query and display real-time operational status across declared instances and storage
    Status(StatusArgs),

    /// Validate declarative manifest, flavor media paths, and domain template XML offline
    Validate,
}

#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct PlanArgs {
    /// Optional target instance name filter
    #[arg(short = 'i', long)]
    pub instance: Option<String>,
}

#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct ApplyArgs {
    /// Optional target instance name filter
    #[arg(short = 'i', long)]
    pub instance: Option<String>,

    /// Proceed with state mutations without interactive confirmation
    #[arg(short = 'y', long)]
    pub auto_approve: bool,
}

#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct DestroyArgs {
    /// Target instance name to deprovision
    pub instance: String,

    /// Immediately force power off (virsh destroy) instead of graceful ACPI shutdown
    #[arg(short, long)]
    pub force: bool,

    /// Skip confirmation prompt
    #[arg(short = 'y', long)]
    pub auto_approve: bool,
}

#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct BackupArgs {
    /// Instance name to backup
    pub instance: String,

    /// Destination directory for backup artifacts
    #[arg(short, long)]
    pub target_dir: Option<PathBuf>,

    /// Skip guest VSS quiescing and perform crash-consistent snapshot
    #[arg(long)]
    pub crash_consistent: bool,

    /// Disable zlib compression on exported thin backup archives
    #[arg(long)]
    pub no_compress: bool,
}

#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct RestoreArgs {
    /// Staged backup directory containing manifest.json, domain.xml, and disk archives
    pub backup_dir: PathBuf,

    /// Optional target storage pool override
    #[arg(short, long)]
    pub pool: Option<String>,

    /// Allow restoring over an already defined hypervisor domain
    #[arg(long)]
    pub allow_overwrite: bool,
}

#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct ImageCommand {
    #[command(subcommand)]
    pub action: ImageSubcommands,
}

#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum ImageSubcommands {
    /// Build a golden master QCOW2 image from official ISO and OEMDRV derivation
    Build(ImageBuildArgs),
}

#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct ImageBuildArgs {
    /// Canonical Stage 2 image tag (<uup_id>/<edition>/<language>/<flavor>/r<rev>)
    pub tag: String,

    /// Custom scratch directory for build artifacts
    #[arg(long)]
    pub scratch_dir: Option<PathBuf>,

    /// Explicit path to Windows installation ISO
    #[arg(long)]
    pub iso: Option<PathBuf>,

    /// VM RAM allocation in megabytes (default: 8192)
    #[arg(long, default_value_t = 8192)]
    pub memory: u32,

    /// VM vCPU core count (default: 8)
    #[arg(long, default_value_t = 8)]
    pub cpus: u32,
}

#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct StatusArgs {
    /// Optional target instance name filter
    #[arg(short = 'i', long)]
    pub instance: Option<String>,
}

/// Classification of how a hypervisor domain relates to the declarative manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DomainManagementKind {
    Declared,
    Orphan,
    Unmanaged,
}

impl DomainManagementKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Declared => "declared",
            Self::Orphan => "orphan",
            Self::Unmanaged => "unmanaged",
        }
    }
}

/// Structured report of an individual instance's live operational status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceStatusReport {
    pub instance_name: String,
    pub management: DomainManagementKind,
    pub domain_state: Option<String>,
    pub vcpus: Option<u32>,
    pub memory_kib: Option<u64>,
    pub declared_pool: Option<String>,
    pub overlay_path: Option<PathBuf>,
    pub overlay_exists: bool,
    pub virtual_size_bytes: Option<u64>,
    pub actual_size_bytes: Option<u64>,
    pub backing_file: Option<PathBuf>,
}

/// Structured report produced by offline `onehost validate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationReport {
    pub valid: bool,
    pub isos: usize,
    pub flavors: usize,
    pub instances: usize,
}

/// Enumerates errors that can occur during CLI command execution.
#[derive(Debug, Error)]
pub enum CliError {
    #[error(
        "Manifest file not found at '{path}'. Please specify --manifest <PATH> or create onehost.json"
    )]
    ManifestNotFound { path: PathBuf },

    #[error("Failed to load manifest: {0}")]
    ManifestLoadError(#[from] ManifestLoadError),

    #[error("Manifest validation error: {0}")]
    ManifestValidationError(#[from] ManifestValidationError),

    #[error("Lifecycle planning error: {0}")]
    LifecycleError(#[from] LifecycleError),

    #[error("Backup error: {0}")]
    BackupError(#[from] BackupError),

    #[error("Restore error: {0}")]
    RestoreError(#[from] RestoreError),

    #[error("Image builder error: {0}")]
    ImageBuilderError(#[from] ImageBuilderError),

    #[error("Hypervisor error: {0}")]
    HypervisorError(#[from] HypervisorError),

    #[error("Storage error: {0}")]
    StorageError(#[from] StorageError),

    #[error("JSON serialization error: {0}")]
    JsonError(#[from] serde_json::Error),

    #[error("I/O error: {0}")]
    IoError(#[from] io::Error),

    #[error("Image tag parsing error: {0}")]
    TagError(#[from] ImageTagParseError),

    #[error("Process lock error: {0}")]
    ProcessLockError(#[from] ProcessLockError),

    #[error("Operation cancelled by operator")]
    OperationCancelled,

    #[error("Flavor '{flavor}' media '{field}' does not exist on filesystem: {path}")]
    FlavorMediaNotFound {
        flavor: String,
        field: String,
        path: PathBuf,
    },

    #[error(
        "Failed to read domain template XML for instance '{instance_name}' at '{path}': {source}"
    )]
    TemplateReadError {
        instance_name: String,
        path: PathBuf,
        source: io::Error,
    },

    #[error("Invalid domain template XML for instance '{instance_name}' at '{path}': {source}")]
    TemplateValidationError {
        instance_name: String,
        path: PathBuf,
        source: DomainTemplateSynthesisError,
    },

    #[error(
        "Domain template XML for instance '{instance_name}' references missing CD-ROM media file: {path}"
    )]
    TemplateMediaNotFound {
        instance_name: String,
        path: PathBuf,
    },

    #[error(
        "Synthesized domain XML for instance '{instance_name}' failed libvirt schema validation ('{path}'): {details}"
    )]
    TemplateSchemaValidationFailed {
        instance_name: String,
        path: PathBuf,
        details: String,
    },

    #[error(
        "Cannot determine backup destination for instance '{instance_name}': specify --target-dir or provide a manifest with storage.depot_backup_dir"
    )]
    MissingBackupDestination { instance_name: String },
}

/// Resolves the effective manifest path from explicit argument, current directory, or XDG config directory.
pub fn resolve_manifest_path(explicit_path: Option<&Path>) -> Result<PathBuf, CliError> {
    let xdg_directories = XdgBaseDirectories::from_process_environment();
    resolve_manifest_path_with_xdg(explicit_path, &xdg_directories)
}

fn resolve_manifest_path_with_xdg(
    explicit_path: Option<&Path>,
    xdg_directories: &XdgBaseDirectories,
) -> Result<PathBuf, CliError> {
    match explicit_path {
        Some(path) => {
            (path.exists())
                .then(|| path.to_path_buf())
                .ok_or_else(|| CliError::ManifestNotFound {
                    path: path.to_path_buf(),
                })
        }
        None => {
            let current_dir_manifest = PathBuf::from("onehost.json");
            if current_dir_manifest.exists() {
                Ok(current_dir_manifest)
            } else {
                let xdg_manifest = xdg_directories
                    .onehost_configuration_directory()
                    .map(|configuration_directory| configuration_directory.join("onehost.json"))
                    .map_err(|_| CliError::ManifestNotFound {
                        path: current_dir_manifest.clone(),
                    })?;

                (xdg_manifest.exists())
                    .then_some(xdg_manifest)
                    .ok_or(CliError::ManifestNotFound {
                        path: current_dir_manifest,
                    })
            }
        }
    }
}

fn resolve_optional_manifest_path_with_xdg(
    explicit_path: Option<&Path>,
    xdg_directories: &XdgBaseDirectories,
) -> Result<Option<PathBuf>, CliError> {
    match explicit_path {
        Some(path) => resolve_manifest_path_with_xdg(Some(path), xdg_directories).map(Some),
        None => Ok(resolve_manifest_path_with_xdg(None, xdg_directories).ok()),
    }
}

/// Formats a human-readable OpenTofu-style execution plan diff.
pub fn format_plan_human_readable(plan: &OnehostPlan) -> String {
    let prerequisite_lines = plan.prerequisite_image_builds.iter().map(|prereq| {
        let fetch_suffix = if prereq.iso_fetch_required {
            " (will fetch missing UUP ISO)"
        } else {
            ""
        };
        format!(
            "  * build base image '{}' -> {}{}",
            prereq.image_tag,
            prereq.golden_master_path.display(),
            fetch_suffix
        )
    });

    let action_lines = plan.actions.iter().map(|action| match action {
        InstancePlanAction::Create(state) => {
            format!(
                "  + create instance '{}' in pool '{}' (base: {})",
                state.desired.instance_name,
                state.desired.target_pool,
                state.desired.golden_master_path.display()
            )
        }
        InstancePlanAction::UpdateDomainXml(state) => {
            format!(
                "  ~ update instance '{}' domain XML\n{}",
                state.instance_name, state.diff_summary
            )
        }
        InstancePlanAction::Recreate(state) => {
            format!(
                "  ! recreate instance '{}': {}",
                state.desired.instance_name, state.reason
            )
        }
        InstancePlanAction::RelocateStoragePool(state) => {
            format!(
                "  > relocate instance '{}' storage from '{}' -> '{}'",
                state.instance_name, state.source_pool, state.target_pool
            )
        }
        InstancePlanAction::RecoverDanglingSnapshot(state) => {
            let devices = state
                .snapshots
                .iter()
                .map(|snap| format!("{} ({})", snap.target_device, snap.snapshot_path.display()))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "  ~ recover instance '{}' from dangling backup snapshot(s): {devices}",
                state.instance_name
            )
        }
        InstancePlanAction::Delete(state) => {
            format!("  - destroy instance '{}'", state.instance_name)
        }
        InstancePlanAction::NoOp(state) => {
            format!(
                "  <= no-op instance '{}' (matches declared state)",
                state.instance_name
            )
        }
    });

    let dangling_snapshot_lines = plan.dangling_snapshots.iter().map(|alert| {
        format!(
            "  ! warning: dangling backup snapshot on '{}' ({}): {}",
            alert.instance_name,
            alert.target_device,
            alert.snapshot_path.display()
        )
    });

    let actions_output = prerequisite_lines
        .chain(action_lines)
        .chain(dangling_snapshot_lines)
        .collect::<Vec<_>>()
        .join("\n");

    let count_builds = plan.prerequisite_image_builds.len();
    let count_creates = plan
        .actions
        .iter()
        .filter(|action| matches!(action, InstancePlanAction::Create(_)))
        .count();
    let count_updates = plan
        .actions
        .iter()
        .filter(|action| {
            matches!(
                action,
                InstancePlanAction::UpdateDomainXml(_)
                    | InstancePlanAction::RelocateStoragePool(_)
                    | InstancePlanAction::RecoverDanglingSnapshot(_)
            )
        })
        .count();
    let count_recreates = plan
        .actions
        .iter()
        .filter(|action| matches!(action, InstancePlanAction::Recreate(_)))
        .count();
    let count_destroys = plan
        .actions
        .iter()
        .filter(|action| matches!(action, InstancePlanAction::Delete(_)))
        .count();

    let build_prefix = if count_builds > 0 {
        format!("{count_builds} to build, ")
    } else {
        String::new()
    };

    format!(
        "Onehost Execution Plan\n\n{}\n\nPlan: {}{} to add, {} to change, {} to recreate, {} to destroy.",
        actions_output, build_prefix, count_creates, count_updates, count_recreates, count_destroys
    )
}

/// Collects live status reports across declared instances and any additional hypervisor domains.
pub fn collect_status_reports<H: Hypervisor>(
    manifest: &OnehostManifest,
    hypervisor: &H,
    storage: &QemuImgStorage,
    filter_instance: Option<&str>,
) -> Result<Vec<InstanceStatusReport>, CliError> {
    let declared_reports: Vec<InstanceStatusReport> = manifest
        .instances
        .iter()
        .filter(|(instance_name, _)| {
            filter_instance.is_none_or(|target_name| instance_name.as_str() == target_name)
        })
        .map(|(instance_name, instance_configuration)| {
            let domain_info = hypervisor.domain_info(instance_name).ok();
            let effective_pool = instance_configuration.effective_pool(instance_name)?;
            let pool_directory = hypervisor.resolve_pool_path(effective_pool)?;
            let overlay_path = pool_directory.join(format!("{instance_name}.qcow2"));

            let inspection = storage.inspect_image(&overlay_path).ok();
            let overlay_exists = inspection.is_some();

            let domain_state = domain_info
                .as_ref()
                .map(|info| format_domain_state(info.state));
            let vcpus = domain_info.as_ref().and_then(|info| info.vcpu_count);
            let memory_kib = domain_info.as_ref().and_then(|info| info.memory_kib);
            let virtual_size_bytes = inspection.as_ref().map(|info| info.virtual_size_bytes);
            let actual_size_bytes = inspection.as_ref().map(|info| info.actual_size_bytes);
            let backing_file = inspection.and_then(|info| info.backing_file);

            Ok(InstanceStatusReport {
                instance_name: instance_name.clone(),
                management: DomainManagementKind::Declared,
                domain_state,
                vcpus,
                memory_kib,
                declared_pool: Some(effective_pool.to_string()),
                overlay_path: Some(overlay_path),
                overlay_exists,
                virtual_size_bytes,
                actual_size_bytes,
                backing_file,
            })
        })
        .collect::<Result<Vec<InstanceStatusReport>, CliError>>()?;

    let extra_reports: Vec<InstanceStatusReport> = hypervisor
        .list_domains()?
        .into_iter()
        .filter(|domain_name| {
            !manifest.instances.contains_key(domain_name)
                && filter_instance.is_none_or(|target_name| domain_name.as_str() == target_name)
        })
        .map(
            |domain_name| match observe_instance(hypervisor, storage, &domain_name)? {
                ObservedInstanceState::Absent => Ok(InstanceStatusReport {
                    instance_name: domain_name,
                    management: DomainManagementKind::Unmanaged,
                    domain_state: None,
                    vcpus: None,
                    memory_kib: None,
                    declared_pool: None,
                    overlay_path: None,
                    overlay_exists: false,
                    virtual_size_bytes: None,
                    actual_size_bytes: None,
                    backing_file: None,
                }),
                ObservedInstanceState::Defined(domain) => {
                    let management = if domain.is_managed {
                        DomainManagementKind::Orphan
                    } else {
                        DomainManagementKind::Unmanaged
                    };
                    let overlay_path = if domain.is_managed {
                        domain.primary_disk_path()
                    } else {
                        domain
                            .attached_devices
                            .iter()
                            .find(|device| device.device_type == "disk")
                            .and_then(|device| {
                                find_primary_disk_path(
                                    &domain.attached_devices,
                                    &device.target_device,
                                )
                            })
                    };
                    let inspection = overlay_path
                        .as_deref()
                        .and_then(|path| storage.inspect_image(path).ok());
                    let overlay_exists = inspection.is_some();

                    Ok(InstanceStatusReport {
                        instance_name: domain_name,
                        management,
                        domain_state: Some(format_domain_state(domain.info.state)),
                        vcpus: domain.info.vcpu_count,
                        memory_kib: domain.info.memory_kib,
                        declared_pool: None,
                        overlay_path,
                        overlay_exists,
                        virtual_size_bytes: inspection.as_ref().map(|info| info.virtual_size_bytes),
                        actual_size_bytes: inspection.as_ref().map(|info| info.actual_size_bytes),
                        backing_file: inspection.and_then(|info| info.backing_file),
                    })
                }
            },
        )
        .collect::<Result<Vec<InstanceStatusReport>, CliError>>()?;

    Ok(declared_reports.into_iter().chain(extra_reports).collect())
}

fn format_domain_state(state: DomainState) -> String {
    match state {
        DomainState::Running => "running",
        DomainState::Shutoff => "shutoff",
        DomainState::Paused => "paused",
        DomainState::Crashed => "crashed",
        DomainState::Blocked => "blocked",
        DomainState::Pmsuspended => "pmsuspended",
        DomainState::Unknown => "unknown",
    }
    .to_string()
}

/// Formats a human-readable table of instance status reports.
pub fn format_status_table(reports: &[InstanceStatusReport]) -> String {
    let header = format!(
        "{:<16} {:<10} {:<10} {:<6} {:<10} {:<10} {:<10} {}",
        "INSTANCE", "MANAGEMENT", "STATE", "VCPUS", "MEM(MiB)", "POOL", "DISK", "BACKING"
    );
    let separator = "-".repeat(92);

    let rows = reports
        .iter()
        .map(|report| {
            let state = report.domain_state.as_deref().unwrap_or("undefined");
            let vcpus = report
                .vcpus
                .map(|count| count.to_string())
                .unwrap_or_else(|| "-".to_string());
            let memory_mib = report
                .memory_kib
                .map(|kibibytes| (kibibytes / 1024).to_string())
                .unwrap_or_else(|| "-".to_string());
            let disk_size = report
                .actual_size_bytes
                .map(|bytes| format!("{:.1}M", bytes as f64 / 1024.0 / 1024.0))
                .unwrap_or_else(|| "-".to_string());
            let backing = report
                .backing_file
                .as_ref()
                .and_then(|file_path| file_path.file_name())
                .and_then(|file_name| file_name.to_str())
                .unwrap_or("-");

            format!(
                "{:<16} {:<10} {:<10} {:<6} {:<10} {:<10} {:<10} {}",
                report.instance_name,
                report.management.as_str(),
                state,
                vcpus,
                memory_mib,
                report.declared_pool.as_deref().unwrap_or("-"),
                disk_size,
                backing
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    format!("{}\n{}\n{}", header, separator, rows)
}

fn confirm_operator_approval<R: BufRead, W: Write>(
    prompt: &str,
    input: &mut R,
    output: &mut W,
) -> Result<(), CliError> {
    write!(output, "{prompt} [yes/no]: ")?;
    output.flush()?;
    let mut response = String::new();
    input.read_line(&mut response)?;
    let normalized = response.trim().to_ascii_lowercase();
    (normalized == "yes" || normalized == "y")
        .then_some(())
        .ok_or(CliError::OperationCancelled)
}

fn validate_manifest_artifacts(manifest: &OnehostManifest) -> Result<ValidationReport, CliError> {
    manifest
        .flavors
        .iter()
        .try_fold((), |(), (flavor_name, flavor_config)| {
            flavor_config
                .oemdrv_path
                .exists()
                .then_some(())
                .ok_or_else(|| CliError::FlavorMediaNotFound {
                    flavor: flavor_name.clone(),
                    field: "oemdrv_path".to_string(),
                    path: flavor_config.oemdrv_path.clone(),
                })?;

            flavor_config
                .extra_isos
                .iter()
                .try_fold((), |(), (iso_key, iso_path)| {
                    iso_path
                        .exists()
                        .then_some(())
                        .ok_or_else(|| CliError::FlavorMediaNotFound {
                            flavor: flavor_name.clone(),
                            field: format!("extra_isos.{iso_key}"),
                            path: iso_path.clone(),
                        })
                })
        })?;

    manifest
        .instances
        .iter()
        .try_fold((), |(), (instance_name, instance_config)| {
            let template_xml_content = std::fs::read_to_string(&instance_config.template_xml)
                .map_err(|source| CliError::TemplateReadError {
                    instance_name: instance_name.clone(),
                    path: instance_config.template_xml.clone(),
                    source,
                })?;

            let synthetic_overlay_path =
                PathBuf::from(format!("/var/lib/onehost/images/{instance_name}.qcow2"));
            let synthetic_nvram_path = manifest
                .storage
                .nvram_dir
                .join(format!("{instance_name}_VARS.fd"));
            let injection_parameters = DomainTemplateInjectionParameters {
                instance_name,
                instance_uuid: instance_config.uuid.as_str(),
                overlay_disk_path: &synthetic_overlay_path,
                instance_nvram_path: &synthetic_nvram_path,
                nvram_template_path: Some(&manifest.storage.nvram_template),
            };
            let synthesized_xml = DomainTemplateEngine::synthesize_concrete_domain_xml(
                &template_xml_content,
                &injection_parameters,
            )
            .map_err(|source| CliError::TemplateValidationError {
                instance_name: instance_name.clone(),
                path: instance_config.template_xml.clone(),
                source,
            })?;

            let parsed_template =
                DomainXmlElement::parse(&template_xml_content).map_err(|err| {
                    CliError::TemplateValidationError {
                        instance_name: instance_name.clone(),
                        path: instance_config.template_xml.clone(),
                        source: DomainTemplateSynthesisError::from(err),
                    }
                })?;

            let cdrom_sources: Vec<PathBuf> = parsed_template
                .find_child_by_tag("devices")
                .into_iter()
                .flat_map(|devices| devices.find_children("disk"))
                .filter(|disk| disk.has_attribute_value("device", "cdrom"))
                .filter_map(|disk| disk.child_attribute("source", "file"))
                .map(PathBuf::from)
                .collect();

            cdrom_sources.into_iter().try_fold((), |(), media_path| {
                media_path
                    .exists()
                    .then_some(())
                    .ok_or_else(|| CliError::TemplateMediaNotFound {
                        instance_name: instance_name.clone(),
                        path: media_path,
                    })
            })?;

            let mut temp_xml_file = tempfile::NamedTempFile::new()?;
            temp_xml_file.write_all(synthesized_xml.as_bytes())?;
            let schema_output = std::process::Command::new("virt-xml-validate")
                .arg(temp_xml_file.path())
                .arg("domain")
                .output()?;

            schema_output.status.success().then_some(()).ok_or_else(|| {
                let stderr = String::from_utf8_lossy(&schema_output.stderr);
                let stdout = String::from_utf8_lossy(&schema_output.stdout);
                CliError::TemplateSchemaValidationFailed {
                    instance_name: instance_name.clone(),
                    path: instance_config.template_xml.clone(),
                    details: format!("{stdout}{stderr}").trim().to_string(),
                }
            })
        })?;

    Ok(ValidationReport {
        valid: true,
        isos: manifest.isos.len(),
        flavors: manifest.flavors.len(),
        instances: manifest.instances.len(),
    })
}

/// Dispatches a parsed CLI command using the process XDG environment and stdin.
pub fn dispatch<H: Hypervisor, W: Write>(
    cli: Cli,
    hypervisor: &H,
    storage: &QemuImgStorage,
    output: &mut W,
) -> Result<i32, CliError> {
    let xdg_directories = XdgBaseDirectories::from_process_environment();
    let mut stdin_lock = io::stdin().lock();
    dispatch_with_io(
        cli,
        hypervisor,
        storage,
        &xdg_directories,
        &mut stdin_lock,
        output,
    )
}

/// Dispatches a parsed CLI command with an explicit XDG directory resolver and process stdin.
pub fn dispatch_with_xdg<H: Hypervisor, W: Write>(
    cli: Cli,
    hypervisor: &H,
    storage: &QemuImgStorage,
    xdg_directories: &XdgBaseDirectories,
    output: &mut W,
) -> Result<i32, CliError> {
    let mut stdin_lock = io::stdin().lock();
    dispatch_with_io(
        cli,
        hypervisor,
        storage,
        xdg_directories,
        &mut stdin_lock,
        output,
    )
}

/// Dispatches a parsed CLI command to the appropriate imperative lifecycle shell with explicit XDG and I/O handles.
pub fn dispatch_with_io<H: Hypervisor, R: BufRead, W: Write>(
    cli: Cli,
    hypervisor: &H,
    storage: &QemuImgStorage,
    xdg_directories: &XdgBaseDirectories,
    input: &mut R,
    output: &mut W,
) -> Result<i32, CliError> {
    match cli.command {
        Commands::Plan(args) => {
            let manifest_path =
                resolve_manifest_path_with_xdg(cli.manifest.as_deref(), xdg_directories)?;
            let manifest = ManifestLoader::load_from_path(&manifest_path)?;

            let planner = DomainLifecyclePlanner::new(hypervisor, storage);
            let raw_plan = planner.plan(&manifest)?;
            let plan = match args.instance {
                Some(ref target_name) => raw_plan.filter_for_instance(target_name),
                None => raw_plan,
            };

            if cli.json {
                let serialized = serde_json::to_string_pretty(&plan)?;
                writeln!(output, "{serialized}")?;
            } else {
                let formatted = format_plan_human_readable(&plan);
                writeln!(output, "{formatted}")?;
            }

            Ok(0)
        }

        Commands::Apply(args) => {
            let lock_guard = ProcessLockGuard::acquire_from_environment(xdg_directories)?;
            let manifest_path =
                resolve_manifest_path_with_xdg(cli.manifest.as_deref(), xdg_directories)?;
            let manifest = ManifestLoader::load_from_path(&manifest_path)?;

            ensure_hypervisor_quiescent(hypervisor, manifest.instances.keys().cloned())?;

            let planner = DomainLifecyclePlanner::new(hypervisor, storage);
            let raw_plan = planner.plan(&manifest)?;
            let plan = match args.instance {
                Some(ref target_name) => raw_plan.filter_for_instance(target_name),
                None => raw_plan,
            };

            let has_mutations = !plan.prerequisite_image_builds.is_empty()
                || plan
                    .actions
                    .iter()
                    .any(|action| !matches!(action, InstancePlanAction::NoOp(_)));

            if !args.auto_approve && has_mutations {
                let formatted_plan = format_plan_human_readable(&plan);
                writeln!(output, "{formatted_plan}\n")?;
                confirm_operator_approval("Do you want to perform these actions?", input, output)?;
            }

            let applier = DomainLifecycleApplier::new(hypervisor, storage)
                .with_image_builder(build_image_builder_with_xdg(storage, xdg_directories));
            applier.apply_with_manifest(&plan, &manifest)?;

            writeln!(
                output,
                "Apply complete! All planned actions successfully reconciled."
            )?;
            drop(lock_guard);

            Ok(0)
        }

        Commands::Destroy(args) => {
            let lock_guard = ProcessLockGuard::acquire_from_environment(xdg_directories)?;
            let manifest_path =
                resolve_manifest_path_with_xdg(cli.manifest.as_deref(), xdg_directories)?;
            let manifest = ManifestLoader::load_from_path(&manifest_path)?;

            if !args.auto_approve {
                confirm_operator_approval(
                    &format!(
                        "Destroy instance '{}' (undefine domain with NVRAM cleanup and unlink overlay disk)?",
                        args.instance
                    ),
                    input,
                    output,
                )?;
            }

            let destroyer = DomainLifecycleDestroyer::new(hypervisor, storage);
            let destroy_options = DestroyOptions { force: args.force };

            destroyer.destroy(&args.instance, &manifest, &destroy_options)?;

            writeln!(
                output,
                "Instance '{}' successfully deprovisioned.",
                args.instance
            )?;
            drop(lock_guard);

            Ok(0)
        }

        Commands::Backup(args) => {
            let lock_guard = ProcessLockGuard::acquire_from_environment(xdg_directories)?;
            let manifest_path =
                resolve_optional_manifest_path_with_xdg(cli.manifest.as_deref(), xdg_directories)?;
            let manifest = match manifest_path {
                Some(ref path) => Some(ManifestLoader::load_from_path(path)?),
                None => None,
            };

            let backup_options = BackupOptions {
                quiesce: !args.crash_consistent,
                compress: !args.no_compress,
                timestamp: None,
            };

            let target_directory = match args.target_dir {
                Some(explicit_dir) => explicit_dir,
                None => {
                    let base_depot_backups = manifest
                        .as_ref()
                        .map(|item| item.storage.depot_backup_dir.clone())
                        .ok_or_else(|| CliError::MissingBackupDestination {
                            instance_name: args.instance.clone(),
                        })?;

                    let timestamp = generate_utc_backup_dir_name();

                    base_depot_backups.join(&args.instance).join(timestamp)
                }
            };

            let backup_engine = BackupEngine::new(hypervisor, storage);
            let manifest_result = backup_engine.backup_instance(
                &args.instance,
                &target_directory,
                &backup_options,
                manifest.as_ref(),
            )?;

            if cli.json {
                let serialized = serde_json::to_string_pretty(&manifest_result)?;
                writeln!(output, "{serialized}")?;
            } else {
                writeln!(
                    output,
                    "Backup complete! Staged {} disk(s) in: {}",
                    manifest_result.disks.len(),
                    target_directory.display()
                )?;
            }
            drop(lock_guard);

            Ok(0)
        }

        Commands::Restore(args) => {
            let lock_guard = ProcessLockGuard::acquire_from_environment(xdg_directories)?;
            let manifest_path =
                resolve_optional_manifest_path_with_xdg(cli.manifest.as_deref(), xdg_directories)?;
            let manifest = match manifest_path {
                Some(ref path) => Some(ManifestLoader::load_from_path(path)?),
                None => None,
            };

            let restore_options = RestoreOptions {
                target_pool: args.pool,
                depot_store_dir: manifest
                    .as_ref()
                    .map(|manifest| manifest.storage.depot_store_dir.clone()),
                nvram_dir: manifest
                    .as_ref()
                    .map(|manifest| manifest.storage.nvram_dir.clone()),
                allow_overwrite: args.allow_overwrite,
            };

            let restore_engine = RestoreEngine::new(hypervisor, storage);
            restore_engine.restore_instance(
                &args.backup_dir,
                &restore_options,
                manifest.as_ref(),
            )?;

            writeln!(
                output,
                "Restore complete! Instance successfully restored from: {}",
                args.backup_dir.display()
            )?;
            drop(lock_guard);

            Ok(0)
        }

        Commands::Image(ImageCommand { action }) => match action {
            ImageSubcommands::Build(args) => {
                let lock_guard = ProcessLockGuard::acquire_from_environment(xdg_directories)?;
                let manifest_path =
                    resolve_manifest_path_with_xdg(cli.manifest.as_deref(), xdg_directories)?;
                let manifest = ManifestLoader::load_from_path(&manifest_path)?;

                let image_tag: ImageTagSpecification = args.tag.parse()?;
                let build_options = ImageBuildOptions {
                    scratch_dir: args.scratch_dir,
                    iso_path: args.iso,
                    memory_mb: args.memory,
                    cpu_count: args.cpus,
                };

                let builder = build_image_builder_with_xdg(storage, xdg_directories);
                let outcome = builder.build_image(&manifest, &image_tag, &build_options)?;

                match outcome {
                    ImageBuildOutcome::AlreadyExists { golden_master_path } => {
                        writeln!(
                            output,
                            "Golden master already exists at: {}",
                            golden_master_path.display()
                        )?;
                    }
                    ImageBuildOutcome::Built {
                        golden_master_path,
                        virtual_size_bytes,
                        archive_size_bytes,
                    } => {
                        writeln!(
                            output,
                            "Golden master successfully created!\nPath: {}\nVirtual Size: {} GiB\nArchive Size: {} MiB",
                            golden_master_path.display(),
                            virtual_size_bytes / 1024 / 1024 / 1024,
                            archive_size_bytes / 1024 / 1024
                        )?;
                    }
                }
                drop(lock_guard);

                Ok(0)
            }
        },

        Commands::Status(args) => {
            let manifest_path =
                resolve_manifest_path_with_xdg(cli.manifest.as_deref(), xdg_directories)?;
            let manifest = ManifestLoader::load_from_path(&manifest_path)?;

            let reports =
                collect_status_reports(&manifest, hypervisor, storage, args.instance.as_deref())?;

            if cli.json {
                let serialized = serde_json::to_string_pretty(&reports)?;
                writeln!(output, "{serialized}")?;
            } else {
                let formatted = format_status_table(&reports);
                writeln!(output, "{formatted}")?;
            }

            Ok(0)
        }

        Commands::Validate => {
            let manifest_path =
                resolve_manifest_path_with_xdg(cli.manifest.as_deref(), xdg_directories)?;
            let manifest = ManifestLoader::load_from_path(&manifest_path)?;
            let report = validate_manifest_artifacts(&manifest)?;

            if cli.json {
                let serialized = serde_json::to_string_pretty(&report)?;
                writeln!(output, "{serialized}")?;
            } else {
                writeln!(
                    output,
                    "Manifest valid: {} ISO(s), {} flavor(s), {} instance(s).",
                    report.isos, report.flavors, report.instances
                )?;
            }

            Ok(0)
        }
    }
}

fn build_image_builder_with_xdg<'a>(
    storage: &'a QemuImgStorage,
    xdg_directories: &XdgBaseDirectories,
) -> ImageBuilder<'a> {
    let package_fetcher =
        match UupPackageFetcher::new(storage).with_xdg_directories(xdg_directories) {
            Ok(configured) => configured,
            Err(_) => UupPackageFetcher::new(storage),
        };
    let base_iso_builder = BaseIsoBuilder::new(storage).with_package_fetcher(package_fetcher);
    ImageBuilder::new(storage).with_base_iso_builder(base_iso_builder)
}
