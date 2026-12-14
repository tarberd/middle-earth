use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use thiserror::Error;

use crate::config::model::OnehostManifest;
use crate::image::tag::{
    ContentAddressedImageResolver, FlavorDerivationMetadata, FlavorResolutionError,
    ImageTagParseError, ImageTagSpecification,
};
use crate::image::uup::{UupFetchError, UupFetchOutcome, UupIsoFetcher};
use crate::storage::{QemuImgStorage, StorageError};

/// Configuration options controlling the image build process.
#[derive(Debug, Clone)]
pub struct ImageBuildOptions {
    pub force: bool,
    pub scratch_dir: Option<PathBuf>,
    pub iso_path: Option<PathBuf>,
    pub memory_mb: u32,
    pub cpu_count: u32,
}

impl Default for ImageBuildOptions {
    fn default() -> Self {
        Self {
            force: false,
            scratch_dir: None,
            iso_path: None,
            memory_mb: 8192,
            cpu_count: 8,
        }
    }
}

/// Outcome of an image build operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageBuildOutcome {
    AlreadyExists {
        golden_master_path: PathBuf,
    },
    Built {
        golden_master_path: PathBuf,
        virtual_size_bytes: u64,
        archive_size_bytes: u64,
    },
}

/// Enumerates errors that can occur during golden master image building.
#[derive(Debug, Error)]
pub enum ImageBuilderError {
    #[error("Image tag parsing error: {0}")]
    TagError(#[from] ImageTagParseError),

    #[error("Flavor resolution error: {0}")]
    FlavorError(#[from] FlavorResolutionError),

    #[error(
        "Windows installation ISO not found in '{iso_directory}' for release tuple '{release_tuple}'"
    )]
    IsoNotFound {
        iso_directory: PathBuf,
        release_tuple: String,
    },

    #[error("OEMDRV derivation path '{path}' does not exist on host filesystem")]
    OemdrvNotFound { path: PathBuf },

    #[error("Declared extra ISO '{key}' at '{path}' does not exist on host filesystem")]
    ExtraIsoNotFound { key: String, path: PathBuf },

    #[error("TPM emulator (swtpm) failed: {details}")]
    SwtpmError { details: String },

    #[error("Headless QEMU installation VM failed with exit code {exit_code:?}: {stderr}")]
    QemuExecutionFailed {
        exit_code: Option<i32>,
        stderr: String,
    },

    #[error("QEMU child process did not expose piped {stream} stream")]
    QemuStreamUnavailable { stream: &'static str },

    #[error("Failed to read QEMU stderr stream: {details}")]
    QemuStderrReadFailed { details: String },

    #[error("Integrity check failed on staged golden master '{path}': {details}")]
    PromotionIntegrityCheckFailed { path: PathBuf, details: String },

    #[error("UUP ISO fetch failed: {0}")]
    UupFetchError(#[from] UupFetchError),

    #[error("Storage error during image build: {0}")]
    StorageError(#[from] StorageError),

    #[error("I/O error during image build: {0}")]
    IoError(#[from] io::Error),
}


#[derive(Clone, Copy)]
enum AnsiSanitizerState {
    Normal,
    Escape,
    Csi,
    Osc,
    OscEscape,
}

/// Pure sanitizer that strips ANSI CSI/OSC/ESC terminal reset sequences and raw control characters
/// from a guest serial (`COM1`) line so host terminal state cannot be corrupted.
pub fn sanitize_guest_serial_line(raw_line: &str) -> String {
    let (_, sanitized) = raw_line.chars().fold(
        (AnsiSanitizerState::Normal, String::with_capacity(raw_line.len())),
        |(state, mut buffer), character| match state {
            AnsiSanitizerState::Normal => match character {
                '\x1b' => (AnsiSanitizerState::Escape, buffer),
                '\r' => (AnsiSanitizerState::Normal, buffer),
                '\t' => {
                    buffer.push('\t');
                    (AnsiSanitizerState::Normal, buffer)
                }
                ch if !ch.is_control() => {
                    buffer.push(ch);
                    (AnsiSanitizerState::Normal, buffer)
                }
                _ => (AnsiSanitizerState::Normal, buffer),
            },
            AnsiSanitizerState::Escape => match character {
                '[' => (AnsiSanitizerState::Csi, buffer),
                ']' => (AnsiSanitizerState::Osc, buffer),
                ' '..='/' => (AnsiSanitizerState::Escape, buffer),
                _ => (AnsiSanitizerState::Normal, buffer),
            },
            AnsiSanitizerState::Csi => match character {
                '@'..='~' => (AnsiSanitizerState::Normal, buffer),
                _ => (AnsiSanitizerState::Csi, buffer),
            },
            AnsiSanitizerState::Osc => match character {
                '\x07' => (AnsiSanitizerState::Normal, buffer),
                '\x1b' => (AnsiSanitizerState::OscEscape, buffer),
                _ => (AnsiSanitizerState::Osc, buffer),
            },
            AnsiSanitizerState::OscEscape => match character {
                '\\' => (AnsiSanitizerState::Normal, buffer),
                _ => (AnsiSanitizerState::Osc, buffer),
            },
        },
    );
    sanitized
}

/// Streams guest serial lines in real time to `writer`, tolerating arbitrary non-UTF-8 firmware/BIOS
/// bytes via lossy UTF-8 decoding, sanitizing escape sequences, and prefixing each non-empty line with `[guest-serial] `.
pub fn stream_guest_serial<R: BufRead, W: Write>(mut reader: R, writer: &mut W) -> io::Result<()> {
    std::iter::repeat_with(|| {
        let mut raw_bytes = Vec::new();
        reader
            .read_until(b'\n', &mut raw_bytes)
            .map(|bytes_read| (bytes_read > 0).then_some(raw_bytes))
    })
    .take_while(|entry| !matches!(entry, Ok(None)))
    .try_fold((), |(), entry| match entry {
        Ok(Some(raw_bytes)) => {
            let decoded = String::from_utf8_lossy(&raw_bytes);
            let trimmed = decoded.trim_end_matches('\n');
            let sanitized = sanitize_guest_serial_line(trimmed);
            if !sanitized.is_empty() {
                writeln!(writer, "[guest-serial] {sanitized}")?;
                writer.flush()?;
            }
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(io_error) => Err(io_error),
    })
}

fn build_cdrom_arguments(cdrom_paths: &[&Path]) -> Vec<String> {
    const PORTS_PER_AHCI_CONTROLLER: usize = 6;
    let controller_count = cdrom_paths.len().div_ceil(PORTS_PER_AHCI_CONTROLLER);

    let controller_args = (0..controller_count).flat_map(|controller_index| {
        [
            "-device".to_string(),
            format!("ahci,id=ahci{controller_index}"),
        ]
    });

    let drive_and_device_args =
        cdrom_paths
            .iter()
            .enumerate()
            .flat_map(|(drive_index, iso_path)| {
                let controller_index = drive_index / PORTS_PER_AHCI_CONTROLLER;
                let port_index = drive_index % PORTS_PER_AHCI_CONTROLLER;
                [
                    "-drive".to_string(),
                    format!(
                        "id=cdrom-{drive_index},if=none,media=cdrom,readonly=on,file={}",
                        iso_path.display()
                    ),
                    "-device".to_string(),
                    format!(
                        "ide-cd,drive=cdrom-{drive_index},bus=ahci{controller_index}.{port_index}"
                    ),
                ]
            });

    controller_args.chain(drive_and_device_args).collect()
}

enum ScratchWorkspace {
    External(PathBuf),
    Owned(tempfile::TempDir),
}

impl ScratchWorkspace {
    fn path(&self) -> &Path {
        match self {
            Self::External(directory) => directory.as_path(),
            Self::Owned(temp_directory) => temp_directory.path(),
        }
    }
}

fn read_child_stderr(child: &mut Child) -> String {
    child
        .stderr
        .take()
        .map(|mut stderr_pipe| {
            let mut captured = String::new();
            drop(stderr_pipe.read_to_string(&mut captured));
            captured.trim().to_string()
        })
        .unwrap_or_default()
}

fn wait_for_swtpm_socket(
    swtpm_child: &mut Child,
    swtpm_socket_path: &Path,
) -> Result<(), ImageBuilderError> {
    const MAX_ATTEMPTS: usize = 200;
    const POLL_INTERVAL: Duration = Duration::from_millis(25);

    let socket_ready = (0..MAX_ATTEMPTS).try_fold(false, |ready, _| {
        if ready || std::fs::symlink_metadata(swtpm_socket_path).is_ok() {
            Ok(true)
        } else {
            match swtpm_child.try_wait() {
                Ok(Some(exit_status)) => {
                    let stderr_details = read_child_stderr(swtpm_child);
                    let detail_suffix = if stderr_details.is_empty() {
                        String::new()
                    } else {
                        format!(": {stderr_details}")
                    };
                    Err(ImageBuilderError::SwtpmError {
                        details: format!(
                            "swtpm exited prematurely with status {exit_status} before creating socket '{}'{}",
                            swtpm_socket_path.display(),
                            detail_suffix
                        ),
                    })
                }
                Ok(None) => {
                    std::thread::sleep(POLL_INTERVAL);
                    Ok(false)
                }
                Err(io_error) => Err(ImageBuilderError::SwtpmError {
                    details: format!("Failed to poll swtpm child status: {io_error}"),
                }),
            }
        }
    })?;

    socket_ready
        .then_some(())
        .ok_or_else(|| ImageBuilderError::SwtpmError {
            details: format!(
                "Timed out waiting for swtpm control socket '{}'",
                swtpm_socket_path.display()
            ),
        })
}

fn sleep_slices_or_finished(slice_count: usize, qemu_finished: &AtomicBool) -> bool {
    const SLICE: Duration = Duration::from_millis(20);
    (0..slice_count).all(|_| {
        if qemu_finished.load(Ordering::Acquire) {
            false
        } else {
            std::thread::sleep(SLICE);
            !qemu_finished.load(Ordering::Acquire)
        }
    })
}

fn send_initial_boot_keypresses(monitor_socket_path: &Path, qemu_finished: &AtomicBool) {
    const CONNECT_POLL_ATTEMPTS: usize = 150;
    const CONNECT_POLL_INTERVAL: Duration = Duration::from_millis(20);
    const INITIAL_WAIT_SLICES: usize = 50; // 1s
    const KEYPRESS_COUNT: usize = 5;
    const KEYPRESS_INTERVAL_SLICES: usize = 100; // 2s

    let connected_stream = (0..CONNECT_POLL_ATTEMPTS).find_map(|_| {
        if qemu_finished.load(Ordering::Acquire) {
            None
        } else {
            match UnixStream::connect(monitor_socket_path) {
                Ok(stream) => Some(stream),
                Err(_) => {
                    std::thread::sleep(CONNECT_POLL_INTERVAL);
                    None
                }
            }
        }
    });

    if let Some(mut stream) = connected_stream
        && sleep_slices_or_finished(INITIAL_WAIT_SLICES, qemu_finished)
    {
        let sent_keypresses = (0..KEYPRESS_COUNT).try_fold(0usize, |sent, attempt| {
            if qemu_finished.load(Ordering::Acquire) {
                Err(sent)
            } else {
                match stream
                    .write_all(b"sendkey ret\n")
                    .and_then(|()| stream.flush())
                {
                    Ok(()) => {
                        let next_sent = sent + 1;
                        sleep_slices_or_finished(KEYPRESS_INTERVAL_SLICES, qemu_finished)
                            .then_some(next_sent)
                            .ok_or(next_sent)
                    }
                    Err(write_error) => {
                        tracing::debug!(
                            error = %write_error,
                            attempt,
                            "Failed to send UEFI boot keypress over QEMU monitor socket"
                        );
                        Err(sent)
                    }
                }
            }
        });
        tracing::debug!(
            sent_keypresses = sent_keypresses.unwrap_or_else(|sent| sent),
            "Completed initial UEFI boot keypress sequence"
        );
    }
}

/// Orchestrates unattended installation of Windows golden master images using headless QEMU, swtpm, and OEMDRV media.
#[derive(Debug, Clone)]
pub struct ImageBuilder<'a> {
    pub storage: &'a QemuImgStorage,
    pub swtpm_binary_path: PathBuf,
    pub qemu_binary_path: PathBuf,
    pub uup_fetcher: Option<UupIsoFetcher<'a>>,
}

impl<'a> ImageBuilder<'a> {
    /// Creates a new ImageBuilder instance.
    pub fn new(storage: &'a QemuImgStorage) -> Self {
        Self {
            storage,
            swtpm_binary_path: PathBuf::from("swtpm"),
            qemu_binary_path: PathBuf::from("qemu-system-x86_64"),
            uup_fetcher: None,
        }
    }

    /// Functional builder: configures custom swtpm binary path.
    pub fn with_swtpm_binary(self, binary: impl Into<PathBuf>) -> Self {
        Self {
            swtpm_binary_path: binary.into(),
            ..self
        }
    }

    /// Functional builder: configures custom qemu binary path.
    pub fn with_qemu_binary(self, binary: impl Into<PathBuf>) -> Self {
        Self {
            qemu_binary_path: binary.into(),
            ..self
        }
    }

    /// Functional builder: enables internalized UUP ISO fetching when the raw ISO is missing from depot.
    pub fn with_uup_fetcher(self, fetcher: UupIsoFetcher<'a>) -> Self {
        Self {
            uup_fetcher: Some(fetcher),
            ..self
        }
    }

    /// Resolves the Windows installation ISO path, invoking the UUP fetcher when configured and missing.
    fn resolve_iso_path(
        &self,
        manifest: &OnehostManifest,
        image_tag: &ImageTagSpecification,
        options: &ImageBuildOptions,
    ) -> Result<PathBuf, ImageBuilderError> {
        let release_tuple = image_tag.release_tuple();
        if let Some(ref explicit_iso_path) = options.iso_path {
            let iso_exists = self.storage.inspect_image(explicit_iso_path).is_ok();
            (iso_exists)
                .then(|| explicit_iso_path.clone())
                .ok_or_else(|| ImageBuilderError::IsoNotFound {
                    iso_directory: explicit_iso_path
                        .parent()
                        .unwrap_or(Path::new(""))
                        .to_path_buf(),
                    release_tuple,
                })
        } else {
            let candidate_path = ContentAddressedImageResolver::resolve_depot_iso_path(
                &manifest.storage.depot_iso_dir,
                image_tag,
            );

            if self.storage.inspect_image(&candidate_path).is_ok() {
                Ok(candidate_path)
            } else if let Some(ref fetcher) = self.uup_fetcher {
                match fetcher.ensure_iso(&manifest.storage.depot_iso_dir, image_tag)? {
                    UupFetchOutcome::AlreadyExists { iso_path }
                    | UupFetchOutcome::Fetched { iso_path } => Ok(iso_path),
                }
            } else {
                Err(ImageBuilderError::IsoNotFound {
                    iso_directory: manifest.storage.depot_iso_dir.clone(),
                    release_tuple,
                })
            }
        }
    }

    /// Executes QEMU installation VM with background swtpm emulator, streaming sanitized guest serial (`COM1`)
    /// output in real time and ensuring swtpm child process is killed and reaped.
    fn execute_qemu_with_swtpm<W: Write>(
        &self,
        swtpm_directory: &Path,
        swtpm_socket_path: &Path,
        monitor_socket_path: &Path,
        qemu_arguments: &[String],
        serial_sink: &mut W,
    ) -> Result<(), ImageBuilderError> {
        std::fs::create_dir_all(swtpm_directory)?;
        let swtpm_state_arg = format!("dir={}", swtpm_directory.display());
        let swtpm_ctrl_arg = format!("type=unixio,path={}", swtpm_socket_path.display());

        let mut swtpm_child = Command::new(&self.swtpm_binary_path)
            .args([
                "socket",
                "--tpmstate",
                &swtpm_state_arg,
                "--ctrl",
                &swtpm_ctrl_arg,
                "--tpm2",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|io_error| ImageBuilderError::SwtpmError {
                details: format!(
                    "Failed to spawn swtpm binary '{}': {io_error}",
                    self.swtpm_binary_path.display()
                ),
            })?;

        let qemu_execution_result =
            (|| -> Result<(std::process::ExitStatus, String), ImageBuilderError> {
                wait_for_swtpm_socket(&mut swtpm_child, swtpm_socket_path)?;

                let mut qemu_child = Command::new(&self.qemu_binary_path)
                    .args(qemu_arguments)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()?;

                let stdout_pipe = qemu_child
                    .stdout
                    .take()
                    .ok_or(ImageBuilderError::QemuStreamUnavailable { stream: "stdout" })?;
                let mut stderr_pipe = qemu_child
                    .stderr
                    .take()
                    .ok_or(ImageBuilderError::QemuStreamUnavailable { stream: "stderr" })?;

                let qemu_finished = AtomicBool::new(false);
                let (serial_result, stderr_result) = std::thread::scope(|scope| {
                    let stderr_handle = scope.spawn(move || {
                        let mut captured = String::new();
                        stderr_pipe
                            .read_to_string(&mut captured)
                            .map(|_| captured)
                            .map_err(|io_error| ImageBuilderError::QemuStderrReadFailed {
                                details: io_error.to_string(),
                            })
                    });

                    let boot_keypress_handle = scope.spawn(|| {
                        send_initial_boot_keypresses(monitor_socket_path, &qemu_finished);
                    });

                    let stream_outcome =
                        stream_guest_serial(BufReader::new(stdout_pipe), serial_sink)
                            .map_err(ImageBuilderError::IoError);

                    qemu_finished.store(true, Ordering::Release);
                    drop(boot_keypress_handle.join());

                    let joined_stderr = match stderr_handle.join() {
                        Ok(read_outcome) => read_outcome,
                        Err(_) => Err(ImageBuilderError::QemuStderrReadFailed {
                            details: "QEMU stderr reader thread terminated unexpectedly"
                                .to_string(),
                        }),
                    };

                    (stream_outcome, joined_stderr)
                });

                let exit_status = qemu_child.wait()?;
                serial_result?;
                let stderr_text = stderr_result?;
                Ok((exit_status, stderr_text))
            })();

        if let Err(kill_error) = swtpm_child.kill() {
            tracing::debug!(
                error = %kill_error,
                "Failed to kill swtpm child process"
            );
        }
        if let Err(wait_error) = swtpm_child.wait() {
            tracing::debug!(
                error = %wait_error,
                "Failed to wait for swtpm child process"
            );
        }

        let (exit_status, stderr_text) = qemu_execution_result?;

        (exit_status.success())
            .then_some(())
            .ok_or_else(|| ImageBuilderError::QemuExecutionFailed {
                exit_code: exit_status.code(),
                stderr: stderr_text,
            })
    }

    /// Converts scratch disk to temporary staged golden master and verifies image integrity.
    fn stage_and_verify_temporary_master(
        &self,
        scratch_disk_path: &Path,
        temporary_master_path: &Path,
    ) -> Result<(), ImageBuilderError> {
        self.storage
            .convert_thin_backup(scratch_disk_path, temporary_master_path, None, true)?;

        self.storage
            .check_image(temporary_master_path)
            .map_err(|corruption_error| ImageBuilderError::PromotionIntegrityCheckFailed {
                path: temporary_master_path.to_path_buf(),
                details: corruption_error.to_string(),
            })
    }

    /// Builds a content-addressed golden master image according to the specified image tag and options,
    /// streaming sanitized guest serial output to stderr.
    pub fn build_image(
        &self,
        manifest: &OnehostManifest,
        image_tag: &ImageTagSpecification,
        options: &ImageBuildOptions,
    ) -> Result<ImageBuildOutcome, ImageBuilderError> {
        let mut stderr_sink = io::stderr();
        self.build_image_with_serial_sink(manifest, image_tag, options, &mut stderr_sink)
    }

    /// Builds a content-addressed golden master image, writing sanitized guest serial (`COM1`) lines
    /// to `serial_sink` in real time.
    pub fn build_image_with_serial_sink<W: Write>(
        &self,
        manifest: &OnehostManifest,
        image_tag: &ImageTagSpecification,
        options: &ImageBuildOptions,
        serial_sink: &mut W,
    ) -> Result<ImageBuildOutcome, ImageBuilderError> {
        // 1. Resolve flavor derivation metadata and content hash
        let flavor_config = manifest.flavors.get(&image_tag.flavor).ok_or_else(|| {
            FlavorResolutionError::UnknownFlavor {
                requested_flavor: image_tag.flavor.clone(),
                available_flavors: manifest.flavors.keys().cloned().collect(),
            }
        })?;

        flavor_config
            .oemdrv_path
            .exists()
            .then_some(())
            .ok_or_else(|| ImageBuilderError::OemdrvNotFound {
                path: flavor_config.oemdrv_path.clone(),
            })?;

        let sorted_extra_isos: BTreeMap<&str, &PathBuf> = flavor_config
            .extra_isos
            .iter()
            .map(|(iso_key, iso_path)| (iso_key.as_str(), iso_path))
            .collect();

        sorted_extra_isos
            .iter()
            .try_fold((), |(), (iso_key, iso_path)| {
                iso_path.exists().then_some(()).ok_or_else(|| {
                    ImageBuilderError::ExtraIsoNotFound {
                        key: (*iso_key).to_string(),
                        path: (*iso_path).clone(),
                    }
                })
            })?;

        let content_hash = self
            .storage
            .compute_content_hash(&flavor_config.oemdrv_path, &flavor_config.extra_isos)?;

        let flavor_metadata =
            FlavorDerivationMetadata::new(flavor_config.oemdrv_path.clone(), content_hash)?;

        let golden_master_filename = ContentAddressedImageResolver::resolve_golden_master_filename(
            image_tag,
            &flavor_metadata,
        );

        let destination_master_path = manifest
            .storage
            .depot_store_dir
            .join(&golden_master_filename);

        // 2. Preflight guardrail: check if golden master already exists (immutable store)
        let master_already_exists = self.storage.inspect_image(&destination_master_path).is_ok();
        if master_already_exists && !options.force {
            tracing::info!(
                path = %destination_master_path.display(),
                "Golden master already exists in depot store; skipping build"
            );
            Ok(ImageBuildOutcome::AlreadyExists {
                golden_master_path: destination_master_path,
            })
        } else {
            // 3. Locate required Windows installation ISO
            let win_iso_path = self.resolve_iso_path(manifest, image_tag, options)?;

            let oemdrv_path = &flavor_metadata.oemdrv_nix_store_path;

            // 4. Allocate short-path ephemeral scratch isolation directory (keeps UNIX socket paths < 108 bytes)
            let scratch_workspace = match options.scratch_dir {
                Some(ref custom_directory) => ScratchWorkspace::External(custom_directory.clone()),
                None => ScratchWorkspace::Owned(
                    tempfile::Builder::new()
                        .prefix("onehost-build-")
                        .tempdir()?,
                ),
            };
            let scratch_directory = scratch_workspace.path();

            let scratch_disk_path = scratch_directory.join("build-disk.qcow2");
            let swtpm_directory = scratch_directory.join("swtpm");
            let swtpm_socket_path = swtpm_directory.join("sock");
            let ovmf_vars_path = scratch_directory.join("ovmf-vars.fd");
            let monitor_socket_path = scratch_directory.join("mon.sock");

            std::fs::create_dir_all(scratch_directory)?;

            // 5. Create 64GB ephemeral build disk in scratch directory
            self.storage
                .create_empty_disk(&scratch_disk_path, 64 * 1024 * 1024 * 1024)?;

            let smp_argument = format!(
                "{},sockets=1,cores={},threads=1",
                options.cpu_count, options.cpu_count
            );
            let memory_argument = options.memory_mb.to_string();
            let ovmf_code_argument = format!(
                "if=pflash,format=raw,readonly=on,file={}",
                manifest.storage.ovmf_code.display()
            );
            let ovmf_vars_argument =
                format!("if=pflash,format=raw,file={}", ovmf_vars_path.display());
            let chardev_argument = format!("socket,id=chrtpm,path={}", swtpm_socket_path.display());
            let build_drive_argument = format!(
                "file={},if=virtio,format=qcow2,cache=none",
                scratch_disk_path.display()
            );
            let monitor_argument = format!("unix:{},server,nowait", monitor_socket_path.display());

            let ordered_cdrom_paths: Vec<&Path> = [win_iso_path.as_path(), oemdrv_path.as_path()]
                .into_iter()
                .chain(sorted_extra_isos.values().map(|path| path.as_path()))
                .collect();
            let cdrom_arguments = build_cdrom_arguments(&ordered_cdrom_paths);

            let qemu_arguments: Vec<String> = [
                "-enable-kvm",
                "-machine",
                "q35,smm=on",
                "-global",
                "driver=cfi.pflash01,property=secure,value=on",
                "-cpu",
                "host,hv_relaxed,hv_spinlocks=0x1fff,hv_vapic,hv_time",
                "-smp",
                &smp_argument,
                "-m",
                &memory_argument,
                "-drive",
                &ovmf_code_argument,
                "-drive",
                &ovmf_vars_argument,
                "-chardev",
                &chardev_argument,
                "-tpmdev",
                "emulator,id=tpm0,chardev=chrtpm",
                "-device",
                "tpm-crb,tpmdev=tpm0",
                "-drive",
                &build_drive_argument,
            ]
            .into_iter()
            .map(ToString::to_string)
            .chain(cdrom_arguments)
            .chain(
                [
                    "-net",
                    "nic,model=virtio",
                    "-net",
                    "user",
                    "-monitor",
                    &monitor_argument,
                    "-display",
                    "none",
                    "-serial",
                    "stdio",
                ]
                .into_iter()
                .map(ToString::to_string),
            )
            .collect();

            let temporary_master_filename = format!("{golden_master_filename}.tmp");
            let temporary_master_path = manifest
                .storage
                .depot_store_dir
                .join(temporary_master_filename);

            let build_steps_result = (|| -> Result<(), ImageBuilderError> {
                // 6. Initialize OVMF NVRAM vars in scratch directory
                self.storage
                    .initialize_nvram(&manifest.storage.nvram_template, &ovmf_vars_path)?;

                // 7. Execute headless QEMU installation VM with TPM emulator
                tracing::info!(
                    tag = %image_tag,
                    "Launching headless QEMU builder VM for automated Windows installation"
                );
                self.execute_qemu_with_swtpm(
                    &swtpm_directory,
                    &swtpm_socket_path,
                    &monitor_socket_path,
                    &qemu_arguments,
                    serial_sink,
                )?;

                // 8. Atomic Master Promotion Sequence
                tracing::info!(
                    destination = %temporary_master_path.display(),
                    "Compressing and staging raw build disk to temporary golden master"
                );

                self.stage_and_verify_temporary_master(
                    &scratch_disk_path,
                    &temporary_master_path,
                )
                .inspect_err(|staging_error| {
                    tracing::debug!(
                        path = %temporary_master_path.display(),
                        error = %staging_error,
                        "Temporary master staging or integrity check failed"
                    );
                    if let Err(cleanup_error) = self.storage.delete_image(&temporary_master_path) {
                        tracing::debug!(
                            path = %temporary_master_path.display(),
                            error = %cleanup_error,
                            "Failed to delete temporary master during cleanup"
                        );
                    }
                })?;

                // Atomically rename temporary staged image to final immutable golden master
                self.storage
                    .move_file_safely(&temporary_master_path, &destination_master_path)?;

                // Apply strict read-only permissions (0444)
                self.storage.set_readonly(&destination_master_path)?;

                Ok(())
            })();

            build_steps_result.inspect_err(|build_error| {
                tracing::debug!(
                    path = %scratch_disk_path.display(),
                    error = %build_error,
                    "Build pipeline failed; unlinking scratch build disk"
                );
                if let Err(cleanup_error) = self.storage.delete_image(&scratch_disk_path) {
                    tracing::debug!(
                        path = %scratch_disk_path.display(),
                        error = %cleanup_error,
                        "Failed to delete scratch disk during cleanup"
                    );
                }
            })?;

            self.storage.delete_image(&scratch_disk_path)?;

            let final_inspection = self.storage.inspect_image(&destination_master_path)?;

            tracing::info!(
                path = %destination_master_path.display(),
                size_bytes = final_inspection.actual_size_bytes,
                "Golden master successfully created and promoted to depot store"
            );

            Ok(ImageBuildOutcome::Built {
                golden_master_path: destination_master_path,
                virtual_size_bytes: final_inspection.virtual_size_bytes,
                archive_size_bytes: final_inspection.actual_size_bytes,
            })
        }
    }
}
