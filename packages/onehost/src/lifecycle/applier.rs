use crate::config::model::OnehostManifest;
use crate::hypervisor::traits::Hypervisor;
use crate::image::builder::{ImageBuildOptions, ImageBuilder};
use crate::image::iso_builder::BaseIsoBuilder;
use crate::lifecycle::LifecycleError;
use crate::lifecycle::planner::{InstancePlanAction, OnehostPlan};
use crate::lifecycle::transitions::QuiescentHypervisor;
use crate::storage::QemuImgStorage;

/// Applier coordinating hypervisor quiescence, prerequisite image builds, and typed state transitions.
pub struct DomainLifecycleApplier<'a, H: Hypervisor> {
    pub hypervisor: &'a H,
    pub storage: &'a QemuImgStorage,
    pub image_builder: ImageBuilder<'a>,
}

impl<'a, H: Hypervisor> DomainLifecycleApplier<'a, H> {
    /// Creates a new DomainLifecycleApplier configured with the Stage 1 base ISO builder.
    pub fn new(hypervisor: &'a H, storage: &'a QemuImgStorage) -> Self {
        Self {
            hypervisor,
            storage,
            image_builder: ImageBuilder::new(storage)
                .with_base_iso_builder(BaseIsoBuilder::new(storage)),
        }
    }

    /// Functional builder: configures a custom `ImageBuilder` for prerequisite base image builds.
    pub fn with_image_builder(self, image_builder: ImageBuilder<'a>) -> Self {
        Self {
            image_builder,
            ..self
        }
    }

    /// Executes planned instance reconciliation transitions after acquiring a `QuiescentHypervisor` witness.
    /// Fails if prerequisite base image builds are required (call `apply_with_manifest` instead).
    pub fn apply(&self, plan: &OnehostPlan) -> Result<(), LifecycleError> {
        plan.prerequisite_image_builds
            .is_empty()
            .then_some(())
            .ok_or(LifecycleError::ManifestRequiredForPrerequisiteBuilds {
                count: plan.prerequisite_image_builds.len(),
            })?;

        let quiescent = QuiescentHypervisor::verify(
            self.hypervisor,
            plan.actions
                .iter()
                .map(|action| action.instance_name().to_string()),
        )?;

        plan.actions
            .iter()
            .try_fold((), |(), action| self.apply_action(action, &quiescent))
    }

    /// Executes the full unified plan: quiescence verification, prerequisite base image builds
    /// (including missing UUP ISO fetches), and typed instance state transitions.
    pub fn apply_with_manifest(
        &self,
        plan: &OnehostPlan,
        manifest: &OnehostManifest,
    ) -> Result<(), LifecycleError> {
        let quiescent = QuiescentHypervisor::verify(
            self.hypervisor,
            manifest.instances.keys().cloned().chain(
                plan.actions
                    .iter()
                    .map(|action| action.instance_name().to_string()),
            ),
        )?;

        plan.prerequisite_image_builds
            .iter()
            .try_fold((), |(), prerequisite| {
                tracing::info!(
                    tag = %prerequisite.image_tag,
                    destination = %prerequisite.golden_master_path.display(),
                    iso_fetch_required = prerequisite.iso_fetch_required,
                    "Building prerequisite base image"
                );
                self.image_builder
                    .build_image(
                        manifest,
                        &prerequisite.image_tag,
                        &ImageBuildOptions::default(),
                    )
                    .map(|_| ())
                    .map_err(LifecycleError::from)
            })?;

        plan.actions
            .iter()
            .try_fold((), |(), action| self.apply_action(action, &quiescent))
    }

    fn apply_action(
        &self,
        action: &InstancePlanAction,
        quiescent: &QuiescentHypervisor<'_, H>,
    ) -> Result<(), LifecycleError> {
        match action.clone() {
            InstancePlanAction::Create(state) => state.create(quiescent, self.storage).map(|_| ()),
            InstancePlanAction::UpdateDomainXml(state) => {
                state.update_domain_xml(quiescent).map(|_| ())
            }
            InstancePlanAction::Recreate(state) => {
                state.recreate(quiescent, self.storage).map(|_| ())
            }
            InstancePlanAction::RelocateStoragePool(state) => state
                .relocate_storage_pool(quiescent, self.storage)
                .map(|_| ()),
            InstancePlanAction::RecoverDanglingSnapshot(state) => {
                state.recover_offline(quiescent, self.storage).map(|_| ())
            }
            InstancePlanAction::Delete(state) => state.delete(quiescent, self.storage).map(|_| ()),
            InstancePlanAction::NoOp(_) => Ok(()),
        }
    }
}
