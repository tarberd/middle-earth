use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::xdg::XdgBaseDirectories;

/// Default host-global advisory lock path shared across root services and libvirtd operators.
pub const DEFAULT_HOST_LOCK_PATH: &str = "/run/lock/onehost/onehost.lock";

/// Environment variable overriding the host-global lock file path (must be absolute).
pub const LOCK_PATH_ENV_VAR: &str = "ONEHOST_LOCK_PATH";

/// Enumerates errors that can occur when acquiring the exclusive host process lock.
#[derive(Debug, Error)]
pub enum ProcessLockError {
    #[error(
        "Environment variable '{LOCK_PATH_ENV_VAR}' must be an absolute path, but got relative path: {provided_path}"
    )]
    RelativeLockPath { provided_path: PathBuf },

    #[error("Failed to create process lock parent directory '{path}': {source}")]
    DirectoryCreationFailed { path: PathBuf, source: io::Error },

    #[error("Failed to open process lock file '{path}': {source}")]
    OpenFailed { path: PathBuf, source: io::Error },

    #[error(
        "Another onehost process already holds the exclusive lock at '{path}'. Wait for the active operation to complete before retrying."
    )]
    AlreadyLocked { path: PathBuf },

    #[error("Failed to acquire exclusive advisory lock on '{path}': {source}")]
    LockOperationFailed { path: PathBuf, source: io::Error },
}

/// Exclusive advisory host process lock guard released automatically when dropped.
#[derive(Debug)]
pub struct ProcessLockGuard {
    pub lock_path: PathBuf,
    lock_file: File,
}

impl ProcessLockGuard {
    /// Resolves the effective host-global lock path (`$ONEHOST_LOCK_PATH` if set, otherwise
    /// `/run/lock/onehost/onehost.lock`) without touching the filesystem.
    pub fn resolve_lock_path(
        xdg_directories: &XdgBaseDirectories,
    ) -> Result<PathBuf, ProcessLockError> {
        match xdg_directories.lookup_variable(LOCK_PATH_ENV_VAR) {
            Some(raw_path) => {
                let candidate = PathBuf::from(raw_path);
                if candidate.is_absolute() {
                    Ok(candidate)
                } else {
                    Err(ProcessLockError::RelativeLockPath {
                        provided_path: candidate,
                    })
                }
            }
            None => Ok(PathBuf::from(DEFAULT_HOST_LOCK_PATH)),
        }
    }

    /// Resolves `$ONEHOST_LOCK_PATH` (or defaults to `/run/lock/onehost/onehost.lock`)
    /// and acquires an exclusive non-blocking advisory lock.
    pub fn acquire_from_environment(
        xdg_directories: &XdgBaseDirectories,
    ) -> Result<Self, ProcessLockError> {
        let lock_path = Self::resolve_lock_path(xdg_directories)?;
        Self::acquire_at(&lock_path)
    }

    /// Acquires an exclusive non-blocking advisory lock (`flock`) at the given path.
    pub fn acquire_at(lock_path: &Path) -> Result<Self, ProcessLockError> {
        if let Some(parent_directory) = lock_path.parent() {
            fs::create_dir_all(parent_directory).map_err(|source| {
                ProcessLockError::DirectoryCreationFailed {
                    path: parent_directory.to_path_buf(),
                    source,
                }
            })?;
        }

        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(lock_path)
            .map_err(|source| ProcessLockError::OpenFailed {
                path: lock_path.to_path_buf(),
                source,
            })?;

        match lock_file.try_lock() {
            Ok(()) => Ok(Self {
                lock_path: lock_path.to_path_buf(),
                lock_file,
            }),
            Err(TryLockError::WouldBlock) => Err(ProcessLockError::AlreadyLocked {
                path: lock_path.to_path_buf(),
            }),
            Err(TryLockError::Error(source)) => Err(ProcessLockError::LockOperationFailed {
                path: lock_path.to_path_buf(),
                source,
            }),
        }
    }
}

impl Drop for ProcessLockGuard {
    fn drop(&mut self) {
        drop(self.lock_file.unlock());
    }
}
