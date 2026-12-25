use crate::hypervisor::traits::{Hypervisor, HypervisorError};
use crate::lifecycle::state::{
    AbsentState, ConvergedState, OrphanState, PoolDriftedState, RecreateState, RemovedState,
    XmlDriftedState,
};
use crate::lifecycle::{LifecycleError, ensure_hypervisor_quiescent};
use crate::storage::{QemuImgStorage, StorageError};

/// Compile-time proof witness that every managed domain on the hypervisor is shut off (ADR-0007).
///
/// Because `hypervisor` is private, a `QuiescentHypervisor` can only be constructed by running
/// `QuiescentHypervisor::verify(...)`, guaranteeing that no mutating lifecycle transition can
/// execute without passing hypervisor quiescence validation.
pub struct QuiescentHypervisor<'a, H: Hypervisor> {
    hypervisor: &'a H,
}

impl<'a, H: Hypervisor> QuiescentHypervisor<'a, H> {
    /// Verifies that all declared and managed domains on `hypervisor` are shut off and returns
    /// a proof witness permitting lifecycle mutations.
    pub fn verify(
        hypervisor: &'a H,
        declared_instance_names: impl IntoIterator<Item = String>,
    ) -> Result<Self, LifecycleError> {
        ensure_hypervisor_quiescent(hypervisor, declared_instance_names)?;
        Ok(Self { hypervisor })
    }

    pub(crate) fn inner(&self) -> &'a H {
        self.hypervisor
    }
}

impl AbsentState {
    /// Transition: `Absent -> Converged`.
    /// Caches base image if missing, creates CoW overlay, initializes NVRAM, defines domain, and refreshes pool.
    pub fn create<H: Hypervisor>(
        self,
        hv: &QuiescentHypervisor<'_, H>,
        storage: &QemuImgStorage,
    ) -> Result<ConvergedState, LifecycleError> {
        let desired = self.desired;
        let hypervisor = hv.inner();

        tracing::info!(
            instance = %desired.instance_name,
            pool = %desired.target_pool,
            base = %desired.golden_master_path.display(),
            "Creating instance"
        );

        storage
            .inspect_image(&desired.base_cache_path)
            .is_err()
            .then(|| {
                tracing::info!(
                    source = %desired.golden_master_path.display(),
                    destination = %desired.base_cache_path.display(),
                    "Caching base image into target storage pool"
                );
                storage.copy_base_image(&desired.golden_master_path, &desired.base_cache_path)
            })
            .transpose()?;

        tracing::info!(
            overlay = %desired.overlay_path.display(),
            backing = %desired.base_cache_path.display(),
            "Creating copy-on-write overlay"
        );
        storage.create_cow_overlay(&desired.base_cache_path, &desired.overlay_path)?;
        storage.initialize_nvram(&desired.nvram_template_path, &desired.nvram_path)?;
        hypervisor.define_domain(&desired.concrete_xml)?;
        hypervisor.pool_refresh(&desired.target_pool)?;

        tracing::info!(instance = %desired.instance_name, "Instance created");
        Ok(ConvergedState {
            instance_name: desired.instance_name,
        })
    }
}

impl XmlDriftedState {
    /// Transition: `XmlDrifted -> Converged`.
    /// Redefines domain XML in-place without modifying storage.
    pub fn update_domain_xml<H: Hypervisor>(
        self,
        hv: &QuiescentHypervisor<'_, H>,
    ) -> Result<ConvergedState, LifecycleError> {
        tracing::info!(instance = %self.instance_name, "Updating domain XML");
        hv.inner().define_domain(&self.concrete_xml)?;
        Ok(ConvergedState {
            instance_name: self.instance_name,
        })
    }
}

impl RecreateState {
    /// Transition: `BaseImageDrifted | BrokenStorage -> Converged`.
    /// Undefines domain, deletes old overlay, ensures base cache, creates fresh overlay and NVRAM,
    /// defines domain, and refreshes pool.
    pub fn recreate<H: Hypervisor>(
        self,
        hv: &QuiescentHypervisor<'_, H>,
        storage: &QemuImgStorage,
    ) -> Result<ConvergedState, LifecycleError> {
        let desired = self.desired;
        let hypervisor = hv.inner();

        tracing::info!(
            instance = %desired.instance_name,
            pool = %desired.target_pool,
            base = %desired.golden_master_path.display(),
            "Recreating instance overlay and domain"
        );

        match hypervisor.undefine_domain(&desired.instance_name, true) {
            Ok(()) | Err(HypervisorError::DomainNotFound { .. }) => Ok(()),
            Err(error) => Err(error),
        }?;

        match storage.delete_image(&desired.overlay_path) {
            Ok(()) | Err(StorageError::SourceFileNotFound { .. }) => Ok(()),
            Err(error) => Err(error),
        }?;

        storage
            .inspect_image(&desired.base_cache_path)
            .is_err()
            .then(|| storage.copy_base_image(&desired.golden_master_path, &desired.base_cache_path))
            .transpose()?;

        storage.create_cow_overlay(&desired.base_cache_path, &desired.overlay_path)?;
        storage.initialize_nvram(&desired.nvram_template_path, &desired.nvram_path)?;
        hypervisor.define_domain(&desired.concrete_xml)?;
        hypervisor.pool_refresh(&desired.target_pool)?;

        tracing::info!(instance = %desired.instance_name, "Instance recreated");
        Ok(ConvergedState {
            instance_name: desired.instance_name,
        })
    }
}

impl PoolDriftedState {
    /// Transition: `PoolDrifted -> Converged`.
    /// Ensures base image in target pool, moves overlay safely, rebases metadata to target pool base,
    /// defines domain XML, and refreshes both source and target pools.
    pub fn relocate_storage_pool<H: Hypervisor>(
        self,
        hv: &QuiescentHypervisor<'_, H>,
        storage: &QemuImgStorage,
    ) -> Result<ConvergedState, LifecycleError> {
        let hypervisor = hv.inner();

        tracing::info!(
            instance = %self.instance_name,
            from = %self.source_pool,
            to = %self.target_pool,
            "Relocating instance storage pool"
        );

        storage
            .inspect_image(&self.target_base_cache_path)
            .is_err()
            .then(|| {
                storage.copy_base_image(&self.golden_master_path, &self.target_base_cache_path)
            })
            .transpose()?;

        storage.move_file_safely(&self.source_overlay_path, &self.target_overlay_path)?;
        storage.rebase_overlay(
            &self.target_overlay_path,
            &self.target_base_cache_path,
            true,
        )?;
        hypervisor.define_domain(&self.concrete_xml)?;
        hypervisor.pool_refresh(&self.source_pool)?;
        hypervisor.pool_refresh(&self.target_pool)?;

        Ok(ConvergedState {
            instance_name: self.instance_name,
        })
    }
}

impl OrphanState {
    /// Transition: `Orphan -> Removed`.
    /// Undefines domain (cleaning NVRAM), unlinks overlay if known, and refreshes pool if known.
    pub fn delete<H: Hypervisor>(
        self,
        hv: &QuiescentHypervisor<'_, H>,
        storage: &QemuImgStorage,
    ) -> Result<RemovedState, LifecycleError> {
        let hypervisor = hv.inner();

        tracing::info!(instance = %self.instance_name, "Purging orphan instance");
        match hypervisor.undefine_domain(&self.instance_name, true) {
            Ok(()) | Err(HypervisorError::DomainNotFound { .. }) => Ok(()),
            Err(error) => Err(error),
        }?;

        self.overlay_path
            .as_deref()
            .map(|path| storage.delete_image(path))
            .transpose()?;

        self.target_pool
            .as_deref()
            .map(|pool_name| hypervisor.pool_refresh(pool_name))
            .transpose()?;

        tracing::info!(instance = %self.instance_name, "Orphan instance purged");
        Ok(RemovedState {
            instance_name: self.instance_name,
        })
    }
}
