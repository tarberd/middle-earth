use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use crate::domain::element::DomainXmlElement;
use crate::hypervisor::traits::{Hypervisor, HypervisorError};
use crate::image::artifact::ensure_pool_base_cached;
use crate::lifecycle::state::{
    AbsentState, CleanOverlayState, ConvergedState, DanglingSnapshotState, OrphanState,
    PoolDriftedState, RecreateState, RemovedState, XmlDriftedState,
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

        let cached_base = ensure_pool_base_cached(
            storage,
            &desired.golden_master_path,
            &desired.base_cache_path,
        )?;

        tracing::info!(
            overlay = %desired.overlay_path.display(),
            backing = %cached_base.pool_cache_path.display(),
            "Creating copy-on-write overlay"
        );
        storage.create_cow_overlay(&cached_base.pool_cache_path, &desired.overlay_path)?;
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
        let previous_overlay_path = self.previous_overlay_path;
        let previous_pool = self.previous_pool;
        let hypervisor = hv.inner();

        tracing::info!(
            instance = %desired.instance_name,
            pool = %desired.target_pool,
            base = %desired.golden_master_path.display(),
            "Recreating instance overlay and domain"
        );

        undefine_domain_idempotent(hypervisor, &desired.instance_name)?;
        if let Some(ref old_overlay) = previous_overlay_path {
            delete_image_idempotent(storage, old_overlay)?;
        }
        delete_image_idempotent(storage, &desired.overlay_path)?;

        let cached_base = ensure_pool_base_cached(
            storage,
            &desired.golden_master_path,
            &desired.base_cache_path,
        )?;

        storage.create_cow_overlay(&cached_base.pool_cache_path, &desired.overlay_path)?;
        storage.initialize_nvram(&desired.nvram_template_path, &desired.nvram_path)?;
        hypervisor.define_domain(&desired.concrete_xml)?;
        if let Some(ref old_pool) = previous_pool
            && old_pool != &desired.target_pool
        {
            hypervisor.pool_refresh(old_pool)?;
        }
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

        let cached_target_base = ensure_pool_base_cached(
            storage,
            &self.golden_master_path,
            &self.target_base_cache_path,
        )?;

        // Copy overlay to target pool first, rebase and redefine domain, and unlink source LAST (Invariant I-G4)
        storage.copy_overlay_image(&self.source_overlay_path, &self.target_overlay_path)?;

        let commit_result = storage
            .rebase_overlay(
                &self.target_overlay_path,
                &cached_target_base.pool_cache_path,
                true,
            )
            .map_err(LifecycleError::from)
            .and_then(|()| {
                hypervisor
                    .define_domain(&self.concrete_xml)
                    .map_err(LifecycleError::from)
            });

        commit_result.inspect_err(|_| {
            drop(storage.delete_image(&self.target_overlay_path));
        })?;

        storage.delete_image(&self.source_overlay_path)?;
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
        let overlays: Vec<&Path> = self.overlay_path.as_deref().into_iter().collect();
        let pools: BTreeSet<&str> = self.target_pool.as_deref().into_iter().collect();
        deprovision_shutoff_domain(hv.inner(), storage, &self.instance_name, &overlays, &pools)
    }
}

/// Shared idempotent domain undefine helper (cleans up NVRAM; succeeds if already undefined).
pub(crate) fn undefine_domain_idempotent<H: Hypervisor>(
    hypervisor: &H,
    domain_name: &str,
) -> Result<(), LifecycleError> {
    match hypervisor.undefine_domain(domain_name, true) {
        Ok(()) | Err(HypervisorError::DomainNotFound { .. }) => Ok(()),
        Err(error) => Err(LifecycleError::from(error)),
    }
}

/// Shared idempotent image unlink helper (succeeds if already absent).
pub(crate) fn delete_image_idempotent(
    storage: &QemuImgStorage,
    image_path: &Path,
) -> Result<(), LifecycleError> {
    match storage.delete_image(image_path) {
        Ok(()) | Err(StorageError::SourceFileNotFound { .. }) => Ok(()),
        Err(error) => Err(LifecycleError::from(error)),
    }
}

/// Canonical deprovisioning primitive shared by `OrphanState::delete` (`apply`) and `DomainLifecycleDestroyer::destroy`:
/// undefines a shutoff domain (with NVRAM cleanup), unlinks its overlay path(s), and refreshes affected pools.
pub(crate) fn deprovision_shutoff_domain<H: Hypervisor>(
    hypervisor: &H,
    storage: &QemuImgStorage,
    instance_name: &str,
    overlay_paths: &[&Path],
    pools_to_refresh: &BTreeSet<&str>,
) -> Result<RemovedState, LifecycleError> {
    tracing::info!(instance = %instance_name, "Deprovisioning instance");
    undefine_domain_idempotent(hypervisor, instance_name)?;

    overlay_paths
        .iter()
        .try_fold((), |(), path| delete_image_idempotent(storage, path))?;

    pools_to_refresh.iter().try_fold((), |(), pool_name| {
        hypervisor
            .pool_refresh(pool_name)
            .map_err(LifecycleError::from)
    })?;

    tracing::info!(instance = %instance_name, "Instance deprovisioned");
    Ok(RemovedState {
        instance_name: instance_name.to_string(),
    })
}

impl DanglingSnapshotState {
    /// Transition: `DanglingSnapshot (Shutoff) -> CleanOverlay`.
    ///
    /// Validates every dangling `.snap` image and its backing overlay before mutating anything,
    /// commits each `.snap` down into its backing file via `qemu-img commit`, rewrites `<source file>`
    /// in the domain XML back to the backing overlay, unlinks the `.snap` files, and refreshes
    /// affected storage pools.
    pub fn recover_offline<H: Hypervisor>(
        self,
        hv: &QuiescentHypervisor<'_, H>,
        storage: &QemuImgStorage,
    ) -> Result<CleanOverlayState, LifecycleError> {
        let hypervisor = hv.inner();

        // 1. Validate every snapshot and backing overlay before performing any mutation (Invariant I-G4)
        let validated_snapshots: Vec<(String, PathBuf, PathBuf)> = self
            .snapshots
            .iter()
            .map(|snapshot| {
                snapshot
                    .snapshot_path
                    .exists()
                    .then_some(())
                    .ok_or_else(|| LifecycleError::DanglingSnapshotRecoveryFailed {
                        instance_name: self.instance_name.clone(),
                        target_device: snapshot.target_device.clone(),
                        snapshot_path: snapshot.snapshot_path.clone(),
                        reason: "Snapshot file does not exist on disk".to_string(),
                    })?;

                storage
                    .check_image(&snapshot.snapshot_path)
                    .map_err(|err| LifecycleError::DanglingSnapshotRecoveryFailed {
                        instance_name: self.instance_name.clone(),
                        target_device: snapshot.target_device.clone(),
                        snapshot_path: snapshot.snapshot_path.clone(),
                        reason: format!("Snapshot failed integrity check: {err}"),
                    })?;

                let backing_file = match &snapshot.backing_file {
                    Some(path) => path.clone(),
                    None => storage
                        .inspect_image(&snapshot.snapshot_path)?
                        .backing_file
                        .ok_or_else(|| LifecycleError::DanglingSnapshotRecoveryFailed {
                            instance_name: self.instance_name.clone(),
                            target_device: snapshot.target_device.clone(),
                            snapshot_path: snapshot.snapshot_path.clone(),
                            reason: "Snapshot has no backing overlay recorded in QCOW2 header"
                                .to_string(),
                        })?,
                };

                backing_file.exists().then_some(()).ok_or_else(|| {
                    LifecycleError::DanglingSnapshotRecoveryFailed {
                        instance_name: self.instance_name.clone(),
                        target_device: snapshot.target_device.clone(),
                        snapshot_path: snapshot.snapshot_path.clone(),
                        reason: format!(
                            "Backing overlay '{}' does not exist on disk",
                            backing_file.display()
                        ),
                    }
                })?;

                Ok((
                    snapshot.target_device.clone(),
                    snapshot.snapshot_path.clone(),
                    backing_file,
                ))
            })
            .collect::<Result<Vec<_>, LifecycleError>>()?;

        let parsed_domain = DomainXmlElement::parse(&self.current_xml)?;

        // 2. Commit each snapshot down into its backing overlay
        validated_snapshots.iter().try_fold(
            (),
            |(), (target_device, snapshot_path, backing_file)| {
                tracing::info!(
                    instance = %self.instance_name,
                    device = %target_device,
                    snapshot = %snapshot_path.display(),
                    backing = %backing_file.display(),
                    "Committing dangling backup snapshot into backing overlay offline"
                );
                storage
                    .commit_snapshot(snapshot_path)
                    .map_err(LifecycleError::from)
            },
        )?;

        // 3. Rewrite domain XML disk sources back to backing overlays and define in libvirt
        let recovered_disk_paths: HashMap<String, PathBuf> = validated_snapshots
            .iter()
            .map(|(target_device, _, backing_file)| (target_device.clone(), backing_file.clone()))
            .collect();
        let rewritten_domain = rewrite_domain_disk_sources(parsed_domain, &recovered_disk_paths);
        hypervisor.define_domain(&rewritten_domain.to_xml_string(0))?;

        // 4. Unlink committed `.snap` files only after commit + define_domain succeed
        validated_snapshots
            .iter()
            .try_fold((), |(), (_, snapshot_path, _)| {
                storage
                    .delete_image(snapshot_path)
                    .map_err(LifecycleError::from)
            })?;

        // 5. Refresh affected storage pools
        let affected_directories: BTreeSet<&Path> = validated_snapshots
            .iter()
            .filter_map(|(_, snapshot_path, _)| snapshot_path.parent())
            .collect();
        affected_directories.into_iter().try_fold((), |(), dir| {
            if let Some(pool_name) = hypervisor.resolve_pool_name_by_path(dir)? {
                hypervisor.pool_refresh(&pool_name)?;
            }
            Ok::<(), LifecycleError>(())
        })?;

        tracing::info!(
            instance = %self.instance_name,
            "Recovered instance from dangling backup snapshot(s)"
        );
        Ok(CleanOverlayState {
            instance_name: self.instance_name,
        })
    }
}

fn rewrite_domain_disk_sources(
    parsed_domain: DomainXmlElement,
    recovered_disk_paths: &HashMap<String, PathBuf>,
) -> DomainXmlElement {
    parsed_domain.transform_children(|child| {
        if child.tag_name == "devices" {
            Some(child.transform_children(|device_child| {
                if device_child.tag_name == "disk"
                    && device_child.has_attribute_value("device", "disk")
                {
                    let target_override = device_child
                        .child_attribute("target", "dev")
                        .and_then(|target_dev| recovered_disk_paths.get(target_dev))
                        .map(|path| path.to_string_lossy().into_owned());

                    match target_override {
                        Some(new_source_path) => {
                            Some(device_child.transform_children(|disk_child| {
                                if disk_child.tag_name == "source" {
                                    Some(disk_child.with_attribute("file", &new_source_path))
                                } else {
                                    Some(disk_child)
                                }
                            }))
                        }
                        None => Some(device_child),
                    }
                } else {
                    Some(device_child)
                }
            }))
        } else {
            Some(child)
        }
    })
}
