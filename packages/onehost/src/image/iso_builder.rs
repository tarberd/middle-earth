use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use thiserror::Error;

use crate::config::model::StorageDirectoriesConfiguration;
use crate::image::artifact::{IsoAbsent, IsoArtifactState, IsoPresent, observe_iso_artifact};
use crate::image::qemu::{
    QemuRunnerError, build_ahci_cdrom_arguments, execute_headless_qemu, run_streaming_command,
};
use crate::image::tag::{ImagePathResolver, IsoTagSpecification};
use crate::image::uup::{
    UupPackageFetchError, UupPackageFetcher, is_non_empty_file, link_or_copy_file,
};
use crate::storage::{QemuImgStorage, StorageError};

/// Outcome of ensuring a canonical Release Tuple Windows installation ISO exists in the depot cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaseIsoBuildOutcome {
    AlreadyExists { iso_path: PathBuf },
    Built { iso_path: PathBuf },
}

/// Metadata emitted by `uup-converter` (`UUP_PREPARE_ONLY=1`) describing the prepared `ISODIR`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UupPreparedMetadata {
    pub iso_label: String,
    pub arch: String,
    pub edition_id: String,
    pub edition_name: String,
}

/// Enumerates errors that can occur while building and promoting a Windows base installation ISO.
#[derive(Debug, Error)]
pub enum BaseIsoBuildError {
    #[error("UUP package fetch failed: {0}")]
    UupPackageFetchError(#[from] UupPackageFetchError),

    #[error("UUP ISO preparation via uup-converter failed (exit code {exit_code:?}): {stderr}")]
    ConverterFailed {
        exit_code: Option<i32>,
        stderr: String,
    },

    #[error("Prepared UUP metadata file '{path}' is missing or invalid: {details}")]
    InvalidUupMetadata { path: PathBuf, details: String },

    #[error(
        "Failed to inspect or extract Setup Dynamic Update '{path}' via cabextract (exit code {exit_code:?}): {stderr}"
    )]
    CabextractFailed {
        path: PathBuf,
        exit_code: Option<i32>,
        stderr: String,
    },

    #[error("wimlib-imagex operation '{operation}' failed (exit code {exit_code:?}): {stderr}")]
    WimlibFailed {
        operation: String,
        exit_code: Option<i32>,
        stderr: String,
    },

    #[error("mkisofs ISO mastering failed (exit code {exit_code:?}): {stderr}")]
    MkisofsFailed {
        exit_code: Option<i32>,
        stderr: String,
    },

    #[error("Headless WinPE offline DISM slipstreaming failed: {details}")]
    WinPeSlipstreamFailed { details: String },

    #[error(
        "Failed to extract slipstreamed install.wim via 7z (exit code {exit_code:?}): {stderr}"
    )]
    SlipstreamExtractionFailed {
        exit_code: Option<i32>,
        stderr: String,
    },

    #[error("Headless QEMU execution error during ISO build: {0}")]
    QemuError(#[from] QemuRunnerError),

    #[error("Generated ISO at '{path}' failed ISO 9660/UDF signature verification: {details}")]
    InvalidIsoArchive { path: PathBuf, details: String },

    #[error("Storage error during base ISO promotion: {0}")]
    StorageError(#[from] StorageError),

    #[error("I/O error during base ISO build: {0}")]
    IoError(#[from] io::Error),
}

/// Verifies that a file contains a valid ISO 9660 (`CD001`) or UDF (`BEA01`) volume descriptor
/// signature at byte offset `0x8001` (sector 16 + 1).
pub fn verify_iso_signature(iso_path: &Path) -> Result<(), BaseIsoBuildError> {
    const ISO_DESCRIPTOR_MAGIC_OFFSET: u64 = 0x8001;
    let mut file = File::open(iso_path)?;
    file.seek(SeekFrom::Start(ISO_DESCRIPTOR_MAGIC_OFFSET))
        .map_err(|io_error| BaseIsoBuildError::InvalidIsoArchive {
            path: iso_path.to_path_buf(),
            details: format!("ISO shorter than primary volume descriptor header: {io_error}"),
        })?;

    let mut signature = [0u8; 5];
    file.read_exact(&mut signature)
        .map_err(|io_error| BaseIsoBuildError::InvalidIsoArchive {
            path: iso_path.to_path_buf(),
            details: format!("Failed to read ISO 9660/UDF volume descriptor signature: {io_error}"),
        })?;

    let is_valid_signature = &signature == b"CD001" || &signature == b"BEA01";
    is_valid_signature
        .then_some(())
        .ok_or_else(|| BaseIsoBuildError::InvalidIsoArchive {
            path: iso_path.to_path_buf(),
            details: format!(
                "Expected 'CD001' (ISO 9660) or 'BEA01' (UDF) at 0x8001, found {:?}",
                String::from_utf8_lossy(&signature)
            ),
        })
}

/// Pure parser reading `uup-meta.env` emitted by `uup-converter` in `UUP_PREPARE_ONLY=1` mode.
pub fn parse_uup_metadata_env(
    contents: &str,
    metadata_path: &Path,
) -> Result<UupPreparedMetadata, BaseIsoBuildError> {
    let find_required = |key: &str| -> Result<String, BaseIsoBuildError> {
        contents
            .lines()
            .find_map(|line| line.trim().strip_prefix(&format!("{key}=")))
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| BaseIsoBuildError::InvalidUupMetadata {
                path: metadata_path.to_path_buf(),
                details: format!("Missing required key '{key}'"),
            })
    };

    Ok(UupPreparedMetadata {
        iso_label: find_required("ISO_LABEL")?,
        arch: find_required("ARCH")?,
        edition_id: find_required("EDITION_ID")?,
        edition_name: find_required("EDITION_NAME")?,
    })
}

/// Pure predicate matching UUP update package filenames (`*.msu`, `*windows1*-kb*.cab`, `ssu-*.cab`).
pub fn is_uup_update_filename(filename: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    lower.ends_with(".msu")
        || (lower.ends_with(".cab")
            && (lower.starts_with("ssu-") || (lower.contains("windows1") && lower.contains("-kb"))))
}

/// Pure deterministic ordering for offline WinPE DISM update integration:
/// `ssu-*.cab` first, then `*.msu` sorted alphabetically (checkpoint CU before LCU),
/// then `*.cab` sorted alphabetically (enablement / .NET / WinRE SafeOS).
pub fn sort_winpe_update_filenames(filenames: &[String]) -> Vec<String> {
    let mut sorted = filenames.to_vec();
    sorted.sort_by(|left, right| {
        let priority = |name: &str| -> u8 {
            let lower = name.to_ascii_lowercase();
            if lower.starts_with("ssu-") && lower.ends_with(".cab") {
                0
            } else if lower.ends_with(".msu") {
                1
            } else {
                2
            }
        };
        priority(left)
            .cmp(&priority(right))
            .then_with(|| left.to_ascii_lowercase().cmp(&right.to_ascii_lowercase()))
    });
    sorted
}

/// Pure generator producing the WinPE `startnet.cmd` script that applies UUP updates offline to
/// `install.wim` (and `winre.wim` for SafeOS `.cab`s), cleans up superseded WinSxS components with
/// `/StartComponentCleanup /ResetBase`, and captures the updated `W:\install.wim`.
pub fn generate_winpe_slipstream_script(update_filenames: &[String], edition_name: &str) -> String {
    let ordered_updates = sort_winpe_update_filenames(update_filenames);
    let sanitized_edition_name = edition_name.replace('"', "");

    let update_commands: String = ordered_updates
        .iter()
        .map(|filename| {
            let is_cab = filename.to_ascii_lowercase().ends_with(".cab");
            if is_cab {
                format!(
                    concat!(
                        "echo --^> DISM Add-Package (OS): {name} > COM1\r\n",
                        "copy /y %PAYLOAD_DRV%\\uup-updates\\{name} W:\\upd\\{name} > nul 2>&1\r\n",
                        "dism /Image:W:\\os /Add-Package /PackagePath:W:\\upd\\{name} /ScratchDir:W:\\scratch > COM1 2>&1\r\n",
                        "set RC=!errorlevel!\r\n",
                        "del /f /q W:\\upd\\{name} > nul 2>&1\r\n",
                        "echo --^> Exit code for {name}: !RC! > COM1\r\n",
                        "if \"!RC!\"==\"-2146498530\" set WINRE_CABS=!WINRE_CABS! {name}\r\n",
                        "if \"!RC!\"==\"2148468766\" set WINRE_CABS=!WINRE_CABS! {name}\r\n",
                        "if not \"!RC!\"==\"0\" if not \"!RC!\"==\"3010\" if not \"!RC!\"==\"-2146498530\" if not \"!RC!\"==\"2148468766\" (\r\n",
                        "  echo [ERROR] DISM Add-Package failed for {name} with !RC! > COM1\r\n",
                        "  findstr /i \"Error 0x8007 0x800f\" X:\\Windows\\Logs\\DISM\\dism.log > COM1 2>&1\r\n",
                        "  wpeutil shutdown\r\n",
                        "  exit /b 1\r\n",
                        ")\r\n",
                    ),
                    name = filename
                )
            } else {
                format!(
                    concat!(
                        "echo --^> DISM Add-Package (OS): {name} > COM1\r\n",
                        "copy /y %PAYLOAD_DRV%\\uup-updates\\{name} W:\\upd\\{name} > nul 2>&1\r\n",
                        "dism /Image:W:\\os /Add-Package /PackagePath:W:\\upd\\{name} /ScratchDir:W:\\scratch > COM1 2>&1\r\n",
                        "set RC=!errorlevel!\r\n",
                        "del /f /q W:\\upd\\{name} > nul 2>&1\r\n",
                        "echo --^> Exit code for {name}: !RC! > COM1\r\n",
                        "if not \"!RC!\"==\"0\" if not \"!RC!\"==\"3010\" if not \"!RC!\"==\"-2146498530\" if not \"!RC!\"==\"2148468766\" (\r\n",
                        "  echo [ERROR] DISM Add-Package failed for {name} with !RC! > COM1\r\n",
                        "  findstr /i \"Error 0x8007 0x800f\" X:\\Windows\\Logs\\DISM\\dism.log > COM1 2>&1\r\n",
                        "  wpeutil shutdown\r\n",
                        "  exit /b 1\r\n",
                        ")\r\n",
                    ),
                    name = filename
                )
            }
        })
        .collect();

    format!(
        concat!(
            "@echo off\r\n",
            "setlocal EnableDelayedExpansion\r\n",
            "set SystemRoot=X:\\Windows\r\n",
            "set PATH=X:\\Windows\\System32;X:\\Windows;%PATH%\r\n",
            "reg add \"HKLM\\SYSTEM\\CurrentControlSet\\Enum\\ACPI\\PNP0501\\1\\Device Parameters\" /v PortName /t REG_SZ /d COM1 /f > nul 2>&1\r\n",
            "pnputil /restart-device \"ACPI\\PNP0501\\1\" > nul 2>&1\r\n",
            "mode COM1: baud=115200 parity=n data=8 stop=1 > nul 2>&1\r\n",
            "echo ==^> [0/6] Initializing WinPE scratch disk W:... > COM1\r\n",
            "diskpart /s X:\\Windows\\System32\\diskpart.txt > COM1 2>&1\r\n",
            "if errorlevel 1 (\r\n",
            "  echo [ERROR] diskpart failed > COM1\r\n",
            "  wpeutil shutdown\r\n",
            "  exit /b 1\r\n",
            ")\r\n",
            "set PAYLOAD_DRV=\r\n",
            "for %%d in (C D E F G H I J) do (\r\n",
            "  if exist %%d:\\sources\\install.wim if exist %%d:\\uup-updates (\r\n",
            "    set PAYLOAD_DRV=%%d:\r\n",
            "  )\r\n",
            ")\r\n",
            "if \"%PAYLOAD_DRV%\"==\"\" (\r\n",
            "  echo [ERROR] Could not locate payload CD drive containing sources\\install.wim and uup-updates > COM1\r\n",
            "  wpeutil shutdown\r\n",
            "  exit /b 1\r\n",
            ")\r\n",
            "echo --^> Payload drive detected: %PAYLOAD_DRV% > COM1\r\n",
            "mkdir W:\\os W:\\scratch W:\\winre W:\\upd\r\n",
            "echo ==^> [1/6] Applying base install.wim Index 1 to W:\\os... > COM1\r\n",
            "dism /Apply-Image /ImageFile:%PAYLOAD_DRV%\\sources\\install.wim /Index:1 /ApplyDir:W:\\os /ScratchDir:W:\\scratch > COM1 2>&1\r\n",
            "if errorlevel 1 (\r\n",
            "  echo [ERROR] DISM Apply-Image failed with !errorlevel! > COM1\r\n",
            "  wpeutil shutdown\r\n",
            "  exit /b 1\r\n",
            ")\r\n",
            "echo ==^> [2/6] Integrating UUP updates offline via DISM... > COM1\r\n",
            "set WINRE_CABS=\r\n",
            "{updates}",
            "if \"!WINRE_CABS!\"==\"\" goto :skip_winre\r\n",
            "if not exist W:\\os\\Windows\\System32\\Recovery\\winre.wim goto :skip_winre\r\n",
            "echo ==^> [3/6] Integrating SafeOS updates into winre.wim... > COM1\r\n",
            "dism /Apply-Image /ImageFile:W:\\os\\Windows\\System32\\Recovery\\winre.wim /Index:1 /ApplyDir:W:\\winre /ScratchDir:W:\\scratch > COM1 2>&1\r\n",
            "if errorlevel 1 goto :skip_winre\r\n",
            "for %%c in (!WINRE_CABS!) do (\r\n",
            "  echo --^> DISM Add-Package WinRE: %%c > COM1\r\n",
            "  copy /y %PAYLOAD_DRV%\\uup-updates\\%%c W:\\upd\\%%c > nul 2>&1\r\n",
            "  dism /Image:W:\\winre /Add-Package /PackagePath:W:\\upd\\%%c /ScratchDir:W:\\scratch > COM1 2>&1\r\n",
            "  echo --^> WinRE exit code for %%c: !errorlevel! > COM1\r\n",
            "  del /f /q W:\\upd\\%%c > nul 2>&1\r\n",
            ")\r\n",
            "dism /Image:W:\\winre /Cleanup-Image /StartComponentCleanup /ResetBase /ScratchDir:W:\\scratch > COM1 2>&1\r\n",
            "dism /Capture-Image /ImageFile:W:\\winre.new.wim /CaptureDir:W:\\winre /Name:\"Windows Recovery Environment\" /Compress:max /Bootable /ScratchDir:W:\\scratch > COM1 2>&1\r\n",
            "if errorlevel 1 (\r\n",
            "  echo [ERROR] DISM Capture-Image for winre.wim failed with !errorlevel! > COM1\r\n",
            "  del /f /q W:\\winre.new.wim > nul 2>&1\r\n",
            "  wpeutil shutdown\r\n",
            "  exit /b 1\r\n",
            ")\r\n",
            "attrib -s -h -r W:\\os\\Windows\\System32\\Recovery\\winre.wim > nul 2>&1\r\n",
            "move /y W:\\winre.new.wim W:\\os\\Windows\\System32\\Recovery\\winre.wim > nul\r\n",
            "if errorlevel 1 (\r\n",
            "  echo [ERROR] Failed to replace winre.wim with recaptured image > COM1\r\n",
            "  wpeutil shutdown\r\n",
            "  exit /b 1\r\n",
            ")\r\n",
            "attrib +s +h W:\\os\\Windows\\System32\\Recovery\\winre.wim > nul 2>&1\r\n",
            ":skip_winre\r\n",
            "rmdir /s /q W:\\winre 2>nul\r\n",
            "rmdir /s /q W:\\upd 2>nul\r\n",
            "echo ==^> [4/6] Running StartComponentCleanup /ResetBase on W:\\os... > COM1\r\n",
            "dism /Image:W:\\os /Cleanup-Image /StartComponentCleanup /ResetBase /ScratchDir:W:\\scratch > COM1 2>&1\r\n",
            "echo ==^> [5/6] Inspecting updated offline OS build... > COM1\r\n",
            "reg load HKLM\\OFFLINE_SW W:\\os\\Windows\\System32\\config\\SOFTWARE > nul 2>&1\r\n",
            "reg query \"HKLM\\OFFLINE_SW\\Microsoft\\Windows NT\\CurrentVersion\" /v DisplayVersion > COM1 2>&1\r\n",
            "reg query \"HKLM\\OFFLINE_SW\\Microsoft\\Windows NT\\CurrentVersion\" /v CurrentBuild > COM1 2>&1\r\n",
            "reg query \"HKLM\\OFFLINE_SW\\Microsoft\\Windows NT\\CurrentVersion\" /v UBR > COM1 2>&1\r\n",
            "reg unload HKLM\\OFFLINE_SW > nul 2>&1\r\n",
            "echo ==^> [6/6] Capturing updated W:\\os into W:\\install.wim... > COM1\r\n",
            "dism /Capture-Image /ImageFile:W:\\install.wim /CaptureDir:W:\\os /Name:\"{edition}\" /Compress:none /ScratchDir:W:\\scratch > COM1 2>&1\r\n",
            "if errorlevel 1 (\r\n",
            "  echo [ERROR] DISM Capture-Image failed with !errorlevel! > COM1\r\n",
            "  wpeutil shutdown\r\n",
            "  exit /b 1\r\n",
            ")\r\n",
            "echo OK > W:\\slipstream.ok\r\n",
            "echo ==^> WinPE offline slipstreaming complete. Shutting down... > COM1\r\n",
            "wpeutil shutdown\r\n",
        ),
        updates = update_commands,
        edition = sanitized_edition_name,
    )
}

const WINPE_SHELL_INI: &str = concat!(
    "[LaunchApps]\r\n",
    "X:\\Windows\\System32\\cmd.exe, \"/c X:\\Windows\\System32\\slipstream.cmd\"\r\n",
);

const WINPE_DISKPART_SCRIPT: &str = concat!(
    "select disk 0\r\n",
    "clean\r\n",
    "create partition primary\r\n",
    "format fs=ntfs quick label=WORK\r\n",
    "assign letter=W\r\n",
    "exit\r\n",
);

/// Builds canonical, fully-updated standalone Windows installation ISOs and promotes them atomically
/// into `depot_iso_dir`. Delegates raw UUP package fetching/caching strictly to `UupPackageFetcher`
/// and shares headless QEMU execution primitives with `ImageBuilder`.
#[derive(Debug, Clone)]
pub struct BaseIsoBuilder<'a> {
    pub storage: &'a QemuImgStorage,
    pub package_fetcher: UupPackageFetcher<'a>,
    pub converter_binary_path: PathBuf,
    pub cabextract_binary_path: PathBuf,
    pub wimlib_binary_path: PathBuf,
    pub mkisofs_binary_path: PathBuf,
    pub sevenzip_binary_path: PathBuf,
    pub qemu_binary_path: PathBuf,
    pub scratch_parent_dir: Option<PathBuf>,
    pub winpe_memory_mb: u32,
    pub winpe_cpu_count: u32,
}

impl<'a> BaseIsoBuilder<'a> {
    /// Creates a new `BaseIsoBuilder` with default Nix-wrapped binaries on `PATH`.
    pub fn new(storage: &'a QemuImgStorage) -> Self {
        Self {
            storage,
            package_fetcher: UupPackageFetcher::new(storage),
            converter_binary_path: PathBuf::from("uup-converter"),
            cabextract_binary_path: PathBuf::from("cabextract"),
            wimlib_binary_path: PathBuf::from("wimlib-imagex"),
            mkisofs_binary_path: PathBuf::from("mkisofs"),
            sevenzip_binary_path: PathBuf::from("7z"),
            qemu_binary_path: PathBuf::from("qemu-system-x86_64"),
            scratch_parent_dir: None,
            winpe_memory_mb: 16384,
            winpe_cpu_count: 16,
        }
    }

    /// Functional builder: configures a custom `UupPackageFetcher`.
    pub fn with_package_fetcher(self, package_fetcher: UupPackageFetcher<'a>) -> Self {
        Self {
            package_fetcher,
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

    /// Functional builder: configures a custom `cabextract` binary path.
    pub fn with_cabextract_binary(self, binary: impl Into<PathBuf>) -> Self {
        Self {
            cabextract_binary_path: binary.into(),
            ..self
        }
    }

    /// Functional builder: configures a custom `wimlib-imagex` binary path.
    pub fn with_wimlib_binary(self, binary: impl Into<PathBuf>) -> Self {
        Self {
            wimlib_binary_path: binary.into(),
            ..self
        }
    }

    /// Functional builder: configures a custom `mkisofs` binary path.
    pub fn with_mkisofs_binary(self, binary: impl Into<PathBuf>) -> Self {
        Self {
            mkisofs_binary_path: binary.into(),
            ..self
        }
    }

    /// Functional builder: configures a custom `7z` binary path.
    pub fn with_sevenzip_binary(self, binary: impl Into<PathBuf>) -> Self {
        Self {
            sevenzip_binary_path: binary.into(),
            ..self
        }
    }

    /// Functional builder: configures a custom `qemu-system-x86_64` binary path.
    pub fn with_qemu_binary(self, binary: impl Into<PathBuf>) -> Self {
        Self {
            qemu_binary_path: binary.into(),
            ..self
        }
    }

    /// Functional builder: configures the parent directory for ephemeral Stage 1 scratch workspaces.
    pub fn with_scratch_parent_dir(self, directory: impl Into<PathBuf>) -> Self {
        Self {
            scratch_parent_dir: Some(directory.into()),
            ..self
        }
    }

    /// Ensures `<depot_iso_dir>/<uup_id>-<edition>-<language>-r<iso_rev>.iso` exists, streaming live progress
    /// to stderr when building missing installation media.
    pub fn ensure_iso(
        &self,
        storage_config: &StorageDirectoriesConfiguration,
        iso_tag: &IsoTagSpecification,
    ) -> Result<BaseIsoBuildOutcome, BaseIsoBuildError> {
        let mut stderr_sink = io::stderr();
        self.ensure_iso_with_progress_sink(storage_config, iso_tag, &mut stderr_sink)
    }

    /// Ensures `<depot_iso_dir>/<uup_id>-<edition>-<language>-r<iso_rev>.iso` exists, streaming sanitized
    /// `[uup]` and `[uup-dism]` lines to `progress_sink`.
    pub fn ensure_iso_with_progress_sink<W: Write + Send>(
        &self,
        storage_config: &StorageDirectoriesConfiguration,
        iso_tag: &IsoTagSpecification,
        progress_sink: &mut W,
    ) -> Result<BaseIsoBuildOutcome, BaseIsoBuildError> {
        let final_iso_path =
            ImagePathResolver::resolve_depot_iso_path(&storage_config.depot_iso_dir, iso_tag);

        match observe_iso_artifact(&final_iso_path) {
            IsoArtifactState::Present(present) => {
                tracing::info!(
                    path = %present.iso_path.display(),
                    "Windows installation ISO already cached in depot"
                );
                Ok(BaseIsoBuildOutcome::AlreadyExists {
                    iso_path: present.iso_path,
                })
            }
            IsoArtifactState::Absent(absent) => {
                let promoted =
                    self.promote_absent_iso(absent, storage_config, iso_tag, progress_sink)?;
                Ok(BaseIsoBuildOutcome::Built {
                    iso_path: promoted.iso_path,
                })
            }
        }
    }

    fn promote_absent_iso<W: Write + Send>(
        &self,
        absent: IsoAbsent,
        storage_config: &StorageDirectoriesConfiguration,
        iso_tag: &IsoTagSpecification,
        progress_sink: &mut W,
    ) -> Result<IsoPresent, BaseIsoBuildError> {
        match self.build_and_promote_iso(storage_config, iso_tag, absent.iso_path, progress_sink)? {
            BaseIsoBuildOutcome::Built { iso_path }
            | BaseIsoBuildOutcome::AlreadyExists { iso_path } => Ok(IsoPresent { iso_path }),
        }
    }

    fn build_and_promote_iso<W: Write + Send>(
        &self,
        storage_config: &StorageDirectoriesConfiguration,
        iso_tag: &IsoTagSpecification,
        final_iso_path: PathBuf,
        progress_sink: &mut W,
    ) -> Result<BaseIsoBuildOutcome, BaseIsoBuildError> {
        let scratch_workspace = match self.scratch_parent_dir {
            Some(ref parent_dir) => {
                fs::create_dir_all(parent_dir)?;
                tempfile::Builder::new()
                    .prefix("onehost-iso-")
                    .tempdir_in(parent_dir)?
            }
            None => tempfile::Builder::new().prefix("onehost-iso-").tempdir()?,
        };
        let scratch_path = scratch_workspace.path();
        let uups_dir = scratch_path.join("UUPs");
        let isodir_path = scratch_path.join("ISODIR");

        // 1. Materialize hermetic UUP packages via UupPackageFetcher (reusing SHA-1 cache)
        let materialized =
            self.package_fetcher
                .materialize_packages(iso_tag, &uups_dir, progress_sink)?;

        // 2. Run uup-converter in UUP_PREPARE_ONLY=1 mode to assemble ISODIR/
        tracing::info!(
            tag = %iso_tag,
            "Assembling seed Windows ISODIR via uup-converter"
        );
        let mut converter_command = Command::new(&self.converter_binary_path);
        converter_command
            .args(["wim", "UUPs", "0"])
            .env("UUP_PREPARE_ONLY", "1")
            .current_dir(scratch_path);

        let (converter_status, converter_stderr) = run_streaming_command(
            &mut converter_command,
            "uup-converter",
            "[uup]",
            progress_sink,
        )?;
        (converter_status.success()).then_some(()).ok_or_else(|| {
            BaseIsoBuildError::ConverterFailed {
                exit_code: converter_status.code(),
                stderr: converter_stderr,
            }
        })?;

        let metadata_path = scratch_path.join("uup-meta.env");
        let metadata_contents = fs::read_to_string(&metadata_path).map_err(|io_error| {
            BaseIsoBuildError::InvalidUupMetadata {
                path: metadata_path.clone(),
                details: io_error.to_string(),
            }
        })?;
        let prepared_metadata = parse_uup_metadata_env(&metadata_contents, &metadata_path)?;

        // 3. Discover and classify UUP updates (Setup DU vs offline DISM updates)
        let update_filenames: Vec<String> = materialized
            .entries
            .iter()
            .map(|entry| entry.output_filename.clone())
            .filter(|filename| is_uup_update_filename(filename))
            .collect();

        let (setup_du_cabs, winpe_updates) =
            self.classify_update_packages(&uups_dir, &update_filenames)?;

        // 3a. Apply Setup Dynamic Updates (CABs without update.mum) lowercase onto both
        // ISODIR/sources/ and ISODIR/sources/boot.wim Index 2 (/sources) so Windows 11 Setup's
        // X:\Sources\SetupHost.exe hash matches D:\sources\setuphost.exe on the mastered ISO.
        if !setup_du_cabs.is_empty() {
            let setup_du_dir = scratch_path.join("setup-du");
            fs::create_dir_all(&setup_du_dir)?;
            setup_du_cabs.iter().try_fold((), |(), cab_filename| {
                let cab_path = uups_dir.join(cab_filename);
                tracing::info!(
                    package = %cab_filename,
                    "Applying Setup Dynamic Update to ISODIR/sources and boot.wim Index 2"
                );
                let output = Command::new(&self.cabextract_binary_path)
                    .args(["-q", "-L", "-d"])
                    .arg(&setup_du_dir)
                    .arg(&cab_path)
                    .output()?;
                (output.status.success()).then_some(()).ok_or_else(|| {
                    BaseIsoBuildError::CabextractFailed {
                        path: cab_path,
                        exit_code: output.status.code(),
                        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
                    }
                })
            })?;

            let isodir_sources = isodir_path.join("sources");
            overlay_directory_tree(&setup_du_dir, &isodir_sources)?;

            let seed_boot_wim = isodir_sources.join("boot.wim");
            let boot_wim_du_cmd = format!("add \"{}\" /sources", setup_du_dir.display());
            self.run_wimlib(
                "apply Setup Dynamic Update to boot.wim Index 2",
                &[
                    "update",
                    &seed_boot_wim.display().to_string(),
                    "2",
                    "--command",
                    &boot_wim_du_cmd,
                ],
                progress_sink,
            )?;
        }

        // 3b. Slipstream OS + WinRE updates offline inside headless WinPE QEMU when present
        if !winpe_updates.is_empty() {
            let slipstream_context = WinPeSlipstreamContext {
                storage_config,
                scratch_path,
                isodir_path: &isodir_path,
                uups_dir: &uups_dir,
                metadata: &prepared_metadata,
                winpe_updates: &winpe_updates,
            };
            self.slipstream_updates_in_winpe(&slipstream_context, progress_sink)?;
        }

        // 4. Master final standalone bootable UDF ISO from ISODIR/
        tracing::info!(
            tag = %iso_tag,
            label = %prepared_metadata.iso_label,
            "Mastering final standalone Windows installation ISO via mkisofs"
        );
        let generated_iso_path = scratch_path.join("final-windows.iso");
        self.master_bootable_iso(
            &isodir_path,
            &prepared_metadata.iso_label,
            &prepared_metadata.arch,
            &generated_iso_path,
            progress_sink,
        )?;
        verify_iso_signature(&generated_iso_path)?;

        // 5. Atomic .tmp staging and promotion into depot_iso_dir
        tracing::info!(
            destination = %final_iso_path.display(),
            "Verifying and promoting Windows installation ISO to depot cache"
        );
        fs::create_dir_all(&storage_config.depot_iso_dir)?;
        let iso_filename = ImagePathResolver::resolve_iso_filename(iso_tag);
        let staging_tmp_path = storage_config
            .depot_iso_dir
            .join(format!("{iso_filename}.tmp"));

        let promotion_result = (|| -> Result<(), BaseIsoBuildError> {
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
            "Standalone Windows installation ISO cached in depot"
        );

        Ok(BaseIsoBuildOutcome::Built {
            iso_path: final_iso_path,
        })
    }

    /// Splits UUP updates into `(setup_du_cabs, winpe_updates)` by inspecting `.cab` listings for `update.mum`.
    fn classify_update_packages(
        &self,
        uups_dir: &Path,
        update_filenames: &[String],
    ) -> Result<(Vec<String>, Vec<String>), BaseIsoBuildError> {
        update_filenames.iter().try_fold(
            (Vec::new(), Vec::new()),
            |(mut setup_du, mut winpe_updates), filename| {
                let is_cab = filename.to_ascii_lowercase().ends_with(".cab");
                if is_cab {
                    let cab_path = uups_dir.join(filename);
                    let list_output = Command::new(&self.cabextract_binary_path)
                        .arg("-l")
                        .arg(&cab_path)
                        .output()?;
                    (list_output.status.success())
                        .then_some(())
                        .ok_or_else(|| BaseIsoBuildError::CabextractFailed {
                            path: cab_path,
                            exit_code: list_output.status.code(),
                            stderr: String::from_utf8_lossy(&list_output.stderr).to_string(),
                        })?;

                    let listing = String::from_utf8_lossy(&list_output.stdout);
                    let has_update_mum = listing.to_ascii_lowercase().contains("update.mum");
                    if has_update_mum {
                        winpe_updates.push(filename.clone());
                    } else {
                        setup_du.push(filename.clone());
                    }
                } else {
                    winpe_updates.push(filename.clone());
                }
                Ok((setup_du, winpe_updates))
            },
        )
    }

    fn slipstream_updates_in_winpe<W: Write + Send>(
        &self,
        context: &WinPeSlipstreamContext<'_>,
        progress_sink: &mut W,
    ) -> Result<(), BaseIsoBuildError> {
        let storage_config = context.storage_config;
        let scratch_path = context.scratch_path;
        let isodir_path = context.isodir_path;
        let uups_dir = context.uups_dir;
        let metadata = context.metadata;
        let winpe_updates = context.winpe_updates;
        tracing::info!(
            update_count = winpe_updates.len(),
            edition = %metadata.edition_name,
            "Launching headless WinPE offline DISM slipstreaming"
        );

        // 1. Prepare minimal ~500 MiB WinPE boot directory (do not mutate ISODIR/sources/boot.wim)
        let winpe_boot_dir = scratch_path.join("winpe-boot");
        let winpe_boot_sources = winpe_boot_dir.join("sources");
        fs::create_dir_all(&winpe_boot_sources)?;

        ["boot", "efi"]
            .into_iter()
            .try_fold((), |(), subdir_name| {
                let source_subdir = isodir_path.join(subdir_name);
                if source_subdir.is_dir() {
                    hardlink_tree(&source_subdir, &winpe_boot_dir.join(subdir_name))
                } else {
                    Ok(())
                }
            })?;
        ["bootmgr", "bootmgr.efi"]
            .into_iter()
            .try_fold((), |(), boot_file| {
                let source_file = isodir_path.join(boot_file);
                if source_file.is_file() {
                    link_or_copy_file(&source_file, &winpe_boot_dir.join(boot_file))
                } else {
                    Ok(())
                }
            })?;

        let seed_boot_wim = isodir_path.join("sources").join("boot.wim");
        let winpe_boot_wim = winpe_boot_sources.join("boot.wim");
        let boot_wim_arg = winpe_boot_wim.display().to_string();

        // Export ONLY Index 2 (unpatched SystemRoot=X:\Windows; convert.sh patches Index 1's
        // SOFTWARE hive to X:\$Windows.~bt\Windows, which aborts WinPE boot if booted directly).
        // Injecting winpeshl.ini overrides setup.exe and launches slipstream.cmd directly.
        self.run_wimlib(
            "export WinPE index 2 to temporary boot.wim",
            &[
                "export",
                &seed_boot_wim.display().to_string(),
                "2",
                &boot_wim_arg,
                "--boot",
            ],
            progress_sink,
        )?;

        let slipstream_cmd_path = scratch_path.join("slipstream.cmd");
        let diskpart_txt_path = scratch_path.join("diskpart.txt");
        let winpeshl_ini_path = scratch_path.join("winpeshl.ini");
        let slipstream_cmd_body =
            generate_winpe_slipstream_script(winpe_updates, &metadata.edition_name);
        fs::write(&slipstream_cmd_path, slipstream_cmd_body)?;
        fs::write(&diskpart_txt_path, WINPE_DISKPART_SCRIPT)?;
        fs::write(&winpeshl_ini_path, WINPE_SHELL_INI)?;

        // Inject winpeshl.ini, slipstream.cmd, and diskpart.txt into WinPE Index 1
        let update_cmd_1 = format!(
            "add \"{}\" /Windows/System32/winpeshl.ini",
            winpeshl_ini_path.display()
        );
        let update_cmd_2 = format!(
            "add \"{}\" /Windows/System32/slipstream.cmd",
            slipstream_cmd_path.display()
        );
        let update_cmd_3 = format!(
            "add \"{}\" /Windows/System32/diskpart.txt",
            diskpart_txt_path.display()
        );
        self.run_wimlib(
            "inject winpeshl.ini into boot.wim",
            &["update", &boot_wim_arg, "1", "--command", &update_cmd_1],
            progress_sink,
        )?;
        self.run_wimlib(
            "inject slipstream.cmd into boot.wim",
            &["update", &boot_wim_arg, "1", "--command", &update_cmd_2],
            progress_sink,
        )?;
        self.run_wimlib(
            "inject diskpart.txt into boot.wim",
            &["update", &boot_wim_arg, "1", "--command", &update_cmd_3],
            progress_sink,
        )?;

        let winpe_boot_iso = scratch_path.join("winpe-boot.iso");
        self.master_bootable_iso(
            &winpe_boot_dir,
            "ONEHOST_WINPE",
            &metadata.arch,
            &winpe_boot_iso,
            progress_sink,
        )?;

        // 2. Build read-only UDF payload ISO containing install.wim + uup-updates/*
        let payload_dir = scratch_path.join("payload-dir");
        let payload_sources = payload_dir.join("sources");
        let payload_updates = payload_dir.join("uup-updates");
        fs::create_dir_all(&payload_sources)?;
        fs::create_dir_all(&payload_updates)?;

        let seed_install_wim = isodir_path.join("sources").join("install.wim");
        link_or_copy_file(&seed_install_wim, &payload_sources.join("install.wim"))?;
        winpe_updates.iter().try_fold((), |(), filename| {
            link_or_copy_file(&uups_dir.join(filename), &payload_updates.join(filename))
        })?;

        let payload_iso = scratch_path.join("payload.iso");
        let mut payload_iso_cmd = Command::new(&self.mkisofs_binary_path);
        payload_iso_cmd
            .args([
                "--udf",
                "-iso-level",
                "3",
                "--hide",
                "*",
                "-V",
                "UUP_PAYLOAD",
                "-o",
            ])
            .arg(&payload_iso)
            .arg(&payload_dir);
        let (payload_iso_status, payload_iso_stderr) =
            run_streaming_command(&mut payload_iso_cmd, "mkisofs", "[uup]", progress_sink)?;
        (payload_iso_status.success())
            .then_some(())
            .ok_or_else(|| BaseIsoBuildError::MkisofsFailed {
                exit_code: payload_iso_status.code(),
                stderr: payload_iso_stderr,
            })?;

        // 3. Create sparse 80 GiB raw work disk and writable OVMF vars in /tmp scratch
        const WINPE_WORK_DISK_BYTES: u64 = 80 * 1024 * 1024 * 1024;
        let work_disk_path = scratch_path.join("slipstream-work.raw");
        let work_disk_file = File::create(&work_disk_path)?;
        work_disk_file.set_len(WINPE_WORK_DISK_BYTES)?;
        drop(work_disk_file);

        let ovmf_vars_path = scratch_path.join("winpe-ovmf-vars.fd");
        let monitor_socket_path = scratch_path.join("mon.sock");
        self.storage
            .initialize_nvram(&storage_config.nvram_template, &ovmf_vars_path)?;

        // 4. Launch headless QEMU running WinPE offline DISM (ahci0.0 = work.raw, ahci0.1..2 = CD-ROMs)
        let smp_arg = format!(
            "{},sockets=1,cores={},threads=1",
            self.winpe_cpu_count, self.winpe_cpu_count
        );
        let mem_arg = self.winpe_memory_mb.to_string();
        let ovmf_code_arg = format!(
            "if=pflash,format=raw,readonly=on,file={}",
            storage_config.ovmf_code.display()
        );
        let ovmf_vars_arg = format!("if=pflash,format=raw,file={}", ovmf_vars_path.display());
        let work_drive_arg = format!(
            "id=workdisk,if=none,format=raw,cache=unsafe,file={}",
            work_disk_path.display()
        );
        let monitor_arg = format!("unix:{},server,nowait", monitor_socket_path.display());
        let cdrom_args =
            build_ahci_cdrom_arguments(&[winpe_boot_iso.as_path(), payload_iso.as_path()], 1);

        let qemu_args: Vec<String> = [
            "-enable-kvm",
            "-machine",
            "q35,smm=on",
            "-global",
            "driver=cfi.pflash01,property=secure,value=on",
            "-cpu",
            "host,hv_relaxed,hv_spinlocks=0x1fff,hv_vapic,hv_time",
            "-smp",
            &smp_arg,
            "-m",
            &mem_arg,
            "-drive",
            &ovmf_code_arg,
            "-drive",
            &ovmf_vars_arg,
            "-drive",
            &work_drive_arg,
        ]
        .into_iter()
        .map(ToString::to_string)
        .chain(cdrom_args)
        .chain(
            [
                "-device",
                "ide-hd,drive=workdisk,bus=ahci0.0",
                "-monitor",
                &monitor_arg,
                "-display",
                "none",
                "-serial",
                "stdio",
            ]
            .into_iter()
            .map(ToString::to_string),
        )
        .collect();

        execute_headless_qemu(
            &self.qemu_binary_path,
            &qemu_args,
            &monitor_socket_path,
            "[uup-dism]",
            None,
            progress_sink,
        )?;

        // 5. Extract slipstream.ok + updated install.wim from work.raw in pure userspace via 7z
        let extracted_dir = scratch_path.join("slipstream-out");
        fs::create_dir_all(&extracted_dir)?;
        let out_flag = format!("-o{}", extracted_dir.display());
        let extract_output = Command::new(&self.sevenzip_binary_path)
            .args(["e", "-y", &out_flag])
            .arg(&work_disk_path)
            .args(["slipstream.ok", "install.wim"])
            .output()?;
        (extract_output.status.success())
            .then_some(())
            .ok_or_else(|| BaseIsoBuildError::SlipstreamExtractionFailed {
                exit_code: extract_output.status.code(),
                stderr: String::from_utf8_lossy(&extract_output.stderr).to_string(),
            })?;

        let sentinel_path = extracted_dir.join("slipstream.ok");
        let extracted_wim_path = extracted_dir.join("install.wim");
        (is_non_empty_file(&sentinel_path) && is_non_empty_file(&extracted_wim_path))
            .then_some(())
            .ok_or_else(|| BaseIsoBuildError::WinPeSlipstreamFailed {
                details: "WinPE exited without producing both slipstream.ok and install.wim"
                    .to_string(),
            })?;

        // Free 80 GiB raw work disk and temp ISOs before 32-thread LZX recompression
        drop(fs::remove_file(&work_disk_path));
        drop(fs::remove_file(&winpe_boot_iso));
        drop(fs::remove_file(&payload_iso));

        // 6. Recompress updated install.wim across all host threads and restore FLAGS property
        tracing::info!(
            edition = %metadata.edition_name,
            "Recompressing slipstreamed install.wim with wimlib-imagex (LZX)"
        );
        fs::remove_file(&seed_install_wim)?;
        self.run_wimlib(
            "export slipstreamed install.wim",
            &[
                "export",
                &extracted_wim_path.display().to_string(),
                "1",
                &seed_install_wim.display().to_string(),
                &metadata.edition_name,
                "--compress=LZX",
            ],
            progress_sink,
        )?;
        let flags_arg = format!("FLAGS={}", metadata.edition_id);
        self.run_wimlib(
            "restore install.wim FLAGS",
            &[
                "info",
                &seed_install_wim.display().to_string(),
                "1",
                "--image-property",
                &flags_arg,
            ],
            progress_sink,
        )?;

        Ok(())
    }

    fn run_wimlib<W: Write + Send>(
        &self,
        operation: &str,
        args: &[&str],
        progress_sink: &mut W,
    ) -> Result<(), BaseIsoBuildError> {
        let mut command = Command::new(&self.wimlib_binary_path);
        command.args(args);
        let (status, diagnostic) =
            run_streaming_command(&mut command, "wimlib-imagex", "[uup]", progress_sink)?;
        (status.success())
            .then_some(())
            .ok_or_else(|| BaseIsoBuildError::WimlibFailed {
                operation: operation.to_string(),
                exit_code: status.code(),
                stderr: diagnostic,
            })
    }

    fn master_bootable_iso<W: Write + Send>(
        &self,
        isodir_path: &Path,
        iso_label: &str,
        arch: &str,
        output_iso_path: &Path,
        progress_sink: &mut W,
    ) -> Result<(), BaseIsoBuildError> {
        let mut command = Command::new(&self.mkisofs_binary_path);
        if arch.eq_ignore_ascii_case("arm64") {
            command.args([
                "-b",
                "efi/microsoft/boot/efisys.bin",
                "--no-emul-boot",
                "--udf",
                "-iso-level",
                "3",
                "--hide",
                "*",
                "-V",
                iso_label,
                "-o",
            ]);
        } else {
            command.args([
                "-b",
                "boot/etfsboot.com",
                "--no-emul-boot",
                "--eltorito-alt-boot",
                "-b",
                "efi/microsoft/boot/efisys.bin",
                "--no-emul-boot",
                "--udf",
                "-iso-level",
                "3",
                "--hide",
                "*",
                "-V",
                iso_label,
                "-o",
            ]);
        }
        command.arg(output_iso_path).arg(isodir_path);

        let (status, diagnostic) =
            run_streaming_command(&mut command, "mkisofs", "[uup]", progress_sink)?;
        (status.success())
            .then_some(())
            .ok_or_else(|| BaseIsoBuildError::MkisofsFailed {
                exit_code: status.code(),
                stderr: diagnostic,
            })
    }
}

struct WinPeSlipstreamContext<'a> {
    storage_config: &'a StorageDirectoriesConfiguration,
    scratch_path: &'a Path,
    isodir_path: &'a Path,
    uups_dir: &'a Path,
    metadata: &'a UupPreparedMetadata,
    winpe_updates: &'a [String],
}

fn hardlink_tree(source_dir: &Path, destination_dir: &Path) -> io::Result<()> {
    fs::create_dir_all(destination_dir)?;
    fs::read_dir(source_dir)?.try_fold((), |(), entry_result| {
        let entry = entry_result?;
        let source_path = entry.path();
        let destination_path = destination_dir.join(entry.file_name());
        if source_path.is_dir() {
            hardlink_tree(&source_path, &destination_path)
        } else {
            link_or_copy_file(&source_path, &destination_path)
        }
    })
}

fn overlay_directory_tree(source_dir: &Path, destination_dir: &Path) -> io::Result<()> {
    fs::create_dir_all(destination_dir)?;
    fs::read_dir(source_dir)?.try_fold((), |(), entry_result| {
        let entry = entry_result?;
        let source_path = entry.path();
        let destination_path = destination_dir.join(entry.file_name());
        if source_path.is_dir() {
            overlay_directory_tree(&source_path, &destination_path)
        } else {
            if destination_path.exists() {
                fs::remove_file(&destination_path)?;
            }
            link_or_copy_file(&source_path, &destination_path)
        }
    })
}
