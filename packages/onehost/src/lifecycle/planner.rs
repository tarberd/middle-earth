use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::config::model::{InstanceConfiguration, OnehostManifest};
use crate::domain::diff::DomainXmlDiffer;
use crate::domain::template::{DomainTemplateEngine, DomainTemplateInjectionParameters};
use crate::hypervisor::traits::Hypervisor;
use crate::image::tag::{FlavorResolutionError, ImagePathResolver, ImageTagSpecification};
use crate::image::uup::is_non_empty_file;
use serde::{Deserialize, Serialize};

use crate::lifecycle::LifecycleError;
use crate::lifecycle::state::{
    BrokenStorageReason, ObservedInstanceState, ObservedStorageState, observe_instance,
};
use crate::storage::{QemuImgStorage, StorageError};

/// Prerequisite action to build an unbuilt Base Image in the depot store before instance reconciliation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrerequisiteImageBuildAction {
    pub image_tag: ImageTagSpecification,
    pub golden_master_path: PathBuf,
    pub depot_iso_path: PathBuf,
    pub iso_fetch_required: bool,
}

/// Alert describing a dangling snapshot from an interrupted backup that needs recovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DanglingSnapshotAlert {
    pub instance_name: String,
    pub target_device: String,
    pub snapshot_path: PathBuf,
}

/// Action to reconcile a declared instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstancePlanAction {
    Create {
        instance_name: String,
        concrete_xml: String,
        target_pool: String,
        overlay_path: PathBuf,
        base_cache_path: PathBuf,
        golden_master_path: PathBuf,
        nvram_path: PathBuf,
        nvram_template_path: PathBuf,
    },
    UpdateDomainXml {
        instance_name: String,
        concrete_xml: String,
        diff_summary: String,
    },
    Recreate {
        instance_name: String,
        reason: String,
        concrete_xml: String,
        target_pool: String,
        overlay_path: PathBuf,
        base_cache_path: PathBuf,
        golden_master_path: PathBuf,
        nvram_path: PathBuf,
        nvram_template_path: PathBuf,
    },
    RelocateStoragePool {
        instance_name: String,
        source_pool: String,
        target_pool: String,
        source_overlay_path: PathBuf,
        target_overlay_path: PathBuf,
        target_base_cache_path: PathBuf,
        golden_master_path: PathBuf,
        concrete_xml: String,
    },
    Delete {
        instance_name: String,
        target_pool: Option<String>,
        overlay_path: Option<PathBuf>,
    },
    NoOp {
        instance_name: String,
    },
}

impl InstancePlanAction {
    pub fn instance_name(&self) -> &str {
        match self {
            Self::Create { instance_name, .. }
            | Self::UpdateDomainXml { instance_name, .. }
            | Self::Recreate { instance_name, .. }
            | Self::RelocateStoragePool { instance_name, .. }
            | Self::Delete { instance_name, .. }
            | Self::NoOp { instance_name } => instance_name,
        }
    }

    pub fn required_golden_master_path(&self) -> Option<&Path> {
        match self {
            Self::Create {
                golden_master_path, ..
            }
            | Self::Recreate {
                golden_master_path, ..
            }
            | Self::RelocateStoragePool {
                golden_master_path, ..
            } => Some(golden_master_path.as_path()),
            Self::UpdateDomainXml { .. } | Self::Delete { .. } | Self::NoOp { .. } => None,
        }
    }
}

/// Structured execution plan comparing declared manifest state against live infrastructure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnehostPlan {
    #[serde(default)]
    pub prerequisite_image_builds: Vec<PrerequisiteImageBuildAction>,
    pub actions: Vec<InstancePlanAction>,
    pub dangling_snapshots: Vec<DanglingSnapshotAlert>,
}

impl OnehostPlan {
    /// Returns a new plan restricted to a single target instance and its required prerequisite image builds.
    pub fn filter_for_instance(self, target_instance: &str) -> Self {
        let filtered_actions: Vec<InstancePlanAction> = self
            .actions
            .into_iter()
            .filter(|action| action.instance_name() == target_instance)
            .collect();

        let required_masters: Vec<PathBuf> = filtered_actions
            .iter()
            .filter_map(|action| action.required_golden_master_path().map(Path::to_path_buf))
            .collect();

        let filtered_prerequisites: Vec<PrerequisiteImageBuildAction> = self
            .prerequisite_image_builds
            .into_iter()
            .filter(|prereq| required_masters.contains(&prereq.golden_master_path))
            .collect();

        let filtered_dangling_snapshots: Vec<DanglingSnapshotAlert> = self
            .dangling_snapshots
            .into_iter()
            .filter(|alert| alert.instance_name == target_instance)
            .collect();

        Self {
            prerequisite_image_builds: filtered_prerequisites,
            actions: filtered_actions,
            dangling_snapshots: filtered_dangling_snapshots,
        }
    }
}

/// Type alias for custom template content resolver function.
pub type TemplateResolver = Box<dyn Fn(&Path) -> Result<String, LifecycleError> + Send + Sync>;

/// Pure, stateless planner calculating actions needed to reconcile manifest into reality.
pub struct DomainLifecyclePlanner<'a, H: Hypervisor> {
    pub hypervisor: &'a H,
    pub storage: &'a QemuImgStorage,
    pub template_resolver: Option<TemplateResolver>,
}

impl<'a, H: Hypervisor> DomainLifecyclePlanner<'a, H> {
    /// Creates a new DomainLifecyclePlanner.
    pub fn new(hypervisor: &'a H, storage: &'a QemuImgStorage) -> Self {
        Self {
            hypervisor,
            storage,
            template_resolver: None,
        }
    }

    /// Functional builder: injects a custom template content resolver (useful for testing).
    pub fn with_template_resolver<F>(self, resolver: F) -> Self
    where
        F: Fn(&Path) -> Result<String, LifecycleError> + Send + Sync + 'static,
    {
        Self {
            template_resolver: Some(Box::new(resolver)),
            ..self
        }
    }

    /// Evaluates the declared manifest against live hypervisor and storage state (read-only).
    pub fn plan(&self, manifest: &OnehostManifest) -> Result<OnehostPlan, LifecycleError> {
        let planned_instances = manifest
            .instances
            .iter()
            .map(|(instance_name, instance_configuration)| {
                self.plan_instance(instance_name, instance_configuration, manifest)
            })
            .collect::<Result<
                Vec<(
                    Option<PrerequisiteImageBuildAction>,
                    InstancePlanAction,
                    Vec<DanglingSnapshotAlert>,
                )>,
                LifecycleError,
            >>()?;

        let (deduplicated_prerequisites, declared_actions, dangling_snapshots) =
            planned_instances.into_iter().fold(
                (
                    BTreeMap::<PathBuf, PrerequisiteImageBuildAction>::new(),
                    Vec::new(),
                    Vec::new(),
                ),
                |(mut prereqs, mut accumulated_actions, mut accumulated_alerts),
                 (maybe_prereq, action, alerts)| {
                    if let Some(prereq) = maybe_prereq {
                        prereqs
                            .entry(prereq.golden_master_path.clone())
                            .or_insert(prereq);
                    }
                    accumulated_actions.push(action);
                    accumulated_alerts.extend(alerts);
                    (prereqs, accumulated_actions, accumulated_alerts)
                },
            );

        let orphan_actions = self.plan_orphan_domains(manifest)?;
        let actions: Vec<InstancePlanAction> =
            declared_actions.into_iter().chain(orphan_actions).collect();

        Ok(OnehostPlan {
            prerequisite_image_builds: deduplicated_prerequisites.into_values().collect(),
            actions,
            dangling_snapshots,
        })
    }

    fn plan_orphan_domains(
        &self,
        manifest: &OnehostManifest,
    ) -> Result<Vec<InstancePlanAction>, LifecycleError> {
        let defined_domains = self.hypervisor.list_domains()?;
        defined_domains
            .into_iter()
            .filter(|domain_name| !manifest.instances.contains_key(domain_name))
            .map(|domain_name| {
                match observe_instance(self.hypervisor, self.storage, &domain_name)? {
                    ObservedInstanceState::Defined(domain) if domain.is_managed => {
                        let overlay_path = domain.primary_disk_path();
                        let target_pool = overlay_path
                            .as_deref()
                            .and_then(Path::parent)
                            .map(|directory| self.hypervisor.resolve_pool_name_by_path(directory))
                            .transpose()?
                            .flatten();

                        Ok(Some(InstancePlanAction::Delete {
                            instance_name: domain_name,
                            target_pool,
                            overlay_path,
                        }))
                    }
                    ObservedInstanceState::Absent | ObservedInstanceState::Defined(_) => Ok(None),
                }
            })
            .collect::<Result<Vec<Option<InstancePlanAction>>, LifecycleError>>()
            .map(|items| items.into_iter().flatten().collect())
    }

    fn plan_instance(
        &self,
        instance_name: &str,
        instance_configuration: &InstanceConfiguration,
        manifest: &OnehostManifest,
    ) -> Result<
        (
            Option<PrerequisiteImageBuildAction>,
            InstancePlanAction,
            Vec<DanglingSnapshotAlert>,
        ),
        LifecycleError,
    > {
        let effective_pool = instance_configuration.effective_pool(instance_name)?;
        let target_pool_directory = self.hypervisor.resolve_pool_path(effective_pool)?;

        manifest
            .flavors
            .contains_key(&instance_configuration.image.flavor)
            .then_some(())
            .ok_or_else(|| FlavorResolutionError::UnknownFlavor {
                requested_flavor: instance_configuration.image.flavor.clone(),
                available_flavors: manifest.flavors.keys().cloned().collect(),
            })?;

        let golden_master_path = ImagePathResolver::resolve_depot_master_path(
            &manifest.storage.depot_store_dir,
            &instance_configuration.image,
        );

        let base_cache_path = ImagePathResolver::resolve_storage_pool_base_path(
            &target_pool_directory,
            &instance_configuration.image,
        );

        let overlay_path =
            ImagePathResolver::resolve_instance_overlay_path(&target_pool_directory, instance_name);

        let nvram_path = manifest
            .storage
            .nvram_dir
            .join(format!("{instance_name}_VARS.fd"));

        // Read domain template XML via custom resolver or storage manager
        let template_xml_content = match &self.template_resolver {
            Some(resolver) => resolver(&instance_configuration.template_xml)?,
            None => self
                .storage
                .read_file(&instance_configuration.template_xml)?,
        };

        let injection_parameters = DomainTemplateInjectionParameters {
            instance_name,
            instance_uuid: &instance_configuration.uuid,
            overlay_disk_path: &overlay_path,
            instance_nvram_path: &nvram_path,
            nvram_template_path: Some(&manifest.storage.nvram_template),
        };

        let concrete_xml = DomainTemplateEngine::synthesize_concrete_domain_xml(
            &template_xml_content,
            &injection_parameters,
        )?;

        let observed_state = observe_instance(self.hypervisor, self.storage, instance_name)?;

        let (action, dangling_snapshot_alerts) = match observed_state {
            ObservedInstanceState::Absent => {
                let create_action = InstancePlanAction::Create {
                    instance_name: instance_name.to_string(),
                    concrete_xml,
                    target_pool: effective_pool.to_string(),
                    overlay_path,
                    base_cache_path,
                    golden_master_path: golden_master_path.clone(),
                    nvram_path,
                    nvram_template_path: manifest.storage.nvram_template.clone(),
                };
                Ok((create_action, Vec::new()))
            }
            ObservedInstanceState::Defined(domain) => {
                let domain_diff_result =
                    DomainXmlDiffer::compare_domain_xmls(&concrete_xml, &domain.current_xml)?;

                let expected_base_filename =
                    ImagePathResolver::resolve_base_image_filename(&instance_configuration.image);

                let classify_clean_overlay = |active_disk_path: &Path,
                                              backing_file: Option<&Path>|
                 -> Option<InstancePlanAction> {
                    let backing_matches_base = backing_file.is_some_and(|backing_file_path| {
                        backing_file_path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| name == expected_base_filename)
                            || backing_file_path == base_cache_path.as_path()
                            || backing_file_path == golden_master_path.as_path()
                    });

                    if !backing_matches_base {
                        Some(InstancePlanAction::Recreate {
                            instance_name: instance_name.to_string(),
                            reason: format!(
                                "Base image changed to '{expected_base_filename}' (forces replacement)"
                            ),
                            concrete_xml: concrete_xml.clone(),
                            target_pool: effective_pool.to_string(),
                            overlay_path: overlay_path.clone(),
                            base_cache_path: base_cache_path.clone(),
                            golden_master_path: golden_master_path.clone(),
                            nvram_path: nvram_path.clone(),
                            nvram_template_path: manifest.storage.nvram_template.clone(),
                        })
                    } else {
                        let active_disk_directory = active_disk_path.parent();
                        let target_overlay_directory = overlay_path.parent();

                        if active_disk_directory != target_overlay_directory {
                            let source_pool = active_disk_directory
                                .and_then(|directory_path| {
                                    self.hypervisor
                                        .resolve_pool_name_by_path(directory_path)
                                        .ok()
                                        .flatten()
                                })
                                .or_else(|| {
                                    active_disk_directory.map(|directory_path| {
                                        directory_path.to_string_lossy().to_string()
                                    })
                                })
                                .unwrap_or_else(|| "unknown".to_string());

                            Some(InstancePlanAction::RelocateStoragePool {
                                instance_name: instance_name.to_string(),
                                source_pool,
                                target_pool: effective_pool.to_string(),
                                source_overlay_path: active_disk_path.to_path_buf(),
                                target_overlay_path: overlay_path.clone(),
                                target_base_cache_path: base_cache_path.clone(),
                                golden_master_path: golden_master_path.clone(),
                                concrete_xml: concrete_xml.clone(),
                            })
                        } else {
                            None
                        }
                    }
                };

                let missing_overlay_recreate = |missing_path: &Path| InstancePlanAction::Recreate {
                    instance_name: instance_name.to_string(),
                    reason: format!(
                        "Primary overlay disk '{}' is missing on disk (forces replacement)",
                        missing_path.display()
                    ),
                    concrete_xml: concrete_xml.clone(),
                    target_pool: effective_pool.to_string(),
                    overlay_path: overlay_path.clone(),
                    base_cache_path: base_cache_path.clone(),
                    golden_master_path: golden_master_path.clone(),
                    nvram_path: nvram_path.clone(),
                    nvram_template_path: manifest.storage.nvram_template.clone(),
                };

                let primary_disk_path = domain.primary_disk_path();

                let (storage_reconciliation_action, dangling_snapshot_alerts): (
                    Option<InstancePlanAction>,
                    Vec<DanglingSnapshotAlert>,
                ) = match domain.storage {
                    ObservedStorageState::CleanOverlay {
                        overlay_path: active_disk_path,
                        inspection,
                        ..
                    } => (
                        classify_clean_overlay(
                            &active_disk_path,
                            inspection.backing_file.as_deref(),
                        ),
                        Vec::new(),
                    ),
                    ObservedStorageState::Broken {
                        reason: BrokenStorageReason::MissingOverlayFile { path, .. },
                    } => (Some(missing_overlay_recreate(&path)), Vec::new()),
                    ObservedStorageState::Broken {
                        reason:
                            BrokenStorageReason::MissingOsDiskMetadata
                            | BrokenStorageReason::DetachedOsDisk { .. },
                    } => (None, Vec::new()),
                    ObservedStorageState::DanglingSnapshot { snapshots } => {
                        let alerts: Vec<DanglingSnapshotAlert> = snapshots
                            .into_iter()
                            .map(|snapshot| DanglingSnapshotAlert {
                                instance_name: instance_name.to_string(),
                                target_device: snapshot.target_device,
                                snapshot_path: snapshot.snapshot_path,
                            })
                            .collect();

                        let action_from_primary = primary_disk_path
                            .as_deref()
                            .map(|active_disk_path| -> Result<Option<InstancePlanAction>, LifecycleError> {
                                match self.storage.inspect_image(active_disk_path) {
                                    Ok(inspection) => Ok(classify_clean_overlay(
                                        active_disk_path,
                                        inspection.backing_file.as_deref(),
                                    )),
                                    Err(StorageError::SourceFileNotFound { .. }) => {
                                        Ok(Some(missing_overlay_recreate(active_disk_path)))
                                    }
                                    Err(storage_error) => Err(LifecycleError::from(storage_error)),
                                }
                            })
                            .transpose()?
                            .flatten();

                        (action_from_primary, alerts)
                    }
                };

                let action = match storage_reconciliation_action {
                    Some(reconciliation_action) => reconciliation_action,
                    None if domain_diff_result.has_drift => InstancePlanAction::UpdateDomainXml {
                        instance_name: instance_name.to_string(),
                        concrete_xml,
                        diff_summary: domain_diff_result.summary(),
                    },
                    None => InstancePlanAction::NoOp {
                        instance_name: instance_name.to_string(),
                    },
                };

                Ok::<(InstancePlanAction, Vec<DanglingSnapshotAlert>), LifecycleError>((
                    action,
                    dangling_snapshot_alerts,
                ))
            }
        }?;

        let prerequisite_build = action
            .required_golden_master_path()
            .filter(|required_master| self.storage.inspect_image(required_master).is_err())
            .map(|required_master| {
                let iso_tag = manifest
                    .resolve_iso_for_image(&instance_configuration.image)
                    .ok_or_else(|| {
                        let available_isos: Vec<String> = manifest
                            .isos
                            .iter()
                            .map(ToString::to_string)
                            .collect::<std::collections::BTreeSet<_>>()
                            .into_iter()
                            .collect();
                        LifecycleError::from(
                            crate::config::validation::ManifestValidationError::ReferencedIsoNotFound {
                                instance_name: instance_name.to_string(),
                                release_tuple: instance_configuration.image.release_tuple(),
                                available_isos,
                            },
                        )
                    })?;
                let depot_iso_path = ImagePathResolver::resolve_depot_iso_path(
                    &manifest.storage.depot_iso_dir,
                    iso_tag,
                );
                let iso_fetch_required = !is_non_empty_file(&depot_iso_path);

                Ok::<PrerequisiteImageBuildAction, LifecycleError>(PrerequisiteImageBuildAction {
                    image_tag: instance_configuration.image.clone(),
                    golden_master_path: required_master.to_path_buf(),
                    depot_iso_path,
                    iso_fetch_required,
                })
            })
            .transpose()?;

        Ok((prerequisite_build, action, dangling_snapshot_alerts))
    }
}
