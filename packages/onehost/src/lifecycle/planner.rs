use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::config::model::{InstanceConfiguration, OnehostManifest};
use crate::domain::diff::DomainXmlDiffer;
use crate::domain::template::{DomainTemplateEngine, DomainTemplateInjectionParameters};
use crate::hypervisor::traits::Hypervisor;
use crate::image::artifact::{
    BaseImageStoreState, IsoArtifactState, observe_base_image_in_store, observe_iso_artifact,
};
use crate::image::tag::{FlavorResolutionError, ImagePathResolver, ImageTagSpecification};
use serde::{Deserialize, Serialize};

use crate::lifecycle::LifecycleError;
use crate::lifecycle::state::{
    AbsentState, BrokenStorageReason, ConvergedState, DesiredInstance, ObservedInstanceState,
    OrphanState, PoolDriftedState, ReconciledInstanceState, RecreateState, XmlDriftedState,
    classify_clean_overlay_state, classify_instance, observe_instance,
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

/// Action to reconcile a declared or orphan instance, directly wrapping its canonical source state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstancePlanAction {
    Create(AbsentState),
    UpdateDomainXml(XmlDriftedState),
    Recreate(RecreateState),
    RelocateStoragePool(PoolDriftedState),
    Delete(OrphanState),
    NoOp(ConvergedState),
}

impl InstancePlanAction {
    pub fn instance_name(&self) -> &str {
        match self {
            Self::Create(state) => &state.desired.instance_name,
            Self::UpdateDomainXml(state) => &state.instance_name,
            Self::Recreate(state) => &state.desired.instance_name,
            Self::RelocateStoragePool(state) => &state.instance_name,
            Self::Delete(state) => &state.instance_name,
            Self::NoOp(state) => &state.instance_name,
        }
    }

    pub fn required_golden_master_path(&self) -> Option<&Path> {
        match self {
            Self::Create(state) => Some(state.desired.golden_master_path.as_path()),
            Self::Recreate(state) => Some(state.desired.golden_master_path.as_path()),
            Self::RelocateStoragePool(state) => Some(state.golden_master_path.as_path()),
            Self::UpdateDomainXml(_) | Self::Delete(_) | Self::NoOp(_) => None,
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

                        Ok(Some(InstancePlanAction::Delete(OrphanState {
                            instance_name: domain_name,
                            target_pool,
                            overlay_path,
                        })))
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

        let desired = DesiredInstance {
            instance_name: instance_name.to_string(),
            concrete_xml,
            target_pool: effective_pool.to_string(),
            overlay_path,
            base_cache_path,
            golden_master_path,
            nvram_path,
            nvram_template_path: manifest.storage.nvram_template.clone(),
        };
        let expected_base_filename =
            ImagePathResolver::resolve_base_image_filename(&instance_configuration.image);

        let resolve_pool_name = |directory_path: &Path| {
            self.hypervisor
                .resolve_pool_name_by_path(directory_path)
                .ok()
                .flatten()
        };

        let observed_state = observe_instance(self.hypervisor, self.storage, instance_name)?;
        let reconciled_state = classify_instance(
            observed_state,
            desired,
            &expected_base_filename,
            resolve_pool_name,
        )?;

        let (action, dangling_snapshot_alerts) = match reconciled_state {
            ReconciledInstanceState::Absent(state) => {
                (InstancePlanAction::Create(state), Vec::new())
            }
            ReconciledInstanceState::Converged(state) => {
                (InstancePlanAction::NoOp(state), Vec::new())
            }
            ReconciledInstanceState::XmlDrifted(state) => {
                (InstancePlanAction::UpdateDomainXml(state), Vec::new())
            }
            ReconciledInstanceState::PoolDrifted(state) => {
                (InstancePlanAction::RelocateStoragePool(state), Vec::new())
            }
            ReconciledInstanceState::BaseImageDrifted(state) => {
                (InstancePlanAction::Recreate(state), Vec::new())
            }
            ReconciledInstanceState::BrokenStorage(broken) => {
                let action = match broken.reason {
                    BrokenStorageReason::MissingOverlayFile { path, .. } => {
                        InstancePlanAction::Recreate(RecreateState {
                            reason: format!(
                                "Primary overlay disk '{}' is missing on disk (forces replacement)",
                                path.display()
                            ),
                            desired: broken.desired,
                        })
                    }
                    BrokenStorageReason::MissingOsDiskMetadata
                    | BrokenStorageReason::DetachedOsDisk { .. } => {
                        let diff = DomainXmlDiffer::compare_domain_xmls(
                            &broken.desired.concrete_xml,
                            &broken.current_xml,
                        )?;
                        if diff.has_drift {
                            InstancePlanAction::UpdateDomainXml(XmlDriftedState {
                                instance_name: broken.desired.instance_name,
                                concrete_xml: broken.desired.concrete_xml,
                                diff_summary: diff.summary(),
                            })
                        } else {
                            InstancePlanAction::NoOp(ConvergedState {
                                instance_name: broken.desired.instance_name,
                            })
                        }
                    }
                };
                (action, Vec::new())
            }
            ReconciledInstanceState::DanglingSnapshot(dangling) => {
                let alerts: Vec<DanglingSnapshotAlert> = dangling
                    .snapshots
                    .into_iter()
                    .map(|snapshot| DanglingSnapshotAlert {
                        instance_name: dangling.instance_name.clone(),
                        target_device: snapshot.target_device,
                        snapshot_path: snapshot.snapshot_path,
                    })
                    .collect();

                let action = match dangling.primary_disk_path.as_deref() {
                    Some(active_disk_path) => match self.storage.inspect_image(active_disk_path) {
                        Ok(inspection) => match classify_clean_overlay_state(
                            active_disk_path,
                            inspection.backing_file.as_deref(),
                            &dangling.current_xml,
                            dangling.desired,
                            &expected_base_filename,
                            resolve_pool_name,
                        )? {
                            ReconciledInstanceState::Converged(state) => {
                                InstancePlanAction::NoOp(state)
                            }
                            ReconciledInstanceState::XmlDrifted(state) => {
                                InstancePlanAction::UpdateDomainXml(state)
                            }
                            ReconciledInstanceState::PoolDrifted(state) => {
                                InstancePlanAction::RelocateStoragePool(state)
                            }
                            ReconciledInstanceState::BaseImageDrifted(state) => {
                                InstancePlanAction::Recreate(state)
                            }
                            ReconciledInstanceState::Absent(state) => {
                                InstancePlanAction::Create(state)
                            }
                            ReconciledInstanceState::BrokenStorage(_)
                            | ReconciledInstanceState::DanglingSnapshot(_) => {
                                InstancePlanAction::NoOp(ConvergedState {
                                    instance_name: dangling.instance_name,
                                })
                            }
                        },
                        Err(StorageError::SourceFileNotFound { .. }) => {
                            InstancePlanAction::Recreate(RecreateState {
                                reason: format!(
                                    "Primary overlay disk '{}' is missing on disk (forces replacement)",
                                    active_disk_path.display()
                                ),
                                desired: dangling.desired,
                            })
                        }
                        Err(storage_error) => return Err(LifecycleError::from(storage_error)),
                    },
                    None => {
                        let diff = DomainXmlDiffer::compare_domain_xmls(
                            &dangling.desired.concrete_xml,
                            &dangling.current_xml,
                        )?;
                        if diff.has_drift {
                            InstancePlanAction::UpdateDomainXml(XmlDriftedState {
                                instance_name: dangling.desired.instance_name,
                                concrete_xml: dangling.desired.concrete_xml,
                                diff_summary: diff.summary(),
                            })
                        } else {
                            InstancePlanAction::NoOp(ConvergedState {
                                instance_name: dangling.desired.instance_name,
                            })
                        }
                    }
                };
                (action, alerts)
            }
        };

        let prerequisite_build = action
            .required_golden_master_path()
            .and_then(|required_master| {
                match observe_base_image_in_store(self.storage, required_master) {
                    BaseImageStoreState::InStore(_) => None,
                    BaseImageStoreState::Absent(absent) => Some(absent.store_path),
                }
            })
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
                let iso_fetch_required = matches!(
                    observe_iso_artifact(&depot_iso_path),
                    IsoArtifactState::Absent(_)
                );

                Ok::<PrerequisiteImageBuildAction, LifecycleError>(PrerequisiteImageBuildAction {
                    image_tag: instance_configuration.image.clone(),
                    golden_master_path: required_master,
                    depot_iso_path,
                    iso_fetch_required,
                })
            })
            .transpose()?;

        Ok((prerequisite_build, action, dangling_snapshot_alerts))
    }
}
