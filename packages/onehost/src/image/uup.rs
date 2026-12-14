use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;

use thiserror::Error;

use crate::image::tag::{ContentAddressedImageResolver, ImageTagSpecification};
use crate::storage::{QemuImgStorage, StorageError};

/// Outcome of ensuring a canonical Release Tuple Windows installation ISO exists in the depot cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UupFetchOutcome {
    AlreadyExists { iso_path: PathBuf },
    Fetched { iso_path: PathBuf },
}

/// Enumerates errors that can occur while fetching and converting a Microsoft UUP release into an ISO.
#[derive(Debug, Error)]
pub enum UupFetchError {
    #[error("Failed to download UUP dump package from '{url}' (exit code {exit_code:?}): {stderr}")]
    DownloadFailed {
        url: String,
        exit_code: Option<i32>,
        stderr: String,
    },

    #[error("Failed to unpack UUP dump converter archive (exit code {exit_code:?}): {stderr}")]
    UnpackFailed {
        exit_code: Option<i32>,
        stderr: String,
    },

    #[error("UUP dump archive unpacked into '{scratch_dir}' did not contain uup_download_linux.sh")]
    MissingConverterScript { scratch_dir: PathBuf },

    #[error("Failed to construct toolchain PATH including '{directory}': {details}")]
    InvalidToolchainPath { directory: PathBuf, details: String },

    #[error("UUP download and ISO conversion failed (exit code {exit_code:?}): {stderr}")]
    ConversionFailed {
        exit_code: Option<i32>,
        stderr: String,
    },

    #[error("UUP converter succeeded in '{scratch_dir}' but no non-empty ISO file was produced")]
    GeneratedIsoNotFound { scratch_dir: PathBuf },

    #[error("Generated ISO at '{path}' failed ISO 9660/UDF signature verification: {details}")]
    InvalidIsoArchive { path: PathBuf, details: String },

    #[error("Storage error during UUP ISO promotion: {0}")]
    StorageError(#[from] StorageError),

    #[error("I/O error during UUP ISO fetch: {0}")]
    IoError(#[from] io::Error),
}

/// Returns `true` when `path` exists as a regular non-empty file.
pub fn is_non_empty_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.len() > 0)
        .unwrap_or(false)
}

/// Pure URL constructor for retrieving a UUP dump Linux converter package for a Release Tuple.
pub fn build_uup_download_url(image_tag: &ImageTagSpecification) -> String {
    format!(
        "https://uupdump.net/get.php?id={}&pack={}&edition={}",
        image_tag.uup_id, image_tag.language, image_tag.edition
    )
}

/// Verifies that a file contains a valid ISO 9660 (`CD001`) or UDF (`BEA01`) volume descriptor
/// signature at byte offset `0x8001` (sector 16 + 1).
pub fn verify_iso_signature(iso_path: &Path) -> Result<(), UupFetchError> {
    const ISO_DESCRIPTOR_MAGIC_OFFSET: u64 = 0x8001;
    let mut file = File::open(iso_path)?;
    file.seek(SeekFrom::Start(ISO_DESCRIPTOR_MAGIC_OFFSET))
        .map_err(|io_error| UupFetchError::InvalidIsoArchive {
            path: iso_path.to_path_buf(),
            details: format!("ISO shorter than primary volume descriptor header: {io_error}"),
        })?;

    let mut signature = [0u8; 5];
    file.read_exact(&mut signature)
        .map_err(|io_error| UupFetchError::InvalidIsoArchive {
            path: iso_path.to_path_buf(),
            details: format!("Failed to read ISO 9660/UDF volume descriptor signature: {io_error}"),
        })?;

    let is_valid_signature = &signature == b"CD001" || &signature == b"BEA01";
    is_valid_signature
        .then_some(())
        .ok_or_else(|| UupFetchError::InvalidIsoArchive {
            path: iso_path.to_path_buf(),
            details: format!(
                "Expected 'CD001' (ISO 9660) or 'BEA01' (UDF) at 0x8001, found {:?}",
                String::from_utf8_lossy(&signature)
            ),
        })
}

/// Internalized UUP dump fetcher and ISO converter orchestrating `curl`, `unzip`, `aria2`, `wimlib`, and `cabextract`.
#[derive(Debug, Clone)]
pub struct UupIsoFetcher<'a> {
    pub storage: &'a QemuImgStorage,
    pub curl_binary_path: PathBuf,
    pub unzip_binary_path: PathBuf,
    pub bash_binary_path: PathBuf,
    pub toolchain_bin_dir: Option<PathBuf>,
    pub scratch_parent_dir: Option<PathBuf>,
}

impl<'a> UupIsoFetcher<'a> {
    /// Creates a new `UupIsoFetcher` using default system/Nix-wrapped toolchain binaries on `PATH`.
    pub fn new(storage: &'a QemuImgStorage) -> Self {
        Self {
            storage,
            curl_binary_path: PathBuf::from("curl"),
            unzip_binary_path: PathBuf::from("unzip"),
            bash_binary_path: PathBuf::from("bash"),
            toolchain_bin_dir: None,
            scratch_parent_dir: None,
        }
    }

    /// Functional builder: configures a custom `curl` binary path.
    pub fn with_curl_binary(self, binary: impl Into<PathBuf>) -> Self {
        Self {
            curl_binary_path: binary.into(),
            ..self
        }
    }

    /// Functional builder: configures a custom `unzip` binary path.
    pub fn with_unzip_binary(self, binary: impl Into<PathBuf>) -> Self {
        Self {
            unzip_binary_path: binary.into(),
            ..self
        }
    }

    /// Functional builder: configures a custom `bash` binary path.
    pub fn with_bash_binary(self, binary: impl Into<PathBuf>) -> Self {
        Self {
            bash_binary_path: binary.into(),
            ..self
        }
    }

    /// Functional builder: prepends a directory to `PATH` when invoking the UUP converter script.
    pub fn with_toolchain_bin_dir(self, directory: impl Into<PathBuf>) -> Self {
        Self {
            toolchain_bin_dir: Some(directory.into()),
            ..self
        }
    }

    /// Functional builder: configures the parent directory for isolated temporary scratch workspaces.
    pub fn with_scratch_parent_dir(self, directory: impl Into<PathBuf>) -> Self {
        Self {
            scratch_parent_dir: Some(directory.into()),
            ..self
        }
    }

    /// Ensures `<depot_iso_dir>/<uup_id>-<edition>-<language>.iso` exists, fetching and converting
    /// official Microsoft UUP packages into a verified, atomically staged ISO when missing.
    pub fn ensure_iso(
        &self,
        depot_iso_dir: &Path,
        image_tag: &ImageTagSpecification,
    ) -> Result<UupFetchOutcome, UupFetchError> {
        let final_iso_path =
            ContentAddressedImageResolver::resolve_depot_iso_path(depot_iso_dir, image_tag);

        if is_non_empty_file(&final_iso_path) {
            Ok(UupFetchOutcome::AlreadyExists {
                iso_path: final_iso_path,
            })
        } else {
            self.fetch_and_promote_iso(depot_iso_dir, image_tag, final_iso_path)
        }
    }

    fn fetch_and_promote_iso(
        &self,
        depot_iso_dir: &Path,
        image_tag: &ImageTagSpecification,
        final_iso_path: PathBuf,
    ) -> Result<UupFetchOutcome, UupFetchError> {
        let scratch_workspace = match self.scratch_parent_dir {
            Some(ref parent_dir) => {
                fs::create_dir_all(parent_dir)?;
                tempfile::Builder::new()
                    .prefix("onehost-uup-")
                    .tempdir_in(parent_dir)?
            }
            None => tempfile::Builder::new().prefix("onehost-uup-").tempdir()?,
        };
        let scratch_path = scratch_workspace.path();
        let uup_zip_path = scratch_path.join("uup.zip");
        let download_url = build_uup_download_url(image_tag);

        // 1. Download UUP dump converter package via HTTP POST (required by uupdump.net/get.php)
        let curl_output = Command::new(&self.curl_binary_path)
            .args([
                "-sSfL",
                "-X",
                "POST",
                "-d",
                "autodl=2&updates=1&cleanup=1&netfx=1&esd=0",
                &download_url,
                "-o",
            ])
            .arg(&uup_zip_path)
            .output()?;

        (curl_output.status.success())
            .then_some(())
            .ok_or_else(|| UupFetchError::DownloadFailed {
                url: download_url,
                exit_code: curl_output.status.code(),
                stderr: String::from_utf8_lossy(&curl_output.stderr).to_string(),
            })?;

        // 2. Unpack converter archive into isolated scratch workspace
        let unzip_output = Command::new(&self.unzip_binary_path)
            .args(["-q", "-o"])
            .arg(&uup_zip_path)
            .arg("-d")
            .arg(scratch_path)
            .output()?;

        (unzip_output.status.success())
            .then_some(())
            .ok_or_else(|| UupFetchError::UnpackFailed {
                exit_code: unzip_output.status.code(),
                stderr: String::from_utf8_lossy(&unzip_output.stderr).to_string(),
            })?;

        // 3. Execute converter script (aria2c + cabextract + wimlib-imagex + ISO mastering)
        let converter_script_path = scratch_path.join("uup_download_linux.sh");
        converter_script_path
            .is_file()
            .then_some(())
            .ok_or_else(|| UupFetchError::MissingConverterScript {
                scratch_dir: scratch_path.to_path_buf(),
            })?;

        let mut converter_command = Command::new(&self.bash_binary_path);
        converter_command
            .arg(&converter_script_path)
            .current_dir(scratch_path);
        if let Some(ref extra_bin_dir) = self.toolchain_bin_dir {
            let effective_path = build_prepended_path(extra_bin_dir)?;
            converter_command.env("PATH", effective_path);
        }

        let conversion_output = converter_command.output()?;

        (conversion_output.status.success())
            .then_some(())
            .ok_or_else(|| UupFetchError::ConversionFailed {
                exit_code: conversion_output.status.code(),
                stderr: String::from_utf8_lossy(&conversion_output.stderr).to_string(),
            })?;

        // 4. Locate and verify generated ISO inside scratch workspace
        let generated_iso_path = find_generated_iso(scratch_path, 2)?.ok_or_else(|| {
            UupFetchError::GeneratedIsoNotFound {
                scratch_dir: scratch_path.to_path_buf(),
            }
        })?;
        verify_iso_signature(&generated_iso_path)?;

        // 5. Atomic .tmp staging and promotion into depot_iso_dir
        fs::create_dir_all(depot_iso_dir)?;
        let iso_filename = ContentAddressedImageResolver::resolve_iso_filename(image_tag);
        let staging_tmp_path = depot_iso_dir.join(format!("{iso_filename}.tmp"));

        let promotion_result = (|| -> Result<(), UupFetchError> {
            self.storage
                .move_file_safely(&generated_iso_path, &staging_tmp_path)?;
            verify_iso_signature(&staging_tmp_path)?;
            self.storage
                .move_file_safely(&staging_tmp_path, &final_iso_path)?;
            Ok(())
        })();

        promotion_result.inspect_err(|_| {
            drop(self.storage.delete_image(&staging_tmp_path));
        })?;

        Ok(UupFetchOutcome::Fetched {
            iso_path: final_iso_path,
        })
    }
}

fn build_prepended_path(extra_bin_dir: &Path) -> Result<OsString, UupFetchError> {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let paths: Vec<PathBuf> = std::iter::once(extra_bin_dir.to_path_buf())
        .chain(std::env::split_paths(&existing))
        .collect();
    std::env::join_paths(paths).map_err(|join_error| UupFetchError::InvalidToolchainPath {
        directory: extra_bin_dir.to_path_buf(),
        details: join_error.to_string(),
    })
}

fn find_generated_iso(directory: &Path, max_depth: usize) -> io::Result<Option<PathBuf>> {
    if max_depth == 0 {
        Ok(None)
    } else {
        let entries: Vec<PathBuf> = fs::read_dir(directory)?
            .map(|entry| entry.map(|item| item.path()))
            .collect::<io::Result<Vec<PathBuf>>>()?;

        let direct_iso = entries.iter().find(|path| {
            is_non_empty_file(path)
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("iso"))
        });

        match direct_iso {
            Some(found) => Ok(Some(found.clone())),
            None => entries
                .iter()
                .filter(|path| path.is_dir())
                .try_fold(None, |found, subdirectory| match found {
                    Some(existing) => Ok(Some(existing)),
                    None => find_generated_iso(subdirectory, max_depth - 1),
                }),
        }
    }
}
