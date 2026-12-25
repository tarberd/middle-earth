use std::path::{Path, PathBuf};

use crate::image::uup::is_non_empty_file;
use crate::storage::{QemuImgStorage, StorageError};

/// Stage 1 artifact absent from the depot ISO cache (`IsoAbsent -> IsoPresent`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsoAbsent {
    pub iso_path: PathBuf,
}

/// Stage 1 Windows installation ISO promoted and present in the depot ISO cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsoPresent {
    pub iso_path: PathBuf,
}

/// Canonical observed state of a Stage 1 Windows installation ISO in the depot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IsoArtifactState {
    Absent(IsoAbsent),
    Present(IsoPresent),
}

/// Authoritative observer for a Stage 1 Windows installation ISO in the depot.
pub fn observe_iso_artifact(iso_path: &Path) -> IsoArtifactState {
    if is_non_empty_file(iso_path) {
        IsoArtifactState::Present(IsoPresent {
            iso_path: iso_path.to_path_buf(),
        })
    } else {
        IsoArtifactState::Absent(IsoAbsent {
            iso_path: iso_path.to_path_buf(),
        })
    }
}

/// Stage 2 Base Image absent from the immutable depot store (`BaseAbsent -> BaseInStore`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseAbsent {
    pub store_path: PathBuf,
}

/// Stage 2 Base Image verified and present in the immutable depot store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseInStore {
    pub store_path: PathBuf,
}

/// Canonical observed state of a Stage 2 Base Image in the depot store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaseImageStoreState {
    Absent(BaseAbsent),
    InStore(BaseInStore),
}

/// Authoritative observer for a Stage 2 Base Image in the depot store.
pub fn observe_base_image_in_store(
    storage: &QemuImgStorage,
    store_path: &Path,
) -> BaseImageStoreState {
    if storage.inspect_image(store_path).is_ok() {
        BaseImageStoreState::InStore(BaseInStore {
            store_path: store_path.to_path_buf(),
        })
    } else {
        BaseImageStoreState::Absent(BaseAbsent {
            store_path: store_path.to_path_buf(),
        })
    }
}

/// Base Image cache entry absent from a libvirt storage pool (`PoolBaseAbsent -> PoolBaseCached`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolBaseAbsent {
    pub pool_cache_path: PathBuf,
}

/// Read-only Base Image cached inside a libvirt storage pool and ready to back CoW overlays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolBaseCached {
    pub pool_cache_path: PathBuf,
}

/// Canonical observed state of a Base Image cached in a libvirt storage pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PoolBaseCacheState {
    Absent(PoolBaseAbsent),
    Cached(PoolBaseCached),
}

/// Authoritative observer for a Base Image cached inside a libvirt storage pool.
pub fn observe_pool_base_cache(
    storage: &QemuImgStorage,
    pool_cache_path: &Path,
) -> PoolBaseCacheState {
    if storage.inspect_image(pool_cache_path).is_ok() {
        PoolBaseCacheState::Cached(PoolBaseCached {
            pool_cache_path: pool_cache_path.to_path_buf(),
        })
    } else {
        PoolBaseCacheState::Absent(PoolBaseAbsent {
            pool_cache_path: pool_cache_path.to_path_buf(),
        })
    }
}

impl BaseInStore {
    /// Transition: `(BaseInStore, PoolBaseAbsent) -> PoolBaseCached`.
    /// Copies the verified store Base Image into the target storage pool as read-only (`0444`).
    pub fn cache_in_pool(
        &self,
        storage: &QemuImgStorage,
        target: PoolBaseAbsent,
    ) -> Result<PoolBaseCached, StorageError> {
        tracing::info!(
            source = %self.store_path.display(),
            destination = %target.pool_cache_path.display(),
            "Caching base image into target storage pool"
        );
        storage.copy_base_image(&self.store_path, &target.pool_cache_path)?;
        Ok(PoolBaseCached {
            pool_cache_path: target.pool_cache_path,
        })
    }
}

/// Ensures `pool_cache_path` is in `PoolBaseCached` state by reusing an existing cache entry
/// or transitioning `(BaseInStore, PoolBaseAbsent) -> PoolBaseCached`.
pub fn ensure_pool_base_cached(
    storage: &QemuImgStorage,
    store_path: &Path,
    pool_cache_path: &Path,
) -> Result<PoolBaseCached, StorageError> {
    match observe_pool_base_cache(storage, pool_cache_path) {
        PoolBaseCacheState::Cached(cached) => Ok(cached),
        PoolBaseCacheState::Absent(absent) => {
            match observe_base_image_in_store(storage, store_path) {
                BaseImageStoreState::InStore(store_base) => {
                    store_base.cache_in_pool(storage, absent)
                }
                BaseImageStoreState::Absent(missing) => Err(StorageError::SourceFileNotFound {
                    path: missing.store_path,
                }),
            }
        }
    }
}
