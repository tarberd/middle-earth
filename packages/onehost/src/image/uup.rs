use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use thiserror::Error;

use crate::image::builder::sanitize_guest_serial_line;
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

/// Internalized UUP dump fetcher orchestrating `curl`, `aria2c`, and the pinned `uup-converter` package.
#[derive(Debug, Clone)]
pub struct UupIsoFetcher<'a> {
    pub storage: &'a QemuImgStorage,
    pub curl_binary_path: PathBuf,
    pub aria2c_binary_path: PathBuf,
    pub converter_binary_path: PathBuf,
    pub scratch_parent_dir: Option<PathBuf>,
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

    fn fetch_and_promote_iso<W: Write + Send>(
        &self,
        depot_iso_dir: &Path,
        image_tag: &ImageTagSpecification,
        final_iso_path: PathBuf,
        progress_sink: &mut W,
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
        (!aria2_manifest_contents.trim().is_empty())
            .then_some(())
            .ok_or(UupFetchError::EmptyAria2Manifest { url: aria2_url })?;

        // 2. Download Microsoft UUP packages via aria2c with live progress streaming
        tracing::info!(
            tag = %image_tag,
            "Downloading Microsoft UUP packages via aria2c"
        );
        let mut aria2_command = Command::new(&self.aria2c_binary_path);
        aria2_command
            .args([
                "--no-conf",
                "--console-log-level=notice",
                "--summary-interval=15",
                "--log-level=info",
                "--log=aria2_download.log",
                "-x16",
                "-s16",
                "-j5",
                "-c",
                "-R",
                "-d",
                "UUPs",
                "-i",
            ])
            .arg(&aria2_script_path)
            .current_dir(scratch_path);

        let (aria2_status, aria2_stderr) =
            run_streaming_command(&mut aria2_command, "aria2c", "[uup]", progress_sink)?;
        (aria2_status.success())
            .then_some(())
            .ok_or_else(|| UupFetchError::Aria2DownloadFailed {
                exit_code: aria2_status.code(),
                stderr: aria2_stderr,
            })?;

        // 3. Convert downloaded UUP packages into a bootable ISO via pinned uup-converter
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

        // 4. Locate and verify generated ISO inside scratch workspace
        let generated_iso_path = find_generated_iso(scratch_path, 2)?.ok_or_else(|| {
            UupFetchError::GeneratedIsoNotFound {
                scratch_dir: scratch_path.to_path_buf(),
            }
        })?;
        verify_iso_signature(&generated_iso_path)?;

        // 5. Atomic .tmp staging and promotion into depot_iso_dir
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
