use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use thiserror::Error;

use crate::config::model::OnehostManifest;
use crate::image::artifact::{
    BaseImageStoreState, IsoArtifactState, observe_base_image_in_store, observe_iso_artifact,
};
use crate::image::iso_builder::{BaseIsoBuildError, BaseIsoBuildOutcome, BaseIsoBuilder};
use crate::image::qemu::{
    QemuRunnerError, SwtpmConfig, build_ahci_cdrom_arguments, execute_headless_qemu,
    sanitize_terminal_line, stream_prefixed_serial,
};
use crate::image::tag::{
    FlavorResolutionError, ImagePathResolver, ImageTagParseError, ImageTagSpecification,
};
use crate::storage::{QemuImgStorage, StorageError};

/// Serial sentinel emitted by guest provisioning immediately before Sysprep shutdown.
pub const PROVISION_SUCCESS_SENTINEL: &str = "ONEHOST_BUILD_SUCCESS";

/// Serial sentinel prefix emitted by guest provisioning on fatal build failure.
pub const PROVISION_FAILURE_SENTINEL_PREFIX: &str = "ONEHOST_BUILD_FAILED:";

/// Configuration options controlling the Stage 2 base image build process.
#[derive(Debug, Clone)]
pub struct ImageBuildOptions {
    pub scratch_dir: Option<PathBuf>,
    pub iso_path: Option<PathBuf>,
    pub memory_mb: u32,
    pub cpu_count: u32,
}

impl Default for ImageBuildOptions {
    fn default() -> Self {
        Self {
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
        "No Windows installation ISO declared in manifest.isos for release tuple '{release_tuple}'. Available ISOs: {available_isos:?}"
    )]
    IsoNotDeclared {
        release_tuple: String,
        available_isos: Vec<String>,
    },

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

    #[error("Guest provisioning failed: {details}")]
    ProvisioningFailed { details: String },

    #[error("Base installation ISO build failed: {0}")]
    BaseIsoBuildError(#[from] BaseIsoBuildError),

    #[error("Storage error during image build: {0}")]
    StorageError(#[from] StorageError),

    #[error("I/O error during image build: {0}")]
    IoError(#[from] io::Error),
}

impl From<QemuRunnerError> for ImageBuilderError {
    fn from(error: QemuRunnerError) -> Self {
        match error {
            QemuRunnerError::SwtpmError { details } => Self::SwtpmError { details },
            QemuRunnerError::ExecutionFailed { exit_code, stderr } => {
                Self::QemuExecutionFailed { exit_code, stderr }
            }
            QemuRunnerError::StreamUnavailable { stream, .. } => {
                Self::QemuStreamUnavailable { stream }
            }
            QemuRunnerError::StreamReadFailed { details, .. } => {
                Self::QemuStderrReadFailed { details }
            }
            QemuRunnerError::IoError(io_error) => Self::IoError(io_error),
        }
    }
}

/// Pure sanitizer stripping ANSI CSI/OSC/ESC terminal reset sequences and control characters
/// from a guest serial (`COM1`) line so host terminal state cannot be corrupted.
pub fn sanitize_guest_serial_line(raw_line: &str) -> String {
    sanitize_terminal_line(raw_line)
}

/// Streams guest serial lines in real time to `writer`, tolerating arbitrary non-UTF-8 firmware/BIOS
/// bytes via lossy UTF-8 decoding, sanitizing escape sequences, and prefixing each non-empty line with `[guest-serial] `.
pub fn stream_guest_serial<R: BufRead, W: Write>(reader: R, writer: &mut W) -> io::Result<()> {
    stream_prefixed_serial(reader, "[guest-serial]", writer)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProvisioningSentinelState {
    Unseen,
    Succeeded,
    Failed(String),
}

/// Pure verifier ensuring the guest serial stream recorded `ONEHOST_BUILD_SUCCESS`
/// with no subsequent `ONEHOST_BUILD_FAILED:` marker.
pub fn verify_provisioning_serial_log(captured_serial: &str) -> Result<(), ImageBuilderError> {
    let final_state =
        captured_serial
            .lines()
            .fold(ProvisioningSentinelState::Unseen, |state, line| {
                if let Some(reason_index) = line.find(PROVISION_FAILURE_SENTINEL_PREFIX) {
                    let reason = line[reason_index + PROVISION_FAILURE_SENTINEL_PREFIX.len()..]
                        .trim()
                        .to_string();
                    let details = if reason.is_empty() {
                        "Guest provisioning reported failure".to_string()
                    } else {
                        reason
                    };
                    ProvisioningSentinelState::Failed(details)
                } else if line.contains(PROVISION_SUCCESS_SENTINEL) {
                    ProvisioningSentinelState::Succeeded
                } else {
                    state
                }
            });

    match final_state {
        ProvisioningSentinelState::Succeeded => Ok(()),
        ProvisioningSentinelState::Failed(details) => {
            Err(ImageBuilderError::ProvisioningFailed { details })
        }
        ProvisioningSentinelState::Unseen => Err(ImageBuilderError::ProvisioningFailed {
            details: format!(
                "QEMU exited without emitting '{PROVISION_SUCCESS_SENTINEL}' sentinel on guest serial"
            ),
        }),
    }
}

struct SerialTeeWriter<'a, W: Write> {
    downstream: &'a mut W,
    captured: Vec<u8>,
}

impl<'a, W: Write> SerialTeeWriter<'a, W> {
    fn new(downstream: &'a mut W) -> Self {
        Self {
            downstream,
            captured: Vec::new(),
        }
    }

    fn captured_utf8_lossy(&self) -> String {
        String::from_utf8_lossy(&self.captured).into_owned()
    }
}

impl<W: Write> Write for SerialTeeWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.downstream.write(buf)?;
        self.captured.extend_from_slice(&buf[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.downstream.flush()
    }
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

/// Orchestrates unattended installation of Windows golden master images using headless QEMU, swtpm, and OEMDRV media.
#[derive(Debug, Clone)]
pub struct ImageBuilder<'a> {
    pub storage: &'a QemuImgStorage,
    pub swtpm_binary_path: PathBuf,
    pub qemu_binary_path: PathBuf,
    pub base_iso_builder: Option<BaseIsoBuilder<'a>>,
}

impl<'a> ImageBuilder<'a> {
    /// Creates a new ImageBuilder instance.
    pub fn new(storage: &'a QemuImgStorage) -> Self {
        Self {
            storage,
            swtpm_binary_path: PathBuf::from("swtpm"),
            qemu_binary_path: PathBuf::from("qemu-system-x86_64"),
            base_iso_builder: None,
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

    /// Functional builder: enables Stage 1 `BaseIsoBuilder` when the base ISO is missing from depot.
    pub fn with_base_iso_builder(self, base_iso_builder: BaseIsoBuilder<'a>) -> Self {
        Self {
            base_iso_builder: Some(base_iso_builder),
            ..self
        }
    }

    /// Resolves the Windows installation ISO path from `manifest.isos`, invoking `BaseIsoBuilder`
    /// when configured and missing.
    fn resolve_iso_path(
        &self,
        manifest: &OnehostManifest,
        image_tag: &ImageTagSpecification,
        options: &ImageBuildOptions,
    ) -> Result<PathBuf, ImageBuilderError> {
        let release_tuple = image_tag.release_tuple();
        if let Some(ref explicit_iso_path) = options.iso_path {
            let iso_exists = matches!(
                observe_iso_artifact(explicit_iso_path),
                IsoArtifactState::Present(_)
            );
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
            let iso_tag = manifest.resolve_iso_for_image(image_tag).ok_or_else(|| {
                let available_isos: Vec<String> = manifest
                    .isos
                    .iter()
                    .map(ToString::to_string)
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect();
                ImageBuilderError::IsoNotDeclared {
                    release_tuple: release_tuple.clone(),
                    available_isos,
                }
            })?;

            let candidate_path =
                ImagePathResolver::resolve_depot_iso_path(&manifest.storage.depot_iso_dir, iso_tag);

            match observe_iso_artifact(&candidate_path) {
                IsoArtifactState::Present(present) => Ok(present.iso_path),
                IsoArtifactState::Absent(_) => {
                    if let Some(ref iso_builder) = self.base_iso_builder {
                        match iso_builder.ensure_iso(&manifest.storage, iso_tag)? {
                            BaseIsoBuildOutcome::AlreadyExists { iso_path }
                            | BaseIsoBuildOutcome::Built { iso_path } => Ok(iso_path),
                        }
                    } else {
                        Err(ImageBuilderError::IsoNotFound {
                            iso_directory: manifest.storage.depot_iso_dir.clone(),
                            release_tuple: iso_tag.to_string(),
                        })
                    }
                }
            }
        }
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
            .map_err(
                |corruption_error| ImageBuilderError::PromotionIntegrityCheckFailed {
                    path: temporary_master_path.to_path_buf(),
                    details: corruption_error.to_string(),
                },
            )
    }

    /// Builds a base image according to the specified image tag and options,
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

    /// Builds a base image, writing sanitized guest serial (`COM1`) lines
    /// to `serial_sink` in real time.
    pub fn build_image_with_serial_sink<W: Write>(
        &self,
        manifest: &OnehostManifest,
        image_tag: &ImageTagSpecification,
        options: &ImageBuildOptions,
        serial_sink: &mut W,
    ) -> Result<ImageBuildOutcome, ImageBuilderError> {
        // 1. Resolve flavor derivation metadata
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
                iso_path
                    .exists()
                    .then_some(())
                    .ok_or_else(|| ImageBuilderError::ExtraIsoNotFound {
                        key: (*iso_key).to_string(),
                        path: (*iso_path).clone(),
                    })
            })?;

        let golden_master_filename = ImagePathResolver::resolve_base_image_filename(image_tag);

        let destination_master_path = manifest
            .storage
            .depot_store_dir
            .join(&golden_master_filename);

        // 2. Preflight guardrail: observe depot store state (immutable store)
        match observe_base_image_in_store(self.storage, &destination_master_path) {
            BaseImageStoreState::InStore(in_store) => {
                tracing::info!(
                    path = %in_store.store_path.display(),
                    "Golden master already exists in depot store; skipping build"
                );
                Ok(ImageBuildOutcome::AlreadyExists {
                    golden_master_path: in_store.store_path,
                })
            }
            BaseImageStoreState::Absent(absent) => {
                let destination_master_path = absent.store_path;
                // 3. Locate required Windows installation ISO (Stage 1 builds and cleans its own scratch before returning)
                let win_iso_path = self.resolve_iso_path(manifest, image_tag, options)?;

                let oemdrv_path = &flavor_config.oemdrv_path;

                // 4. Allocate short-path ephemeral scratch isolation directory (keeps UNIX socket paths < 108 bytes)
                let scratch_workspace = match options.scratch_dir {
                    Some(ref custom_directory) => {
                        ScratchWorkspace::External(custom_directory.clone())
                    }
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
                let chardev_argument =
                    format!("socket,id=chrtpm,path={}", swtpm_socket_path.display());
                let build_drive_argument = format!(
                    "file={},if=virtio,format=qcow2,cache=none",
                    scratch_disk_path.display()
                );
                let monitor_argument =
                    format!("unix:{},server,nowait", monitor_socket_path.display());

                let ordered_cdrom_paths: Vec<&Path> =
                    [win_iso_path.as_path(), oemdrv_path.as_path()]
                        .into_iter()
                        .chain(sorted_extra_isos.values().map(|path| path.as_path()))
                        .collect();
                let cdrom_arguments = build_ahci_cdrom_arguments(&ordered_cdrom_paths, 0);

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
                    let swtpm_config = SwtpmConfig {
                        binary_path: &self.swtpm_binary_path,
                        state_directory: &swtpm_directory,
                        socket_path: &swtpm_socket_path,
                    };
                    let mut tee_sink = SerialTeeWriter::new(serial_sink);
                    execute_headless_qemu(
                        &self.qemu_binary_path,
                        &qemu_arguments,
                        &monitor_socket_path,
                        "[guest-serial]",
                        Some(swtpm_config),
                        &mut tee_sink,
                    )?;

                    verify_provisioning_serial_log(&tee_sink.captured_utf8_lossy())?;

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
                        if let Err(cleanup_error) =
                            self.storage.delete_image(&temporary_master_path)
                        {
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
}
