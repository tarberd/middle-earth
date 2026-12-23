use std::collections::HashMap;
use std::path::{Path, PathBuf};

use onehost::config::model::{
    FlavorConfiguration, OnehostManifest, StorageDirectoriesConfiguration,
};
use onehost::image::builder::{
    ImageBuildOptions, ImageBuildOutcome, ImageBuilder, ImageBuilderError,
    sanitize_guest_serial_line, stream_guest_serial,
};
use onehost::image::tag::{FlavorResolutionError, ImageTagSpecification, IsoTagSpecification};
use onehost::storage::QemuImgStorage;

fn write_executable_script(path: &Path, content: &str) {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new("sh")
        .args(["-c", r#"cat > "$1" && chmod 0755 "$1""#, "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("spawn sh to write executable script");

    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(content.as_bytes())
        .expect("write script body");

    let status = child.wait().expect("wait for script writer");
    assert!(status.success(), "failed to write executable script");
}

pub struct BuilderTestFixture {
    pub temporary_directory: tempfile::TempDir,
    pub manifest: OnehostManifest,
    pub image_tag: ImageTagSpecification,
    pub iso_path: PathBuf,
    pub oemdrv_path: PathBuf,
    pub depot_store_directory: PathBuf,
    pub depot_iso_directory: PathBuf,
    pub scratch_directory: PathBuf,
    pub swtpm_script_path: PathBuf,
    pub qemu_script_path: PathBuf,
}

impl BuilderTestFixture {
    fn new() -> Self {
        let temp_dir = tempfile::tempdir().expect("temp directory creation");
        let base_path = temp_dir.path();

        let depot_store_directory = base_path.join("depot-store");
        let depot_iso_directory = base_path.join("depot-iso");
        let depot_backup_directory = base_path.join("depot-backups");
        let nvram_directory = base_path.join("nvram");
        let nvram_template = base_path.join("OVMF_VARS.fd");
        let ovmf_code = base_path.join("OVMF_CODE.fd");
        let scratch_directory = base_path.join("scratch");

        std::fs::create_dir_all(&depot_store_directory).expect("create depot store dir");
        std::fs::create_dir_all(&depot_iso_directory).expect("create depot iso dir");
        std::fs::create_dir_all(&depot_backup_directory).expect("create depot backup dir");
        std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");
        std::fs::create_dir_all(&scratch_directory).expect("create scratch dir");

        std::fs::write(&nvram_template, "dummy nvram template").expect("write nvram template");
        std::fs::write(&ovmf_code, "dummy ovmf code").expect("write ovmf code");

        let oemdrv_path = base_path.join("oemdrv-looking-glass.iso");
        std::fs::write(&oemdrv_path, "dummy oemdrv payload").expect("write oemdrv payload");

        let swtpm_script_path = base_path.join("fake-swtpm.sh");
        let qemu_script_path = base_path.join("fake-qemu.sh");

        let swtpm_content = r#"#!/bin/sh
CTRL=""
while [ $# -gt 0 ]; do
  case "$1" in
    --ctrl) CTRL="$2"; shift 2 ;;
    *) shift ;;
  esac
done
SOCK_PATH="${CTRL#*path=}"
if [ -n "$SOCK_PATH" ]; then
  : > "$SOCK_PATH"
fi
exec sleep 60
"#;
        write_executable_script(&swtpm_script_path, swtpm_content);

        let qemu_content = "#!/bin/sh\nprintf 'ONEHOST_BUILD_SUCCESS\\n'\nexit 0\n";
        write_executable_script(&qemu_script_path, qemu_content);

        let storage_config = StorageDirectoriesConfiguration::new(
            depot_store_directory.clone(),
            depot_iso_directory.clone(),
            depot_backup_directory,
            nvram_directory,
            nvram_template,
            ovmf_code,
        );

        let extra_isos = HashMap::new();

        let mut flavors = HashMap::new();
        flavors.insert(
            "looking-glass".to_string(),
            FlavorConfiguration::new(oemdrv_path.clone(), extra_isos),
        );

        let isos = vec![
            "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/r1"
                .parse::<IsoTagSpecification>()
                .expect("valid iso tag"),
        ];

        let manifest = OnehostManifest::new("1.0", storage_config, isos, flavors, HashMap::new())
            .expect("manifest creation succeeds");

        let image_tag: ImageTagSpecification =
            "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/looking-glass/r1"
                .parse()
                .expect("image tag parsing");

        let iso_path =
            depot_iso_directory.join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-r1.iso");
        std::fs::write(&iso_path, "dummy iso payload").expect("write iso payload");

        Self {
            temporary_directory: temp_dir,
            manifest,
            image_tag,
            iso_path,
            oemdrv_path,
            depot_store_directory,
            depot_iso_directory,
            scratch_directory,
            swtpm_script_path,
            qemu_script_path,
        }
    }

    fn builder<'a>(&'a self, storage: &'a QemuImgStorage) -> ImageBuilder<'a> {
        ImageBuilder::new(storage)
            .with_swtpm_binary(&self.swtpm_script_path)
            .with_qemu_binary(&self.qemu_script_path)
    }

    fn golden_master_path(&self) -> PathBuf {
        self.depot_store_directory
            .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2")
    }

    fn temporary_master_path(&self) -> PathBuf {
        self.depot_store_directory
            .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2.tmp")
    }

    fn scratch_disk_path(&self) -> PathBuf {
        self.scratch_directory.join("build-disk.qcow2")
    }
}

#[test]
fn test_builder_already_existing_master_returns_early_without_modifying_storage() {
    let fixture = BuilderTestFixture::new();
    let golden_master_path = fixture.golden_master_path();

    let storage = QemuImgStorage::new();
    storage
        .create_empty_disk(&golden_master_path, 1024 * 1024)
        .expect("create golden master disk");

    let initial_metadata = std::fs::metadata(&golden_master_path).expect("read metadata");
    let initial_modified = initial_metadata.modified().expect("read modified time");

    let builder = fixture.builder(&storage);
    let options = ImageBuildOptions::default();

    let outcome = builder
        .build_image(&fixture.manifest, &fixture.image_tag, &options)
        .expect("build outcome");

    assert_eq!(
        outcome,
        ImageBuildOutcome::AlreadyExists {
            golden_master_path: golden_master_path.clone(),
        }
    );

    // Verify existing master is retained and unmodified
    assert!(golden_master_path.exists());
    let current_metadata = std::fs::metadata(&golden_master_path).expect("read current metadata");
    assert_eq!(
        initial_modified,
        current_metadata
            .modified()
            .expect("read current modified time")
    );

    // Verify scratch directory has no build artifacts
    assert!(!fixture.scratch_disk_path().exists());
    assert!(!fixture.temporary_master_path().exists());

    // Verify depot store contains only the initial golden master
    let depot_store_entries: Vec<PathBuf> = std::fs::read_dir(&fixture.depot_store_directory)
        .expect("read depot store directory")
        .map(|entry| entry.expect("read dir entry").path())
        .collect();
    assert_eq!(depot_store_entries, vec![golden_master_path]);
}

#[test]
fn test_builder_missing_iso_fails_fast_with_typed_error() {
    let fixture = BuilderTestFixture::new();

    // Remove the ISO file from depot
    if fixture.iso_path.exists() {
        std::fs::remove_file(&fixture.iso_path).expect("remove iso file");
    }

    let storage = QemuImgStorage::new();
    let builder = fixture.builder(&storage);
    let options = ImageBuildOptions::default();

    let build_error = builder
        .build_image(&fixture.manifest, &fixture.image_tag, &options)
        .expect_err("must fail when ISO is missing");

    assert!(matches!(
        build_error,
        ImageBuilderError::IsoNotFound {
            ref iso_directory,
            ref release_tuple,
        } if *iso_directory == fixture.depot_iso_directory
            && release_tuple == "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/r1"
    ));

    // Verify no build artifacts or temporary files were created
    assert!(!fixture.golden_master_path().exists());
    assert!(!fixture.temporary_master_path().exists());
    assert!(!fixture.scratch_disk_path().exists());

    let depot_entries: Vec<PathBuf> = std::fs::read_dir(&fixture.depot_store_directory)
        .expect("read depot store directory")
        .map(|entry| entry.expect("read dir entry").path())
        .collect();
    assert!(depot_entries.is_empty());
}

#[test]
fn test_builder_unregistered_flavor_fails_fast() {
    let fixture = BuilderTestFixture::new();

    let storage = QemuImgStorage::new();
    let unknown_tag: ImageTagSpecification =
        "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/nonexistent-flavor/r1"
            .parse()
            .expect("image tag parsing");

    let builder = fixture.builder(&storage);
    let options = ImageBuildOptions::default();

    let build_error = builder
        .build_image(&fixture.manifest, &unknown_tag, &options)
        .expect_err("must fail on unregistered flavor");

    assert!(matches!(
        build_error,
        ImageBuilderError::FlavorError(FlavorResolutionError::UnknownFlavor {
            ref requested_flavor,
            ..
        }) if requested_flavor == "nonexistent-flavor"
    ));

    // Verify no build artifacts or temporary files were created
    assert!(!fixture.golden_master_path().exists());
    assert!(!fixture.temporary_master_path().exists());
    assert!(!fixture.scratch_disk_path().exists());

    let depot_entries: Vec<PathBuf> = std::fs::read_dir(&fixture.depot_store_directory)
        .expect("read depot store directory")
        .map(|entry| entry.expect("read dir entry").path())
        .collect();
    assert!(depot_entries.is_empty());
}

#[test]
fn test_builder_missing_oemdrv_fails_fast() {
    let fixture = BuilderTestFixture::new();

    // Remove OEMDRV file
    if fixture.oemdrv_path.exists() {
        std::fs::remove_file(&fixture.oemdrv_path).expect("remove oemdrv file");
    }

    let storage = QemuImgStorage::new();
    let builder = fixture.builder(&storage);
    let options = ImageBuildOptions::default();

    let build_error = builder
        .build_image(&fixture.manifest, &fixture.image_tag, &options)
        .expect_err("must fail when OEMDRV is missing");

    assert!(matches!(
        build_error,
        ImageBuilderError::OemdrvNotFound { ref path } if *path == fixture.oemdrv_path
    ));

    // Verify no build artifacts or temporary files were created
    assert!(!fixture.golden_master_path().exists());
    assert!(!fixture.temporary_master_path().exists());
    assert!(!fixture.scratch_disk_path().exists());

    let depot_entries: Vec<PathBuf> = std::fs::read_dir(&fixture.depot_store_directory)
        .expect("read depot store directory")
        .map(|entry| entry.expect("read dir entry").path())
        .collect();
    assert!(depot_entries.is_empty());
}

#[test]
fn test_builder_atomic_promotion_sequence_and_scratch_cleanup() {
    let fixture = BuilderTestFixture::new();

    let storage = QemuImgStorage::new();
    let builder = fixture.builder(&storage);
    let options = ImageBuildOptions {
        scratch_dir: Some(fixture.scratch_directory.clone()),
        iso_path: None,
        memory_mb: 8192,
        cpu_count: 8,
    };

    let outcome = builder
        .build_image(&fixture.manifest, &fixture.image_tag, &options)
        .expect("build succeeds");

    let expected_master_path = fixture.golden_master_path();

    assert!(matches!(
        outcome,
        ImageBuildOutcome::Built {
            ref golden_master_path,
            virtual_size_bytes,
            archive_size_bytes,
        } if *golden_master_path == expected_master_path
            && virtual_size_bytes == 64 * 1024 * 1024 * 1024
            && archive_size_bytes > 0
    ));

    // 1. Golden master promoted and exists on filesystem
    assert!(expected_master_path.exists());

    // 2. Validate image structure, format, and size via QemuImgStorage inspection
    let inspected = storage
        .inspect_image(&expected_master_path)
        .expect("inspect golden master");
    assert_eq!(inspected.format, "qcow2");
    assert_eq!(inspected.virtual_size_bytes, 64 * 1024 * 1024 * 1024);
    assert!(inspected.backing_file.is_none());
    assert!(inspected.actual_size_bytes > 0);

    // 3. Verify image integrity with qemu-img check
    storage
        .check_image(&expected_master_path)
        .expect("promoted golden master integrity check");

    // 4. Strict read-only permissions (0444) on promoted golden master
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let permissions = std::fs::metadata(&expected_master_path)
            .expect("metadata")
            .permissions();
        assert_eq!(permissions.mode() & 0o777, 0o444);
    }

    // 5. Scratch disk and temporary staging files cleaned up
    assert!(!fixture.scratch_disk_path().exists());
    assert!(!fixture.temporary_master_path().exists());

    // 6. Depot store contains only the final promoted master
    let depot_store_entries: Vec<PathBuf> = std::fs::read_dir(&fixture.depot_store_directory)
        .expect("read depot store directory")
        .map(|entry| entry.expect("read dir entry").path())
        .collect();
    assert_eq!(depot_store_entries, vec![expected_master_path]);
}

#[test]
fn test_builder_bumping_image_revision_reuses_cached_iso_and_preserves_previous_revision() {
    let fixture = BuilderTestFixture::new();
    let r1_master_path = fixture.golden_master_path();

    let storage = QemuImgStorage::new();
    storage
        .create_empty_disk(&r1_master_path, 1024 * 1024)
        .expect("create initial r1 golden master");

    let builder = fixture.builder(&storage);
    let options = ImageBuildOptions {
        scratch_dir: Some(fixture.scratch_directory.clone()),
        iso_path: None,
        memory_mb: 8192,
        cpu_count: 8,
    };

    // r1 is immutable and skipped
    let r1_outcome = builder
        .build_image(&fixture.manifest, &fixture.image_tag, &options)
        .expect("r1 already exists");
    assert_eq!(
        r1_outcome,
        ImageBuildOutcome::AlreadyExists {
            golden_master_path: r1_master_path.clone(),
        }
    );

    // Bumping Stage 2 revision to r2 builds a new golden master while reusing the cached r1 ISO
    let r2_tag: ImageTagSpecification =
        "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/looking-glass/r2"
            .parse()
            .expect("parse r2 tag");
    let expected_r2_path = fixture
        .depot_store_directory
        .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r2.qcow2");

    let r2_outcome = builder
        .build_image(&fixture.manifest, &r2_tag, &options)
        .expect("r2 build succeeds reusing cached r1 ISO");

    assert!(matches!(
        r2_outcome,
        ImageBuildOutcome::Built {
            golden_master_path: ref outcome_path,
            virtual_size_bytes,
            archive_size_bytes,
        } if *outcome_path == expected_r2_path
            && virtual_size_bytes == 64 * 1024 * 1024 * 1024
            && archive_size_bytes > 0
    ));

    // Original r1 master remains intact and unmodified alongside new r2 master
    assert!(r1_master_path.exists());
    assert!(expected_r2_path.exists());
    let r1_inspected = storage
        .inspect_image(&r1_master_path)
        .expect("inspect original r1 master");
    assert_eq!(r1_inspected.virtual_size_bytes, 1024 * 1024);

    let r2_inspected = storage
        .inspect_image(&expected_r2_path)
        .expect("inspect built r2 golden master");
    assert_eq!(r2_inspected.format, "qcow2");
    assert_eq!(r2_inspected.virtual_size_bytes, 64 * 1024 * 1024 * 1024);
    assert!(r2_inspected.backing_file.is_none());

    // Verify readonly permissions
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let permissions = std::fs::metadata(&expected_r2_path)
            .expect("metadata")
            .permissions();
        assert_eq!(permissions.mode() & 0o777, 0o444);
    }

    // Verify scratch disk and temporary files cleaned up
    assert!(!fixture.scratch_disk_path().exists());
    assert!(!fixture.temporary_master_path().exists());

    // Undeclared ISO release tuple fails deterministically with IsoNotDeclared
    let undeclared_tag: ImageTagSpecification =
        "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/ja-jp/looking-glass/r1"
            .parse()
            .expect("parse undeclared iso tag");
    let undeclared_error = builder
        .build_image(&fixture.manifest, &undeclared_tag, &options)
        .expect_err("undeclared ISO must fail");
    assert!(matches!(
        undeclared_error,
        ImageBuilderError::IsoNotDeclared { ref release_tuple, .. }
            if release_tuple == "ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-ja-jp"
    ));
}

#[test]
fn test_builder_corruption_check_failure_aborts_promotion_and_cleans_up_tmp() {
    let fixture = BuilderTestFixture::new();
    let temporary_master_path = fixture.temporary_master_path();

    // Create wrapper script that fails when check is invoked
    let qemu_img_bin = std::env::var_os("PATH")
        .and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|directory| directory.join("qemu-img"))
                .find(|executable| executable.is_file())
        })
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "qemu-img".to_string());

    let wrapper_script = fixture.scratch_directory.join("fake-qemu-img.sh");
    let script_content = format!(
        r#"#!/bin/sh
if [ "$1" = "check" ]; then
    echo "Simulated cluster corruption" >&2
    exit 1
fi
exec "{qemu_img_bin}" "$@"
"#
    );
    write_executable_script(&wrapper_script, &script_content);

    let storage = QemuImgStorage::new().with_executable(&wrapper_script);
    let builder = fixture.builder(&storage);
    let options = ImageBuildOptions {
        scratch_dir: Some(fixture.scratch_directory.clone()),
        ..Default::default()
    };

    let build_error = builder
        .build_image(&fixture.manifest, &fixture.image_tag, &options)
        .expect_err("must abort on corruption detection");

    assert!(matches!(
        build_error,
        ImageBuilderError::PromotionIntegrityCheckFailed { ref path, ref details }
            if *path == temporary_master_path && details.contains("Simulated cluster corruption")
    ));

    // Assert that the final golden master was NEVER created
    assert!(!fixture.golden_master_path().exists());
    // Staging temporary master must be unlinked
    assert!(!temporary_master_path.exists());
    // Scratch disk must be cleaned up
    assert!(!fixture.scratch_disk_path().exists());

    // Depot store directory has no leftover files
    let depot_entries: Vec<PathBuf> = std::fs::read_dir(&fixture.depot_store_directory)
        .expect("read depot store directory")
        .map(|entry| entry.expect("read dir entry").path())
        .collect();
    assert!(depot_entries.is_empty());
}

#[test]
fn test_builder_qemu_process_failure_aborts_and_cleans_up() {
    let fixture = BuilderTestFixture::new();

    let failing_qemu_script = fixture.scratch_directory.join("failing-qemu.sh");
    let script_content =
        "#!/bin/sh\necho \"KVM hardware virtualization unavailable\" >&2\nexit 1\n";
    write_executable_script(&failing_qemu_script, script_content);

    let storage = QemuImgStorage::new();
    let builder = fixture
        .builder(&storage)
        .with_qemu_binary(&failing_qemu_script);
    let options = ImageBuildOptions {
        scratch_dir: Some(fixture.scratch_directory.clone()),
        ..Default::default()
    };

    let build_error = builder
        .build_image(&fixture.manifest, &fixture.image_tag, &options)
        .expect_err("must abort on QEMU failure");

    assert!(matches!(
        build_error,
        ImageBuilderError::QemuExecutionFailed {
            exit_code: Some(1),
            ref stderr,
        } if stderr.contains("KVM hardware virtualization unavailable")
    ));

    // Verify observable filesystem state on failure:
    // 1. Final golden master was NEVER created
    assert!(!fixture.golden_master_path().exists());

    // 2. Temporary staged master was NEVER created / does not exist
    assert!(!fixture.temporary_master_path().exists());

    // 3. Scratch disk must be deleted on failure
    assert!(!fixture.scratch_disk_path().exists());

    // 4. Depot store directory remains completely empty
    let depot_entries: Vec<PathBuf> = std::fs::read_dir(&fixture.depot_store_directory)
        .expect("read depot store directory")
        .map(|entry| entry.expect("read dir entry").path())
        .collect();
    assert!(depot_entries.is_empty());
}

#[test]
fn test_builder_swtpm_process_failure_aborts_and_cleans_up() {
    let fixture = BuilderTestFixture::new();
    let storage = QemuImgStorage::new();

    let nonexistent_swtpm = fixture.scratch_directory.join("nonexistent-swtpm");
    let builder = fixture
        .builder(&storage)
        .with_swtpm_binary(&nonexistent_swtpm);
    let options = ImageBuildOptions {
        scratch_dir: Some(fixture.scratch_directory.clone()),
        ..Default::default()
    };

    let build_error = builder
        .build_image(&fixture.manifest, &fixture.image_tag, &options)
        .expect_err("must abort on swtpm failure");

    assert!(matches!(
        build_error,
        ImageBuilderError::SwtpmError { ref details }
            if details.contains("Failed to spawn swtpm binary")
    ));

    // Verify filesystem state:
    assert!(!fixture.golden_master_path().exists());
    assert!(!fixture.temporary_master_path().exists());
    assert!(!fixture.scratch_disk_path().exists());
}

#[test]
fn test_sanitize_guest_serial_line_strips_terminal_reset_and_csi_escape_sequences() {
    assert_eq!(
        sanitize_guest_serial_line("\x1b[2J\x1b[HWindows Setup Started\x1bc\r"),
        "Windows Setup Started"
    );
    assert_eq!(
        sanitize_guest_serial_line("\x1b[32m[1/4] Installing VirtIO\x1b[0m"),
        "[1/4] Installing VirtIO"
    );
    assert_eq!(
        sanitize_guest_serial_line("\x1b]0;Window Title\x07Sysprep complete"),
        "Sysprep complete"
    );
}

#[test]
fn test_stream_guest_serial_tolerates_non_utf8_firmware_bytes() {
    let raw_serial: &[u8] = b"\xff\xfeBIOS\x1b[2J Boot\r\nValid line\n";
    let mut sink = Vec::new();
    stream_guest_serial(std::io::BufReader::new(raw_serial), &mut sink)
        .expect("non-utf8 serial bytes must not abort streaming");

    let rendered = String::from_utf8(sink).expect("valid utf8 output");
    assert!(rendered.contains("[guest-serial] "));
    assert!(rendered.contains("BIOS Boot\n"));
    assert!(rendered.contains("[guest-serial] Valid line\n"));
    assert!(!rendered.contains('\x1b'));
}

#[test]
fn test_builder_mounts_extra_isos_in_alphabetical_order_and_streams_sanitized_serial() {
    let mut fixture = BuilderTestFixture::new();
    let base_path = fixture.temporary_directory.path();

    let virtio_iso = base_path.join("virtio-win.iso");
    let alpha_iso = base_path.join("alpha-drivers.iso");
    let zebra_iso = base_path.join("zebra-tools.iso");
    std::fs::write(&virtio_iso, "virtio-payload").expect("write virtio iso");
    std::fs::write(&alpha_iso, "alpha-payload").expect("write alpha iso");
    std::fs::write(&zebra_iso, "zebra-payload").expect("write zebra iso");

    // Insert out of alphabetical order to verify deterministic sorting by key
    let mut extra_isos = HashMap::new();
    extra_isos.insert("zebra".to_string(), zebra_iso.clone());
    extra_isos.insert("alpha".to_string(), alpha_iso.clone());
    extra_isos.insert("virtio".to_string(), virtio_iso.clone());

    fixture.manifest.flavors.insert(
        "looking-glass".to_string(),
        FlavorConfiguration::new(fixture.oemdrv_path.clone(), extra_isos),
    );
    let storage = QemuImgStorage::new();

    let captured_args_path = fixture.scratch_directory.join("captured-qemu-args.txt");
    let fake_qemu_script = fixture.scratch_directory.join("fake-qemu-extra-iso.sh");
    let script_content = format!(
        r#"#!/bin/sh
printf '%s\n' "$@" > "{}"
printf '\033[2J\033[H==> [1/4] Installing VirtIO\r\n'
printf '\033c==> [2/4] Sysprep complete\r\n'
printf 'ONEHOST_BUILD_SUCCESS\r\n'
exit 0
"#,
        captured_args_path.display()
    );
    write_executable_script(&fake_qemu_script, &script_content);

    let builder = fixture
        .builder(&storage)
        .with_qemu_binary(&fake_qemu_script);
    let options = ImageBuildOptions {
        scratch_dir: Some(fixture.scratch_directory.clone()),
        ..Default::default()
    };

    let mut serial_output = Vec::new();
    let outcome = builder
        .build_image_with_serial_sink(
            &fixture.manifest,
            &fixture.image_tag,
            &options,
            &mut serial_output,
        )
        .expect("build with extra isos and serial sink succeeds");

    assert!(matches!(outcome, ImageBuildOutcome::Built { .. }));

    // 1. Verify QEMU received Q35 SMM Secure Boot + TPM-CRB + distinct CD-ROM drives
    let captured_args =
        std::fs::read_to_string(&captured_args_path).expect("read captured qemu args");
    assert!(
        captured_args.lines().any(|line| line == "q35,smm=on"),
        "expected Q35 SMM machine flag, got: {captured_args}"
    );
    assert!(
        captured_args
            .lines()
            .any(|line| line == "driver=cfi.pflash01,property=secure,value=on"),
        "expected OVMF secure pflash flag, got: {captured_args}"
    );
    assert!(
        captured_args
            .lines()
            .any(|line| line == "tpm-crb,tpmdev=tpm0"),
        "expected tpm-crb device flag, got: {captured_args}"
    );

    let cdrom_lines: Vec<&str> = captured_args
        .lines()
        .filter(|line| line.contains("media=cdrom") && line.contains("readonly=on"))
        .collect();

    assert_eq!(
        cdrom_lines.len(),
        5,
        "Expected 5 distinct CD-ROM drives (Win ISO, OEMDRV, alpha, virtio, zebra), got: {cdrom_lines:?}"
    );
    assert!(cdrom_lines[0].contains(&fixture.iso_path.display().to_string()));
    assert!(cdrom_lines[1].contains(&fixture.oemdrv_path.display().to_string()));
    assert!(cdrom_lines[2].contains(&alpha_iso.display().to_string()));
    assert!(cdrom_lines[3].contains(&virtio_iso.display().to_string()));
    assert!(cdrom_lines[4].contains(&zebra_iso.display().to_string()));

    // Verify distinct drive IDs / device attachments for all 5 CD-ROM drives
    let ide_cd_lines: Vec<&str> = captured_args
        .lines()
        .filter(|line| line.starts_with("ide-cd,"))
        .collect();
    assert_eq!(ide_cd_lines.len(), 5);

    // 2. Verify guest serial output streamed with [guest-serial] prefix and escape sequences stripped
    let serial_text = String::from_utf8(serial_output).expect("valid utf8 serial output");
    assert!(
        serial_text.contains("[guest-serial] ==> [1/4] Installing VirtIO\n"),
        "missing first serial line: {serial_text:?}"
    );
    assert!(
        serial_text.contains("[guest-serial] ==> [2/4] Sysprep complete\n"),
        "missing second serial line: {serial_text:?}"
    );
    assert!(
        !serial_text.contains('\x1b'),
        "terminal escape codes must be sanitized: {serial_text:?}"
    );
}

#[test]
fn test_builder_missing_extra_iso_fails_fast() {
    let mut fixture = BuilderTestFixture::new();
    let missing_iso = fixture
        .temporary_directory
        .path()
        .join("missing-virtio.iso");

    let mut extra_isos = HashMap::new();
    extra_isos.insert("virtio".to_string(), missing_iso.clone());
    fixture.manifest.flavors.insert(
        "looking-glass".to_string(),
        FlavorConfiguration::new(fixture.oemdrv_path.clone(), extra_isos),
    );

    let storage = QemuImgStorage::new();
    let builder = fixture.builder(&storage);
    let options = ImageBuildOptions::default();

    let error = builder
        .build_image(&fixture.manifest, &fixture.image_tag, &options)
        .expect_err("must fail fast when an extra ISO is missing");

    assert!(matches!(
        error,
        ImageBuilderError::ExtraIsoNotFound { ref key, ref path }
            if key == "virtio" && *path == missing_iso
    ));
}

#[test]
fn test_builder_premature_swtpm_exit_aborts_before_qemu_and_cleans_up() {
    let fixture = BuilderTestFixture::new();
    let storage = QemuImgStorage::new();

    let crashing_swtpm = fixture.scratch_directory.join("crashing-swtpm.sh");
    write_executable_script(
        &crashing_swtpm,
        "#!/bin/sh\necho 'swtpm: socket path too long' >&2\nexit 7\n",
    );

    let builder = fixture
        .builder(&storage)
        .with_swtpm_binary(&crashing_swtpm)
        .with_qemu_binary(fixture.scratch_directory.join("must-not-run-qemu"));
    let options = ImageBuildOptions {
        scratch_dir: Some(fixture.scratch_directory.clone()),
        ..Default::default()
    };

    let error = builder
        .build_image(&fixture.manifest, &fixture.image_tag, &options)
        .expect_err("premature swtpm exit must fail fast before spawning qemu");

    assert!(matches!(
        error,
        ImageBuilderError::SwtpmError { ref details }
            if details.contains("exited prematurely")
                && details.contains("swtpm: socket path too long")
    ));
    assert!(!fixture.golden_master_path().exists());
    assert!(!fixture.scratch_disk_path().exists());
}

#[test]
fn test_builder_default_scratch_dir_keeps_unix_socket_paths_within_linux_limit() {
    let fixture = BuilderTestFixture::new();
    let storage = QemuImgStorage::new();
    let captured_args_path = fixture
        .temporary_directory
        .path()
        .join("captured-default-scratch-args.txt");

    let fake_qemu = fixture.temporary_directory.path().join("capture-qemu.sh");
    write_executable_script(
        &fake_qemu,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\nprintf 'ONEHOST_BUILD_SUCCESS\\n'\nexit 0\n",
            captured_args_path.display()
        ),
    );

    let builder = fixture.builder(&storage).with_qemu_binary(&fake_qemu);
    let outcome = builder
        .build_image(
            &fixture.manifest,
            &fixture.image_tag,
            &ImageBuildOptions::default(),
        )
        .expect("default scratch build succeeds");
    assert!(matches!(outcome, ImageBuildOutcome::Built { .. }));

    let captured_args = std::fs::read_to_string(&captured_args_path).expect("read captured args");
    let swtpm_sock_path = captured_args
        .lines()
        .find_map(|line| line.strip_prefix("socket,id=chrtpm,path="))
        .expect("chrtpm socket arg present");
    assert!(
        swtpm_sock_path.len() < 108,
        "swtpm socket path '{}' ({} bytes) exceeds Linux UNIX_PATH_MAX (108)",
        swtpm_sock_path,
        swtpm_sock_path.len()
    );

    let monitor_sock_path = captured_args
        .lines()
        .find_map(|line| {
            line.strip_prefix("unix:")
                .and_then(|rest| rest.strip_suffix(",server,nowait"))
        })
        .expect("monitor socket arg present");
    assert!(
        monitor_sock_path.len() < 108,
        "monitor socket path '{}' ({} bytes) exceeds Linux UNIX_PATH_MAX (108)",
        monitor_sock_path,
        monitor_sock_path.len()
    );

    // Owned scratch workspace must be cleaned up automatically after build completes
    let scratch_parent = Path::new(monitor_sock_path)
        .parent()
        .expect("monitor parent dir");
    assert!(
        !scratch_parent.exists(),
        "owned scratch dir '{}' must be removed after build",
        scratch_parent.display()
    );
}

#[test]
fn test_builder_rejects_promotion_when_success_sentinel_missing_or_failed() {
    let fixture = BuilderTestFixture::new();
    let storage = QemuImgStorage::new();

    // 1. QEMU exits 0 without emitting ONEHOST_BUILD_SUCCESS
    let silent_qemu = fixture.scratch_directory.join("silent-qemu.sh");
    write_executable_script(&silent_qemu, "#!/bin/sh\nprintf 'booting...\\n'\nexit 0\n");
    let options = ImageBuildOptions {
        scratch_dir: Some(fixture.scratch_directory.clone()),
        ..Default::default()
    };
    let missing_err = fixture
        .builder(&storage)
        .with_qemu_binary(&silent_qemu)
        .build_image_with_serial_sink(
            &fixture.manifest,
            &fixture.image_tag,
            &options,
            &mut Vec::new(),
        )
        .expect_err("build without ONEHOST_BUILD_SUCCESS must fail");
    assert!(matches!(
        missing_err,
        ImageBuilderError::ProvisioningFailed { .. }
    ));
    assert!(!fixture.golden_master_path().exists());

    // 2. Sysprep fails after ONEHOST_BUILD_SUCCESS and emits ONEHOST_BUILD_FAILED
    let failed_qemu = fixture.scratch_directory.join("failed-sysprep-qemu.sh");
    write_executable_script(
        &failed_qemu,
        "#!/bin/sh\nprintf 'ONEHOST_BUILD_SUCCESS\\nONEHOST_BUILD_FAILED: sysprep exited 1\\n'\nexit 0\n",
    );
    let failed_err = fixture
        .builder(&storage)
        .with_qemu_binary(&failed_qemu)
        .build_image_with_serial_sink(
            &fixture.manifest,
            &fixture.image_tag,
            &options,
            &mut Vec::new(),
        )
        .expect_err("build emitting ONEHOST_BUILD_FAILED must fail");
    assert!(matches!(
        failed_err,
        ImageBuilderError::ProvisioningFailed { ref details }
            if details == "sysprep exited 1"
    ));
    assert!(!fixture.golden_master_path().exists());
}
