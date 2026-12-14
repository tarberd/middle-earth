use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use thiserror::Error;

use crate::image::builder::sanitize_guest_serial_line;
use crate::image::tag::{ContentAddressedImageResolver, ImageTagSpecification};
use crate::storage::{QemuImgStorage, StorageError};
use crate::xdg::{XdgBaseDirectories, XdgDirectoryResolutionError};

/// Outcome of ensuring a canonical Release Tuple Windows installation ISO exists in the depot cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UupFetchOutcome {
    AlreadyExists { iso_path: PathBuf },
    Fetched { iso_path: PathBuf },
}

/// Parsed single download entry from a UUP dump `aria2` manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aria2ManifestEntry {
    pub output_filename: String,
    pub sha1: Option<String>,
    pub raw_block: String,
}

/// Enumerates errors that can occur while fetching and converting a Microsoft UUP release into an ISO.
#[derive(Debug, Error)]
pub enum UupFetchError {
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

    #[error("UUP ISO conversion via uup-converter failed (exit code {exit_code:?}): {stderr}")]
    ConversionFailed {
        exit_code: Option<i32>,
        stderr: String,
    },

    #[error("Child process '{program}' did not expose piped {stream} stream")]
    ProcessStreamUnavailable {
        program: String,
        stream: &'static str,
    },

    #[error("Failed to stream output from '{program}': {details}")]
    ProcessStreamReadFailed { program: String, details: String },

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

/// Pure URL constructor for retrieving a UUP dump `aria2` download manifest for a Release Tuple.
pub fn build_uup_aria2_script_url(image_tag: &ImageTagSpecification) -> String {
    format!(
        "https://uupdump.net/get.php?id={}&pack={}&edition={}&aria2=2",
        image_tag.uup_id, image_tag.language, image_tag.edition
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
fn validate_safe_output_filename(filename: &str) -> Result<(), UupFetchError> {
    let has_path_separator = filename.contains('/') || filename.contains('\\');
    let components: Vec<Component<'_>> = Path::new(filename).components().collect();
    let is_single_normal = !filename.is_empty()
        && !has_path_separator
        && matches!(components.as_slice(), [Component::Normal(_)]);

    is_single_normal
        .then_some(())
        .ok_or_else(|| UupFetchError::InvalidAria2OutputFilename {
            filename: filename.to_string(),
        })
}

/// Pure parser extracting a normalized lowercase 40-hex SHA-1 digest from an `aria2` `checksum=` line.
fn parse_sha1_checksum_line(trimmed_line: &str) -> Option<String> {
    const SHA1_PREFIX: &str = "checksum=sha-1=";
    let (prefix, digest) = trimmed_line.split_at_checked(SHA1_PREFIX.len())?;
    (prefix.eq_ignore_ascii_case(SHA1_PREFIX)
        && digest.len() == 40
        && digest.chars().all(|character| character.is_ascii_hexdigit()))
    .then(|| digest.to_ascii_lowercase())
}

/// Pure parser splitting an `aria2` download manifest into validated, structured entries.
pub fn parse_aria2_manifest_entries(
    aria2_manifest: &str,
) -> Result<Vec<Aria2ManifestEntry>, UupFetchError> {
    let grouped_blocks: Vec<Vec<&str>> = aria2_manifest.lines().fold(
        Vec::new(),
        |mut blocks, raw_line| {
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
        },
    );

    grouped_blocks
        .into_iter()
        .map(|block_lines| {
            let output_filename = block_lines
                .iter()
                .find_map(|line| line.trim().strip_prefix("out="))
                .map(str::trim)
                .ok_or_else(|| UupFetchError::InvalidAria2ManifestEntry {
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

/// Internalized UUP dump fetcher orchestrating `curl`, `aria2c`, a content-addressed SHA-1 blob cache
/// under `$XDG_CACHE_HOME/onehost/uup/sha1`, ephemeral `/tmp` conversion scratch, and `uup-converter`.
#[derive(Debug, Clone)]
pub struct UupIsoFetcher<'a> {
    pub storage: &'a QemuImgStorage,
    pub curl_binary_path: PathBuf,
    pub aria2c_binary_path: PathBuf,
    pub converter_binary_path: PathBuf,
    pub scratch_parent_dir: Option<PathBuf>,
    pub uup_cache_dir: Option<PathBuf>,
}

impl<'a> UupIsoFetcher<'a> {
    /// Creates a new `UupIsoFetcher` using default Nix-wrapped binaries on `PATH`.
    pub fn new(storage: &'a QemuImgStorage) -> Self {
        Self {
            storage,
            curl_binary_path: PathBuf::from("curl"),
            aria2c_binary_path: PathBuf::from("aria2c"),
            converter_binary_path: PathBuf::from("uup-converter"),
            scratch_parent_dir: None,
            uup_cache_dir: None,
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

    /// Functional builder: configures a custom `uup-converter` binary path.
    pub fn with_converter_binary(self, binary: impl Into<PathBuf>) -> Self {
        Self {
            converter_binary_path: binary.into(),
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

    /// Functional builder: overrides the UUP blob cache root (defaults to `$XDG_CACHE_HOME/onehost/uup`).
    pub fn with_cache_dir(self, directory: impl Into<PathBuf>) -> Self {
        Self {
            uup_cache_dir: Some(directory.into()),
            ..self
        }
    }

    /// Ensures `<depot_iso_dir>/<uup_id>-<edition>-<language>.iso` exists, streaming live `[uup]`
    /// progress to stderr when fetching and converting missing release media.
    pub fn ensure_iso(
        &self,
        depot_iso_dir: &Path,
        image_tag: &ImageTagSpecification,
    ) -> Result<UupFetchOutcome, UupFetchError> {
        let mut stderr_sink = io::stderr();
        self.ensure_iso_with_progress_sink(depot_iso_dir, image_tag, &mut stderr_sink)
    }

    /// Ensures `<depot_iso_dir>/<uup_id>-<edition>-<language>.iso` exists, streaming sanitized
    /// `[uup]` progress lines to `progress_sink`.
    pub fn ensure_iso_with_progress_sink<W: Write + Send>(
        &self,
        depot_iso_dir: &Path,
        image_tag: &ImageTagSpecification,
        progress_sink: &mut W,
    ) -> Result<UupFetchOutcome, UupFetchError> {
        let final_iso_path =
            ContentAddressedImageResolver::resolve_depot_iso_path(depot_iso_dir, image_tag);

        if is_non_empty_file(&final_iso_path) {
            tracing::info!(
                path = %final_iso_path.display(),
                "Windows installation ISO already cached in depot"
            );
            Ok(UupFetchOutcome::AlreadyExists {
                iso_path: final_iso_path,
            })
        } else {
            self.fetch_and_promote_iso(depot_iso_dir, image_tag, final_iso_path, progress_sink)
        }
    }

    fn resolve_sha1_cache_dir(&self) -> Result<PathBuf, UupFetchError> {
        let uup_cache_root = match self.uup_cache_dir {
            Some(ref custom_cache_dir) => custom_cache_dir.clone(),
            None => XdgBaseDirectories::from_process_environment()
                .onehost_cache_directory()?
                .join("uup"),
        };
        Ok(uup_cache_root.join("sha1"))
    }

    fn fetch_and_promote_iso<W: Write + Send>(
        &self,
        depot_iso_dir: &Path,
        image_tag: &ImageTagSpecification,
        final_iso_path: PathBuf,
        progress_sink: &mut W,
    ) -> Result<UupFetchOutcome, UupFetchError> {
        let sha1_cache_dir = self.resolve_sha1_cache_dir()?;
        fs::create_dir_all(&sha1_cache_dir)?;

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
        let staging_dir = scratch_path.join("staging");
        let uups_dir = scratch_path.join("UUPs");
        fs::create_dir_all(&staging_dir)?;
        fs::create_dir_all(&uups_dir)?;

        let aria2_script_path = scratch_path.join("aria2_script.txt");
        let aria2_url = build_uup_aria2_script_url(image_tag);

        // 1. Fetch UUP aria2 download manifest via curl
        tracing::info!(
            tag = %image_tag,
            url = %aria2_url,
            "Fetching UUP aria2 package manifest"
        );
        let curl_output = Command::new(&self.curl_binary_path)
            .args(["-sSfL", &aria2_url, "-o"])
            .arg(&aria2_script_path)
            .output()?;

        (curl_output.status.success())
            .then_some(())
            .ok_or_else(|| UupFetchError::ManifestFetchFailed {
                url: aria2_url.clone(),
                exit_code: curl_output.status.code(),
                stderr: String::from_utf8_lossy(&curl_output.stderr).to_string(),
            })?;

        let aria2_manifest_contents = fs::read_to_string(&aria2_script_path)?;
        if let Some(reason) = detect_uupdump_error(&aria2_manifest_contents) {
            return Err(UupFetchError::UpstreamUupError {
                url: aria2_url,
                reason,
            });
        }

        let entries = parse_aria2_manifest_entries(&aria2_manifest_contents)?;
        (!entries.is_empty())
            .then_some(())
            .ok_or(UupFetchError::EmptyAria2Manifest { url: aria2_url })?;

        // 2. Partition manifest entries against content-addressed SHA-1 blob cache
        let (cached_count, hashed_pending_blocks, unhashed_pending_blocks) = entries.iter().fold(
            (0usize, BTreeMap::<String, String>::new(), Vec::<String>::new()),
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

        let total_pending = hashed_pending_blocks.len() + unhashed_pending_blocks.len();
        tracing::info!(
            tag = %image_tag,
            total = entries.len(),
            cached = cached_count,
            pending = total_pending,
            cache_dir = %sha1_cache_dir.display(),
            "Resolved UUP packages against SHA-1 blob cache"
        );

        // 3a. Download missing SHA-1-checksummed blobs into ephemeral /tmp staging, then promote verified blobs
        if !hashed_pending_blocks.is_empty() {
            let pending_manifest_path = scratch_path.join("aria2_hashed_pending.txt");
            let pending_manifest_body = hashed_pending_blocks
                .values()
                .cloned()
                .collect::<Vec<String>>()
                .join("\n\n");
            fs::write(&pending_manifest_path, pending_manifest_body)?;

            tracing::info!(
                tag = %image_tag,
                missing_blobs = hashed_pending_blocks.len(),
                "Downloading missing UUP blobs via aria2c"
            );

            let (aria2_status, aria2_stderr) = self.run_aria2c_download(
                scratch_path,
                &staging_dir,
                &pending_manifest_path,
                progress_sink,
            )?;

            // Promote any completed, SHA-1-verified blobs (no .aria2 sidecar) even if a sibling download failed
            let promotion_result = hashed_pending_blocks
                .keys()
                .try_fold((), |(), sha1| {
                    let staged_blob = staging_dir.join(sha1);
                    let aria2_sidecar = staging_dir.join(format!("{sha1}.aria2"));
                    if is_non_empty_file(&staged_blob) && !aria2_sidecar.exists() {
                        self.storage
                            .move_file_safely(&staged_blob, &sha1_cache_dir.join(sha1))
                            .map_err(UupFetchError::from)
                    } else {
                        Ok(())
                    }
                });

            (aria2_status.success())
                .then_some(())
                .ok_or_else(|| UupFetchError::Aria2DownloadFailed {
                    exit_code: aria2_status.code(),
                    stderr: aria2_stderr,
                })?;

            promotion_result?;
        }

        // 3b. Download any unhashed entries directly into ephemeral UUPs/ (never placed into SHA-1 cache)
        if !unhashed_pending_blocks.is_empty() {
            let unhashed_manifest_path = scratch_path.join("aria2_unhashed_pending.txt");
            fs::write(&unhashed_manifest_path, unhashed_pending_blocks.join("\n\n"))?;

            tracing::info!(
                tag = %image_tag,
                unhashed_files = unhashed_pending_blocks.len(),
                "Downloading unhashed UUP entries via aria2c"
            );

            let (aria2_status, aria2_stderr) = self.run_aria2c_download(
                scratch_path,
                &uups_dir,
                &unhashed_manifest_path,
                progress_sink,
            )?;
            (aria2_status.success())
                .then_some(())
                .ok_or_else(|| UupFetchError::Aria2DownloadFailed {
                    exit_code: aria2_status.code(),
                    stderr: aria2_stderr,
                })?;
        }

        // 4. Materialize hermetic per-release UUPs/ directory via zero-copy hardlinks (with EXDEV copy fallback)
        entries.iter().try_fold((), |(), entry| match entry.sha1 {
            Some(ref sha1) => {
                let cached_blob = sha1_cache_dir.join(sha1);
                let target_file = uups_dir.join(&entry.output_filename);
                link_or_copy_file(&cached_blob, &target_file).map_err(UupFetchError::from)
            }
            None => Ok(()),
        })?;

        // 5. Convert materialized UUP packages into a bootable ISO via pinned uup-converter
        tracing::info!(
            tag = %image_tag,
            "Converting UUP packages into Windows installation ISO via uup-converter"
        );
        let mut converter_command = Command::new(&self.converter_binary_path);
        converter_command
            .args(["wim", "UUPs", "0"])
            .current_dir(scratch_path);

        let (converter_status, converter_stderr) = run_streaming_command(
            &mut converter_command,
            "uup-converter",
            "[uup]",
            progress_sink,
        )?;
        (converter_status.success())
            .then_some(())
            .ok_or_else(|| UupFetchError::ConversionFailed {
                exit_code: converter_status.code(),
                stderr: converter_stderr,
            })?;

        // 6. Locate and verify generated ISO inside scratch workspace
        let generated_iso_path = find_generated_iso(scratch_path, 2)?.ok_or_else(|| {
            UupFetchError::GeneratedIsoNotFound {
                scratch_dir: scratch_path.to_path_buf(),
            }
        })?;
        verify_iso_signature(&generated_iso_path)?;

        // 7. Atomic .tmp staging and promotion into depot_iso_dir
        tracing::info!(
            destination = %final_iso_path.display(),
            "Verifying and promoting Windows installation ISO to depot cache"
        );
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

        tracing::info!(
            path = %final_iso_path.display(),
            "Windows installation ISO cached in depot"
        );

        Ok(UupFetchOutcome::Fetched {
            iso_path: final_iso_path,
        })
    }

    fn run_aria2c_download<W: Write + Send>(
        &self,
        working_dir: &Path,
        destination_dir: &Path,
        manifest_path: &Path,
        progress_sink: &mut W,
    ) -> Result<(std::process::ExitStatus, String), UupFetchError> {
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
    }
}

fn link_or_copy_file(source: &Path, destination: &Path) -> io::Result<()> {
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

fn run_streaming_command<W: Write + Send>(
    command: &mut Command,
    program_label: &str,
    line_prefix: &str,
    progress_sink: &mut W,
) -> Result<(std::process::ExitStatus, String), UupFetchError> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| UupFetchError::ProcessStreamUnavailable {
            program: program_label.to_string(),
            stream: "stdout",
        })?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| UupFetchError::ProcessStreamUnavailable {
            program: program_label.to_string(),
            stream: "stderr",
        })?;

    let shared_sink = Mutex::new(progress_sink);
    let (stdout_result, stderr_result) = std::thread::scope(|scope| {
        let stderr_handle = scope.spawn(|| {
            stream_prefixed_lines(BufReader::new(stderr_pipe), line_prefix, &shared_sink).map_err(
                |io_error| UupFetchError::ProcessStreamReadFailed {
                    program: program_label.to_string(),
                    details: io_error.to_string(),
                },
            )
        });

        let stdout_outcome =
            stream_prefixed_lines(BufReader::new(stdout_pipe), line_prefix, &shared_sink).map_err(
                |io_error| UupFetchError::ProcessStreamReadFailed {
                    program: program_label.to_string(),
                    details: io_error.to_string(),
                },
            );

        let joined_stderr = match stderr_handle.join() {
            Ok(outcome) => outcome,
            Err(_) => Err(UupFetchError::ProcessStreamReadFailed {
                program: program_label.to_string(),
                details: "stderr reader thread terminated unexpectedly".to_string(),
            }),
        };

        (stdout_outcome, joined_stderr)
    });

    let exit_status = child.wait()?;
    let captured_stdout = stdout_result?;
    let captured_stderr = stderr_result?;
    let diagnostic_output = if captured_stderr.is_empty() {
        captured_stdout
    } else {
        captured_stderr
    };
    Ok((exit_status, diagnostic_output))
}

fn stream_prefixed_lines<R: BufRead, W: Write>(
    mut reader: R,
    line_prefix: &str,
    shared_sink: &Mutex<&mut W>,
) -> io::Result<String> {
    std::iter::repeat_with(|| {
        let mut raw_bytes = Vec::new();
        reader
            .read_until(b'\n', &mut raw_bytes)
            .map(|bytes_read| (bytes_read > 0).then_some(raw_bytes))
    })
    .take_while(|entry| !matches!(entry, Ok(None)))
    .try_fold(String::new(), |mut captured, entry| match entry {
        Ok(Some(raw_bytes)) => {
            let decoded = String::from_utf8_lossy(&raw_bytes);
            let trimmed = decoded.trim_end_matches('\n');
            let sanitized = sanitize_guest_serial_line(trimmed);
            if !sanitized.is_empty() {
                if !captured.is_empty() {
                    captured.push('\n');
                }
                captured.push_str(&sanitized);
                let mut sink_guard = shared_sink.lock().map_err(|_| {
                    io::Error::other("progress sink mutex poisoned during streaming")
                })?;
                writeln!(sink_guard, "{line_prefix} {sanitized}")?;
                sink_guard.flush()?;
            }
            Ok(captured)
        }
        Ok(None) => Ok(captured),
        Err(io_error) => Err(io_error),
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
