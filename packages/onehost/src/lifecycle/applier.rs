use crate::config::model::OnehostManifest;
use crate::hypervisor::traits::{Hypervisor, HypervisorError};
use crate::image::builder::{ImageBuildOptions, ImageBuilder};
use crate::image::uup::UupIsoFetcher;
use crate::lifecycle::planner::{InstancePlanAction, OnehostPlan};
use crate::lifecycle::{LifecycleError, ensure_hypervisor_quiescent};
use crate::storage::{QemuImgStorage, StorageError};

/// Applier reconciling the execution plan against hypervisor and storage infrastructure.
pub struct DomainLifecycleApplier<'a, H: Hypervisor> {
    pub hypervisor: &'a H,
    pub storage: &'a QemuImgStorage,
    pub image_builder: ImageBuilder<'a>,
}

impl<'a, H: Hypervisor> DomainLifecycleApplier<'a, H> {
    /// Creates a new DomainLifecycleApplier configured with the internalized UUP ISO fetcher.
    pub fn new(hypervisor: &'a H, storage: &'a QemuImgStorage) -> Self {
        Self {
            hypervisor,
            storage,
            image_builder: ImageBuilder::new(storage).with_uup_fetcher(UupIsoFetcher::new(storage)),
        }
    }

    /// Functional builder: configures a custom `ImageBuilder` for prerequisite base image builds.
    pub fn with_image_builder(self, image_builder: ImageBuilder<'a>) -> Self {
        Self {
            image_builder,
            ..self
        }
    }

    /// Executes planned instance reconciliation actions after verifying hypervisor quiescence.
    /// Fails if prerequisite base image builds are required (call `apply_with_manifest` instead).
    pub fn apply(&self, plan: &OnehostPlan) -> Result<(), LifecycleError> {
        plan.prerequisite_image_builds
            .is_empty()
            .then_some(())
            .ok_or_else(|| LifecycleError::ConfigurationError {
                details: "Execution plan requires prerequisite base image builds; supply manifest via apply_with_manifest".to_string(),
            })?;

        ensure_hypervisor_quiescent(
            self.hypervisor,
            plan.actions
                .iter()
                .map(|action| action.instance_name().to_string()),
        )?;

        plan.actions
            .iter()
            .try_fold((), |(), action| self.apply_action(action))
    }

    /// Executes the full unified plan: quiescence verification, prerequisite base image builds
    /// (including missing UUP ISO fetches), and instance reconciliation actions.
    pub fn apply_with_manifest(
        &self,
        plan: &OnehostPlan,
        manifest: &OnehostManifest,
    ) -> Result<(), LifecycleError> {
        ensure_hypervisor_quiescent(
            self.hypervisor,
            manifest
                .instances
                .keys()
                .cloned()
                .chain(
                    plan.actions
                        .iter()
                        .map(|action| action.instance_name().to_string()),
                ),
        )?;

        plan.prerequisite_image_builds
            .iter()
            .try_fold((), |(), prerequisite| {
                self.image_builder
                    .build_image(manifest, &prerequisite.image_tag, &ImageBuildOptions::default())
                    .map(|_| ())
                    .map_err(LifecycleError::from)
            })?;

        plan.actions
            .iter()
            .try_fold((), |(), action| self.apply_action(action))
    }

    fn apply_action(&self, action: &InstancePlanAction) -> Result<(), LifecycleError> {
        match action {
            InstancePlanAction::Create {
                concrete_xml,
                target_pool,
                overlay_path,
                base_cache_path,
                golden_master_path,
                nvram_path,
                nvram_template_path,
                ..
            } => {
                // Ensure base image is cached in target pool
                self.storage
                    .inspect_image(base_cache_path)
                    .is_err()
                    .then(|| {
                        self.storage
                            .copy_base_image(golden_master_path, base_cache_path)
                    })
                    .transpose()?;

                // Create fresh CoW overlay
                self.storage
                    .create_cow_overlay(base_cache_path, overlay_path)?;

                // Initialize NVRAM from template
                self.storage
                    .initialize_nvram(nvram_template_path, nvram_path)?;

                // Define domain in Libvirt
                self.hypervisor.define_domain(concrete_xml)?;

                // Synchronize storage pool volume inventory
                self.hypervisor.pool_refresh(target_pool)?;
                Ok(())
            }

            InstancePlanAction::UpdateDomainXml { concrete_xml, .. } => {
                self.hypervisor.define_domain(concrete_xml)?;
                Ok(())
            }

            InstancePlanAction::Recreate {
                instance_name,
                concrete_xml,
                target_pool,
                overlay_path,
                base_cache_path,
                golden_master_path,
                nvram_path,
                nvram_template_path,
                ..
            } => {
                // Undefine domain and clean up NVRAM (idempotent if already not defined)
                match self.hypervisor.undefine_domain(instance_name, true) {
                    Ok(()) | Err(HypervisorError::DomainNotFound { .. }) => Ok(()),
                    Err(error) => Err(error),
                }?;

                // Unlink outdated overlay via storage manager
                match self.storage.delete_image(overlay_path) {
                    Ok(()) | Err(StorageError::SourceFileNotFound { .. }) => Ok(()),
                    Err(error) => Err(error),
                }?;

                // Cache new base image in storage pool
                self.storage
                    .inspect_image(base_cache_path)
                    .is_err()
                    .then(|| {
                        self.storage
                            .copy_base_image(golden_master_path, base_cache_path)
                    })
                    .transpose()?;

                // Create fresh CoW overlay backed by new base image
                self.storage
                    .create_cow_overlay(base_cache_path, overlay_path)?;

                // Re-initialize fresh NVRAM vars
                self.storage
                    .initialize_nvram(nvram_template_path, nvram_path)?;

                // Define updated domain in Libvirt
                self.hypervisor.define_domain(concrete_xml)?;

                // Synchronize storage pool
                self.hypervisor.pool_refresh(target_pool)?;
                Ok(())
            }

            InstancePlanAction::RelocateStoragePool {
                source_pool,
                target_pool,
                source_overlay_path,
                target_overlay_path,
                target_base_cache_path,
                golden_master_path,
                concrete_xml,
                ..
            } => {
                // Ensure golden master base image is cached in target pool
                self.storage
                    .inspect_image(target_base_cache_path)
                    .is_err()
                    .then(|| {
                        self.storage
                            .copy_base_image(golden_master_path, target_base_cache_path)
                    })
                    .transpose()?;

                // Safely move overlay disk across storage pools
                self.storage
                    .move_file_safely(source_overlay_path, target_overlay_path)?;

                // Fast metadata-only rebase pointing to target pool base image
                self.storage
                    .rebase_overlay(target_overlay_path, target_base_cache_path, true)?;

                // Define updated domain pointing to target pool
                self.hypervisor.define_domain(concrete_xml)?;

                // Refresh both storage pools
                self.hypervisor.pool_refresh(source_pool)?;
                self.hypervisor.pool_refresh(target_pool)?;
                Ok(())
            }

            InstancePlanAction::Delete {
                instance_name,
                target_pool,
                overlay_path,
            } => {
                match self.hypervisor.undefine_domain(instance_name, true) {
                    Ok(()) | Err(HypervisorError::DomainNotFound { .. }) => Ok(()),
                    Err(error) => Err(error),
                }?;

                overlay_path
                    .as_deref()
                    .map(|path| self.storage.delete_image(path))
                    .transpose()?;

                target_pool
                    .as_deref()
                    .map(|pool_name| self.hypervisor.pool_refresh(pool_name))
                    .transpose()?;
                Ok(())
            }

            InstancePlanAction::NoOp { .. } => Ok(()),
        }
    }
}
