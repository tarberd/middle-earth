use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use thiserror::Error;

use crate::image::qemu::{QemuRunnerError, run_streaming_command};
use crate::image::tag::IsoTagSpecification;
use crate::storage::{QemuImgStorage, StorageError};
use crate::xdg::{XdgBaseDirectories, XdgDirectoryResolutionError};

/// Parsed single download entry from a UUP dump `aria2` manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aria2ManifestEntry {
    pub output_filename: String,
    pub sha1: Option<String>,
    pub raw_block: String,
}

/// Summary of materialized UUP release packages ready for ISO assembly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UupMaterializedRelease {
    pub entries: Vec<Aria2ManifestEntry>,
    pub cached_hits: usize,
    pub downloaded_count: usize,
}

/// Enumerates errors that can occur while fetching and caching raw Microsoft UUP packages.
#[derive(Debug, Error)]
pub enum UupPackageFetchError {
    #[error("Failed to resolve XDG cache directory for UUP blob cache: {0}")]
    CacheDirectoryResolutionError(#[from] XdgDirectoryResolutionError),

    #[error("Failed to fetch UUP aria2 manifest from '{url}' (exit code {exit_code:?}): {stderr}")]
    ManifestFetchFailed {
        url: String,
        exit_code: Option<i32>,
        stderr: String,
    },

    #[error("UUP dump reported an upstream error for '{url}': {reason}")]
    UpstreamUupError { url: String, reason: String },

    #[error("UUP aria2 manifest from '{url}' was empty")]
    EmptyAria2Manifest { url: String },

    #[error("Malformed entry in UUP aria2 manifest: {details}")]
    InvalidAria2ManifestEntry { details: String },

    #[error("Unsafe output filename in UUP aria2 manifest: '{filename}'")]
    InvalidAria2OutputFilename { filename: String },

    #[error("UUP package download via aria2c failed (exit code {exit_code:?}): {stderr}")]
    Aria2DownloadFailed {
        exit_code: Option<i32>,
        stderr: String,
    },

    #[error("Stream error while executing UUP download subprocess: {0}")]
    StreamError(#[from] QemuRunnerError),

    #[error("Storage error during UUP blob promotion: {0}")]
    StorageError(#[from] StorageError),

    #[error("I/O error during UUP package fetch: {0}")]
    IoError(#[from] io::Error),
}

/// Returns `true` when `path` exists as a regular non-empty file.
pub fn is_non_empty_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.len() > 0)
        .unwrap_or(false)
}

/// Pure URL constructor for retrieving a UUP dump `aria2` download manifest for a Stage 1 ISO tag.
pub fn build_uup_aria2_script_url(iso_tag: &IsoTagSpecification) -> String {
    format!(
        "https://uupdump.net/get.php?id={}&pack={}&edition={}&aria2=2",
        iso_tag.uup_id, iso_tag.language, iso_tag.edition
    )
}

/// Pure parser inspecting a downloaded `aria2` manifest for `#UUPDUMP_ERROR:` directives.
pub fn detect_uupdump_error(aria2_manifest: &str) -> Option<String> {
    aria2_manifest.lines().find_map(|line| {
        line.trim()
            .strip_prefix("#UUPDUMP_ERROR:")
            .map(|reason| reason.trim().to_string())
            .filter(|reason| !reason.is_empty())
    })
}

/// Pure validation ensuring an `aria2` `out=` filename is a single normal path component with no traversal.
fn validate_safe_output_filename(filename: &str) -> Result<(), UupPackageFetchError> {
    let has_path_separator = filename.contains('/') || filename.contains('\\');
    let components: Vec<Component<'_>> = Path::new(filename).components().collect();
    let is_single_normal = !filename.is_empty()
        && !has_path_separator
        && matches!(components.as_slice(), [Component::Normal(_)]);

    is_single_normal
        .then_some(())
        .ok_or_else(|| UupPackageFetchError::InvalidAria2OutputFilename {
            filename: filename.to_string(),
        })
}

/// Pure parser extracting a normalized lowercase 40-hex SHA-1 digest from an `aria2` `checksum=` line.
fn parse_sha1_checksum_line(trimmed_line: &str) -> Option<String> {
    const SHA1_PREFIX: &str = "checksum=sha-1=";
    let (prefix, digest) = trimmed_line.split_at_checked(SHA1_PREFIX.len())?;
    (prefix.eq_ignore_ascii_case(SHA1_PREFIX)
        && digest.len() == 40
        && digest
            .chars()
            .all(|character| character.is_ascii_hexdigit()))
    .then(|| digest.to_ascii_lowercase())
}

/// Pure parser splitting an `aria2` download manifest into validated, structured entries.
pub fn parse_aria2_manifest_entries(
    aria2_manifest: &str,
) -> Result<Vec<Aria2ManifestEntry>, UupPackageFetchError> {
    let grouped_blocks: Vec<Vec<&str>> =
        aria2_manifest
            .lines()
            .fold(Vec::new(), |mut blocks, raw_line| {
                let trimmed = raw_line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    blocks
                } else {
                    let is_indented = raw_line.starts_with(' ') || raw_line.starts_with('\t');
                    if is_indented {
                        if let Some(current_block) = blocks.last_mut() {
                            current_block.push(raw_line);
                        } else {
                            blocks.push(vec![raw_line]);
                        }
                    } else {
                        blocks.push(vec![raw_line]);
                    }
                    blocks
                }
            });

    grouped_blocks
        .into_iter()
        .map(|block_lines| {
            let output_filename = block_lines
                .iter()
                .find_map(|line| line.trim().strip_prefix("out="))
                .map(str::trim)
                .ok_or_else(|| UupPackageFetchError::InvalidAria2ManifestEntry {
                    details: format!(
                        "Entry missing 'out=' directive: {}",
                        block_lines.first().copied().unwrap_or("<empty>")
                    ),
                })?;

            validate_safe_output_filename(output_filename)?;

            let sha1 = block_lines
                .iter()
                .find_map(|line| parse_sha1_checksum_line(line.trim()));

            Ok(Aria2ManifestEntry {
                output_filename: output_filename.to_string(),
                sha1,
                raw_block: block_lines.join("\n"),
            })
        })
        .collect()
}

/// Pure rewriter replacing the `out=` directive inside a single `aria2` manifest entry block.
pub fn rewrite_aria2_block_output_filename(raw_block: &str, new_output_filename: &str) -> String {
    raw_block
        .lines()
        .map(|line| {
            if line.trim_start().starts_with("out=") {
                format!("  out={new_output_filename}")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<String>>()
        .join("\n")
}

/// Pure UUP package acquisition and content-addressed SHA-1 blob cache manager under
/// `$XDG_CACHE_HOME/onehost/uup/sha1`. Contains zero QEMU, ISO mastering, or depot knowledge.
#[derive(Debug, Clone)]
pub struct UupPackageFetcher<'a> {
    pub storage: &'a QemuImgStorage,
    pub curl_binary_path: PathBuf,
    pub aria2c_binary_path: PathBuf,
    pub uup_cache_dir: Option<PathBuf>,
    pub xdg_directories: Option<&'a XdgBaseDirectories>,
    pub staging_parent_dir: Option<PathBuf>,
}

impl<'a> UupPackageFetcher<'a> {
    /// Creates a new `UupPackageFetcher` using default Nix-wrapped `curl` and `aria2c` on `PATH`.
    pub fn new(storage: &'a QemuImgStorage) -> Self {
        Self {
            storage,
            curl_binary_path: PathBuf::from("curl"),
            aria2c_binary_path: PathBuf::from("aria2c"),
            uup_cache_dir: None,
            xdg_directories: None,
            staging_parent_dir: None,
        }
    }

    /// Functional builder: configures a custom `curl` binary path.
    pub fn with_curl_binary(self, binary: impl Into<PathBuf>) -> Self {
        Self {
            curl_binary_path: binary.into(),
            ..self
        }
    }

    /// Functional builder: configures a custom `aria2c` binary path.
    pub fn with_aria2c_binary(self, binary: impl Into<PathBuf>) -> Self {
        Self {
            aria2c_binary_path: binary.into(),
            ..self
        }
    }

    /// Functional builder: overrides the UUP blob cache root (defaults to `$XDG_CACHE_HOME/onehost/uup`).
    pub fn with_cache_dir(self, directory: impl Into<PathBuf>) -> Self {
        Self {
            uup_cache_dir: Some(directory.into()),
            ..self
        }
    }

    /// Functional builder: injects an `XdgBaseDirectories` resolver evaluated lazily when fetching UUP packages.
    pub fn with_xdg_directories(self, xdg_directories: &'a XdgBaseDirectories) -> Self {
        Self {
            xdg_directories: Some(xdg_directories),
            ..self
        }
    }

    /// Functional builder: overrides the parent directory for ephemeral `aria2c` staging workspaces.
    pub fn with_staging_parent_dir(self, directory: impl Into<PathBuf>) -> Self {
        Self {
            staging_parent_dir: Some(directory.into()),
            ..self
        }
    }

    /// Fetches all UUP packages for `iso_tag` (reusing verified SHA-1 blobs from
    /// `$XDG_CACHE_HOME/onehost/uup/sha1`), materializing a hermetic set of files inside `target_uups_dir`
    /// via zero-copy hardlinks (with cross-device copy fallback).
    pub fn materialize_packages<W: Write + Send>(
        &self,
        iso_tag: &IsoTagSpecification,
        target_uups_dir: &Path,
        progress_sink: &mut W,
    ) -> Result<UupMaterializedRelease, UupPackageFetchError> {
        let sha1_cache_dir = self.resolve_sha1_cache_dir()?;
        fs::create_dir_all(&sha1_cache_dir)?;
        fs::create_dir_all(target_uups_dir)?;

        let staging_workspace = match self.staging_parent_dir {
            Some(ref parent_dir) => {
                fs::create_dir_all(parent_dir)?;
                tempfile::Builder::new()
                    .prefix("onehost-uup-staging-")
                    .tempdir_in(parent_dir)?
            }
            None => tempfile::Builder::new()
                .prefix("onehost-uup-staging-")
                .tempdir()?,
        };
        let staging_root = staging_workspace.path();
        let staging_blobs_dir = staging_root.join("blobs");
        fs::create_dir_all(&staging_blobs_dir)?;

        let aria2_script_path = staging_root.join("aria2_script.txt");
        let aria2_url = build_uup_aria2_script_url(iso_tag);

        // 1. Fetch UUP aria2 download manifest via curl
        tracing::info!(
            tag = %iso_tag,
            url = %aria2_url,
            "Fetching UUP aria2 package manifest"
        );
        let curl_output = Command::new(&self.curl_binary_path)
            .args(["-sSfL", &aria2_url, "-o"])
            .arg(&aria2_script_path)
            .output()?;

        (curl_output.status.success())
            .then_some(())
            .ok_or_else(|| UupPackageFetchError::ManifestFetchFailed {
                url: aria2_url.clone(),
                exit_code: curl_output.status.code(),
                stderr: String::from_utf8_lossy(&curl_output.stderr).to_string(),
            })?;

        let aria2_manifest_contents = fs::read_to_string(&aria2_script_path)?;
        detect_uupdump_error(&aria2_manifest_contents).map_or(Ok(()), |reason| {
            Err(UupPackageFetchError::UpstreamUupError {
                url: aria2_url.clone(),
                reason,
            })
        })?;

        let entries = parse_aria2_manifest_entries(&aria2_manifest_contents)?;
        (!entries.is_empty())
            .then_some(())
            .ok_or(UupPackageFetchError::EmptyAria2Manifest { url: aria2_url })?;

        // 2. Partition entries against content-addressed SHA-1 blob cache
        let (cached_hits, hashed_pending_blocks, unhashed_pending_blocks) = entries.iter().fold(
            (
                0usize,
                BTreeMap::<String, String>::new(),
                Vec::<String>::new(),
            ),
            |(cached, mut hashed_pending, mut unhashed_pending), entry| match entry.sha1 {
                Some(ref sha1) => {
                    if is_non_empty_file(&sha1_cache_dir.join(sha1)) {
                        (cached + 1, hashed_pending, unhashed_pending)
                    } else {
                        hashed_pending.entry(sha1.clone()).or_insert_with(|| {
                            rewrite_aria2_block_output_filename(&entry.raw_block, sha1)
                        });
                        (cached, hashed_pending, unhashed_pending)
                    }
                }
                None => {
                    unhashed_pending.push(entry.raw_block.clone());
                    (cached, hashed_pending, unhashed_pending)
                }
            },
        );

        let downloaded_count = hashed_pending_blocks.len() + unhashed_pending_blocks.len();
        tracing::info!(
            tag = %iso_tag,
            total = entries.len(),
            cached = cached_hits,
            pending = downloaded_count,
            cache_dir = %sha1_cache_dir.display(),
            "Resolved UUP packages against SHA-1 blob cache"
        );

        // 3a. Download missing SHA-1-checksummed blobs into ephemeral /tmp staging, then promote verified blobs
        if !hashed_pending_blocks.is_empty() {
            let pending_manifest_path = staging_root.join("aria2_hashed_pending.txt");
            let pending_manifest_body = hashed_pending_blocks
                .values()
                .cloned()
                .collect::<Vec<String>>()
                .join("\n\n");
            fs::write(&pending_manifest_path, pending_manifest_body)?;

            tracing::info!(
                tag = %iso_tag,
                missing_blobs = hashed_pending_blocks.len(),
                "Downloading missing UUP blobs via aria2c"
            );

            let (aria2_status, aria2_stderr) = self.run_aria2c_download(
                staging_root,
                &staging_blobs_dir,
                &pending_manifest_path,
                progress_sink,
            )?;

            // Promote any completed, SHA-1-verified blobs (no .aria2 sidecar) even if a sibling download failed
            let promotion_result = hashed_pending_blocks.keys().try_fold((), |(), sha1| {
                let staged_blob = staging_blobs_dir.join(sha1);
                let aria2_sidecar = staging_blobs_dir.join(format!("{sha1}.aria2"));
                if is_non_empty_file(&staged_blob) && !aria2_sidecar.exists() {
                    self.storage
                        .move_file_safely(&staged_blob, &sha1_cache_dir.join(sha1))
                        .map_err(UupPackageFetchError::from)
                } else {
                    Ok(())
                }
            });

            (aria2_status.success()).then_some(()).ok_or_else(|| {
                UupPackageFetchError::Aria2DownloadFailed {
                    exit_code: aria2_status.code(),
                    stderr: aria2_stderr,
                }
            })?;

            promotion_result?;
        }

        // 3b. Download any unhashed entries directly into target_uups_dir (never placed into SHA-1 cache)
        if !unhashed_pending_blocks.is_empty() {
            let unhashed_manifest_path = staging_root.join("aria2_unhashed_pending.txt");
            fs::write(
                &unhashed_manifest_path,
                unhashed_pending_blocks.join("\n\n"),
            )?;

            tracing::info!(
                tag = %iso_tag,
                unhashed_files = unhashed_pending_blocks.len(),
                "Downloading unhashed UUP entries via aria2c"
            );

            let (aria2_status, aria2_stderr) = self.run_aria2c_download(
                staging_root,
                target_uups_dir,
                &unhashed_manifest_path,
                progress_sink,
            )?;
            (aria2_status.success()).then_some(()).ok_or_else(|| {
                UupPackageFetchError::Aria2DownloadFailed {
                    exit_code: aria2_status.code(),
                    stderr: aria2_stderr,
                }
            })?;
        }

        // 4. Materialize hermetic target_uups_dir via zero-copy hardlinks (with EXDEV copy fallback)
        entries.iter().try_fold((), |(), entry| match entry.sha1 {
            Some(ref sha1) => {
                let cached_blob = sha1_cache_dir.join(sha1);
                let target_file = target_uups_dir.join(&entry.output_filename);
                link_or_copy_file(&cached_blob, &target_file).map_err(UupPackageFetchError::from)
            }
            None => Ok(()),
        })?;

        Ok(UupMaterializedRelease {
            entries,
            cached_hits,
            downloaded_count,
        })
    }

    fn resolve_sha1_cache_dir(&self) -> Result<PathBuf, UupPackageFetchError> {
        let uup_cache_root = match (&self.uup_cache_dir, self.xdg_directories) {
            (Some(custom_cache_dir), _) => custom_cache_dir.clone(),
            (None, Some(xdg)) => xdg.onehost_cache_directory()?.join("uup"),
            (None, None) => XdgBaseDirectories::from_process_environment()
                .onehost_cache_directory()?
                .join("uup"),
        };
        Ok(uup_cache_root.join("sha1"))
    }

    fn run_aria2c_download<W: Write + Send>(
        &self,
        working_dir: &Path,
        destination_dir: &Path,
        manifest_path: &Path,
        progress_sink: &mut W,
    ) -> Result<(std::process::ExitStatus, String), UupPackageFetchError> {
        let mut aria2_command = Command::new(&self.aria2c_binary_path);
        aria2_command
            .args([
                "--no-conf",
                "--console-log-level=notice",
                "--summary-interval=15",
                "--log-level=info",
                "--log=aria2_download.log",
                "--auto-file-renaming=false",
                "-x16",
                "-s16",
                "-j5",
                "-c",
                "-R",
                "-d",
            ])
            .arg(destination_dir)
            .arg("-i")
            .arg(manifest_path)
            .current_dir(working_dir);

        run_streaming_command(&mut aria2_command, "aria2c", "[uup]", progress_sink)
            .map_err(UupPackageFetchError::from)
    }
}

/// Hardlinks `source` to `destination`, falling back to `fs::copy` only on cross-device (`EXDEV`).
pub fn link_or_copy_file(source: &Path, destination: &Path) -> io::Result<()> {
    match fs::hard_link(source, destination) {
        Ok(()) => Ok(()),
        Err(error) => {
            let is_cross_device =
                error.kind() == io::ErrorKind::CrossesDevices || error.raw_os_error() == Some(18);
            if is_cross_device {
                fs::copy(source, destination).map(|_| ())
            } else {
                Err(error)
            }
        }
    }
}
