use std::collections::HashMap;
use std::path::PathBuf;

use onehost::cli::{
    self, ApplyArgs, BackupArgs, Cli, CliError, Commands, DestroyArgs, ImageBuildArgs,
    ImageCommand, ImageSubcommands, PlanArgs, RestoreArgs, StatusArgs,
};
use onehost::config::model::{
    FlavorConfiguration, InstanceConfiguration, OnehostManifest, StorageDirectoriesConfiguration,
};
use onehost::lock::{
    DEFAULT_HOST_LOCK_PATH, LOCK_PATH_ENV_VAR, ProcessLockError, ProcessLockGuard,
};
use onehost::storage::QemuImgStorage;
use onehost::xdg::XdgBaseDirectories;
use onehost_test_support::FakeHypervisor;

struct LockCliFixture {
    temporary_directory: tempfile::TempDir,
    manifest_path: PathBuf,
    pool_directory: PathBuf,
    lock_path: PathBuf,
}

impl LockCliFixture {
    fn new() -> Self {
        let temporary_directory = tempfile::tempdir().expect("create tempdir");
        let base_path = temporary_directory.path();

        let depot_store_dir = base_path.join("depot-store");
        let depot_iso_dir = base_path.join("depot-iso");
        let depot_backup_dir = base_path.join("depot-backup");
        let nvram_dir = base_path.join("nvram");
        let nvram_template = base_path.join("OVMF_VARS.fd");
        let ovmf_code = base_path.join("OVMF_CODE.fd");
        let pool_directory = base_path.join("pool-default");
        let lock_path = base_path.join("run-lock").join("onehost.lock");

        std::fs::create_dir_all(&depot_store_dir).expect("create depot store");
        std::fs::create_dir_all(&depot_iso_dir).expect("create depot iso");
        std::fs::create_dir_all(&depot_backup_dir).expect("create depot backup");
        std::fs::create_dir_all(&nvram_dir).expect("create nvram dir");
        std::fs::create_dir_all(&pool_directory).expect("create pool dir");
        std::fs::write(&nvram_template, b"NVRAM_TEMPLATE").expect("write nvram template");
        std::fs::write(&ovmf_code, b"OVMF_CODE").expect("write ovmf code");

        let template_xml_path = base_path.join("template.xml");
        let template_xml = format!(
            r#"<domain type='kvm' xmlns:onehost='https://middle-earth.internal/onehost'>
  <name>win-lock-test</name>
  <uuid>550e8400-e29b-41d4-a716-446655440000</uuid>
  <memory unit='KiB'>8388608</memory>
  <vcpu placement='static'>4</vcpu>
  <os>
    <type arch='x86_64' machine='pc-q35-8.2'>hvm</type>
    <nvram>{}</nvram>
  </os>
  <devices>
    <disk type='file' device='disk' onehost:role='os-disk'>
      <target dev='sda' bus='sata'/>
    </disk>
  </devices>
</domain>"#,
            nvram_dir.join("win-lock-test_VARS.fd").display()
        );
        std::fs::write(&template_xml_path, template_xml).expect("write template");

        let oemdrv_path = base_path.join("oemdrv.iso");
        std::fs::write(&oemdrv_path, b"oemdrv-content").expect("write oemdrv");

        let storage = QemuImgStorage::new();
        let content_hash = storage
            .compute_content_hash(&oemdrv_path, &HashMap::new())
            .expect("compute content hash");
        let golden_master_path = depot_store_dir.join(format!(
            "ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-{content_hash}-r1.qcow2"
        ));
        storage
            .create_empty_disk(&golden_master_path, 20 * 1024 * 1024)
            .expect("create golden master");

        let storage_config = StorageDirectoriesConfiguration::new(
            depot_store_dir,
            depot_iso_dir,
            depot_backup_dir,
            nvram_dir,
            nvram_template,
            ovmf_code,
        );
        let isos = vec![
            "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/r1"
                .parse()
                .expect("valid iso tag"),
        ];
        let flavors = HashMap::from([(
            "looking-glass".to_string(),
            FlavorConfiguration::new_simple(oemdrv_path),
        )]);
        let instances = HashMap::from([(
            "win-lock-test".to_string(),
            InstanceConfiguration::new(
                "550e8400-e29b-41d4-a716-446655440000"
                    .parse()
                    .expect("valid uuid"),
                template_xml_path,
                "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/looking-glass/r1"
                    .parse()
                    .expect("valid tag"),
                "default",
            ),
        )]);
        let manifest = OnehostManifest::new("1.0", storage_config, isos, flavors, instances)
            .expect("valid manifest");
        let manifest_path = base_path.join("onehost.json");
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).expect("serialize manifest"),
        )
        .expect("write manifest");

        Self {
            temporary_directory,
            manifest_path,
            pool_directory,
            lock_path,
        }
    }

    fn xdg(&self) -> XdgBaseDirectories {
        let lock_path_value = self.lock_path.to_string_lossy().to_string();
        let home_value = self
            .temporary_directory
            .path()
            .to_string_lossy()
            .to_string();
        XdgBaseDirectories::from_environment_lookup(move |key| match key {
            LOCK_PATH_ENV_VAR => Some(lock_path_value.clone()),
            "HOME" => Some(home_value.clone()),
            _ => None,
        })
    }

    fn pool_xml(&self) -> String {
        format!(
            "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
            self.pool_directory.display()
        )
    }

    fn expected_lock_path(&self) -> PathBuf {
        self.lock_path.clone()
    }
}

#[test]
fn test_lock_path_defaults_to_host_global_path_and_rejects_relative_override() {
    let default_env = XdgBaseDirectories::from_environment_lookup(|_| None);
    let resolved_default =
        ProcessLockGuard::resolve_lock_path(&default_env).expect("resolve default lock path");
    assert_eq!(resolved_default, PathBuf::from(DEFAULT_HOST_LOCK_PATH));

    let relative_env = XdgBaseDirectories::from_environment_lookup(|key| match key {
        LOCK_PATH_ENV_VAR => Some("relative/onehost.lock".to_string()),
        _ => None,
    });
    assert!(matches!(
        ProcessLockGuard::resolve_lock_path(&relative_env),
        Err(ProcessLockError::RelativeLockPath { provided_path })
            if provided_path == std::path::Path::new("relative/onehost.lock")
    ));
}

#[test]
fn test_process_lock_acquires_blocks_second_caller_and_releases_on_drop() {
    let fixture = LockCliFixture::new();
    let xdg = fixture.xdg();

    let first_lock = ProcessLockGuard::acquire_from_environment(&xdg).expect("first lock succeeds");
    assert_eq!(first_lock.lock_path, fixture.expected_lock_path());
    assert!(first_lock.lock_path.exists());

    let second_attempt = ProcessLockGuard::acquire_from_environment(&xdg);
    assert!(matches!(
        second_attempt,
        Err(ProcessLockError::AlreadyLocked { ref path }) if *path == fixture.expected_lock_path()
    ));

    drop(first_lock);

    let reacquired = ProcessLockGuard::acquire_from_environment(&xdg)
        .expect("lock reacquires cleanly after drop");
    assert_eq!(reacquired.lock_path, fixture.expected_lock_path());
}

#[test]
fn test_mutating_commands_fail_immediately_when_lock_is_held() {
    let fixture = LockCliFixture::new();
    let xdg = fixture.xdg();
    let held_lock = ProcessLockGuard::acquire_from_environment(&xdg).expect("hold lock");

    let hypervisor = FakeHypervisor::new().with_pool_xml("default", fixture.pool_xml());
    let storage = QemuImgStorage::new();

    let mutating_commands = [
        Commands::Apply(ApplyArgs {
            instance: None,
            auto_approve: true,
        }),
        Commands::Destroy(DestroyArgs {
            instance: "win-lock-test".to_string(),
            force: true,
            auto_approve: true,
        }),
        Commands::Backup(BackupArgs {
            instance: "win-lock-test".to_string(),
            target_dir: Some(fixture.temporary_directory.path().join("backup-out")),
            crash_consistent: true,
            no_compress: false,
        }),
        Commands::Restore(RestoreArgs {
            backup_dir: fixture.temporary_directory.path().join("backup-in"),
            pool: Some("default".to_string()),
            allow_overwrite: false,
        }),
        Commands::Image(ImageCommand {
            action: ImageSubcommands::Build(ImageBuildArgs {
                tag: "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/looking-glass/r1".to_string(),
                scratch_dir: None,
                iso: None,
                memory: 8192,
                cpus: 8,
            }),
        }),
    ];

    let errors: Vec<CliError> = mutating_commands
        .into_iter()
        .map(|command| {
            let cli_args = Cli {
                manifest: Some(fixture.manifest_path.clone()),
                json: false,
                command,
            };
            let mut output = Vec::new();
            cli::dispatch_with_xdg(cli_args, &hypervisor, &storage, &xdg, &mut output)
                .expect_err("mutating command must fail while lock is held")
        })
        .collect();

    assert_eq!(errors.len(), 5);
    assert!(errors.iter().all(|error| matches!(
        error,
        CliError::ProcessLockError(ProcessLockError::AlreadyLocked { path })
            if *path == fixture.expected_lock_path()
    )));

    drop(held_lock);
}

#[test]
fn test_non_mutating_commands_succeed_while_lock_is_held() {
    let fixture = LockCliFixture::new();
    let xdg = fixture.xdg();
    let held_lock = ProcessLockGuard::acquire_from_environment(&xdg).expect("hold lock");

    let hypervisor = FakeHypervisor::new().with_pool_xml("default", fixture.pool_xml());
    let storage = QemuImgStorage::new();

    let plan_cli = Cli {
        manifest: Some(fixture.manifest_path.clone()),
        json: false,
        command: Commands::Plan(PlanArgs { instance: None }),
    };
    let mut plan_output = Vec::new();
    let plan_exit = cli::dispatch_with_xdg(plan_cli, &hypervisor, &storage, &xdg, &mut plan_output)
        .expect("plan must not be blocked by lock");
    assert_eq!(plan_exit, 0);

    let status_cli = Cli {
        manifest: Some(fixture.manifest_path.clone()),
        json: false,
        command: Commands::Status(StatusArgs { instance: None }),
    };
    let mut status_output = Vec::new();
    let status_exit =
        cli::dispatch_with_xdg(status_cli, &hypervisor, &storage, &xdg, &mut status_output)
            .expect("status must not be blocked by lock");
    assert_eq!(status_exit, 0);

    drop(held_lock);
}

#[test]
fn test_lock_is_released_after_mutating_command_completes_or_fails() {
    let fixture = LockCliFixture::new();
    let xdg = fixture.xdg();

    let hypervisor = FakeHypervisor::new().with_pool_xml("default", fixture.pool_xml());
    let storage = QemuImgStorage::new();

    // 1. Failing mutating command (nonexistent manifest) must still release lock
    let failing_apply = Cli {
        manifest: Some(fixture.temporary_directory.path().join("missing.json")),
        json: false,
        command: Commands::Apply(ApplyArgs {
            instance: None,
            auto_approve: true,
        }),
    };
    let mut fail_output = Vec::new();
    let fail_result =
        cli::dispatch_with_xdg(failing_apply, &hypervisor, &storage, &xdg, &mut fail_output);
    assert!(fail_result.is_err());

    // Lock must be free immediately after failure
    let lock_after_failure = ProcessLockGuard::acquire_from_environment(&xdg)
        .expect("lock released after failed command");
    drop(lock_after_failure);

    // 2. Successful mutating command must release lock upon completion
    let succeeding_apply = Cli {
        manifest: Some(fixture.manifest_path.clone()),
        json: false,
        command: Commands::Apply(ApplyArgs {
            instance: None,
            auto_approve: true,
        }),
    };
    let mut ok_output = Vec::new();
    let ok_exit = cli::dispatch_with_xdg(
        succeeding_apply,
        &hypervisor,
        &storage,
        &xdg,
        &mut ok_output,
    )
    .expect("apply succeeds");
    assert_eq!(ok_exit, 0);

    let lock_after_success = ProcessLockGuard::acquire_from_environment(&xdg)
        .expect("lock released after successful command");
    drop(lock_after_success);
}

#[test]
fn test_onehost_binary_exits_nonzero_with_lock_contention_error_across_processes() {
    let fixture = LockCliFixture::new();
    let xdg = fixture.xdg();
    let held_lock = ProcessLockGuard::acquire_from_environment(&xdg).expect("hold parent lock");

    let binary_output = std::process::Command::new(env!("CARGO_BIN_EXE_onehost"))
        .env(LOCK_PATH_ENV_VAR, &fixture.lock_path)
        .args([
            "apply",
            "--manifest",
            &fixture.manifest_path.display().to_string(),
            "--auto-approve",
        ])
        .output()
        .expect("spawn onehost binary");

    assert!(
        !binary_output.status.success(),
        "expected non-zero exit code when lock is held by another process"
    );
    let stderr_text = String::from_utf8_lossy(&binary_output.stderr);
    assert!(
        stderr_text.contains("already holds the exclusive lock"),
        "expected lock contention error on stderr, got: {stderr_text}"
    );

    drop(held_lock);
}
