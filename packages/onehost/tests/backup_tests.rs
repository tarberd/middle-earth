use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tempfile::tempdir;

use onehost::backup::model::{
    BackupConsistencyLevel, BackupManifest, BackupOptions, DiskBackupEntry, RestoreOptions,
};
use onehost::backup::{
    BackupEngine, BackupError, RestoreEngine, RestoreError, format_epoch_seconds_to_backup_dir_name,
};
use onehost::config::model::{
    FlavorConfiguration, InstanceConfiguration, InstanceUuid, OnehostManifest,
    StorageDirectoriesConfiguration,
};
use onehost::domain::element::DomainXmlElement;
use onehost::hypervisor::traits::{DomainInfo, DomainState};
use onehost::storage::qemu_img::QemuImgStorage;
use onehost_test_support::FakeHypervisor;

fn create_sample_domain_xml(
    instance_name: &str,
    instance_uuid: &str,
    disk_path: &Path,
    nvram_path: &Path,
) -> String {
    format!(
        "<domain type='kvm'>\
           <name>{instance_name}</name>\
           <uuid>{instance_uuid}</uuid>\
           <metadata>\
             <onehost:instance os-disk='sda' xmlns:onehost='https://middle-earth.internal/onehost'/>\
           </metadata>\
           <os>\
             <type arch='x86_64' machine='q35'>hvm</type>\
             <nvram>{}</nvram>\
           </os>\
           <devices>\
             <disk type='file' device='disk'>\
               <driver name='qemu' type='qcow2'/>\
               <source file='{}'/>\
               <target dev='sda' bus='sata'/>\
             </disk>\
           </devices>\
         </domain>",
        nvram_path.display(),
        disk_path.display()
    )
}

fn create_sample_multi_disk_domain_xml(
    instance_name: &str,
    instance_uuid: &str,
    disk1_path: &Path,
    disk2_path: &Path,
    nvram_path: &Path,
) -> String {
    format!(
        "<domain type='kvm'>\
           <name>{instance_name}</name>\
           <uuid>{instance_uuid}</uuid>\
           <metadata>\
             <onehost:instance os-disk='sda' xmlns:onehost='https://middle-earth.internal/onehost'/>\
           </metadata>\
           <os>\
             <type arch='x86_64' machine='q35'>hvm</type>\
             <nvram>{}</nvram>\
           </os>\
           <devices>\
             <disk type='file' device='disk'>\
               <driver name='qemu' type='qcow2'/>\
               <source file='{}'/>\
               <target dev='sda' bus='sata'/>\
             </disk>\
             <disk type='file' device='disk'>\
               <driver name='qemu' type='qcow2'/>\
               <source file='{}'/>\
               <target dev='sdb' bus='virtio'/>\
             </disk>\
           </devices>\
         </domain>",
        nvram_path.display(),
        disk1_path.display(),
        disk2_path.display()
    )
}

fn create_sample_pool_xml(pool_name: &str, target_path: &Path) -> String {
    format!(
        "<pool type='dir'>\
           <name>{pool_name}</name>\
           <target>\
             <path>{}</path>\
           </target>\
         </pool>",
        target_path.display()
    )
}

#[test]
fn test_offline_backup_success() {
    let instance_name = "win11-offline";
    let instance_uuid_literal = "a1b2c3d4-e5f6-4a5b-8c9d-0e1f2a3b4c5d";
    let temporary_directory = tempdir().expect("create tempdir");
    let depot_directory = temporary_directory.path().join("depot");
    let pool_directory = temporary_directory.path().join("pool");
    let backup_directory = depot_directory.join("backup");
    let nvram_directory = temporary_directory.path().join("nvram");

    std::fs::create_dir_all(&depot_directory).expect("create depot dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let storage = QemuImgStorage::new();

    let base_path = depot_directory.join("win11-base.qcow2");
    storage
        .create_empty_disk(&base_path, 20 * 1024 * 1024)
        .expect("create base disk");

    let overlay_path = pool_directory.join(format!("{instance_name}.qcow2"));
    storage
        .create_cow_overlay(&base_path, &overlay_path)
        .expect("create overlay");

    let nvram_path = nvram_directory.join(format!("{instance_name}_VARS.fd"));
    std::fs::write(&nvram_path, b"NVRAM_OFFLINE_DATA").expect("write nvram");

    let domain_xml = create_sample_domain_xml(
        instance_name,
        instance_uuid_literal,
        &overlay_path,
        &nvram_path,
    );

    let domain_info = DomainInfo {
        name: instance_name.to_string(),
        state: DomainState::Shutoff,
        vcpu_count: Some(4),
        memory_kib: Some(8_388_608),
        autostart: true,
    };

    let hypervisor = FakeHypervisor::new().with_domain(domain_info, &domain_xml);
    let engine = BackupEngine::new(&hypervisor, &storage);

    let options = BackupOptions {
        quiesce: true,
        compress: true,
        timestamp: Some("2026-09-26T20:00:00Z".to_string()),
    };

    let backup_manifest = engine
        .backup_instance(instance_name, &backup_directory, &options, None)
        .expect("Offline backup should succeed");

    assert_eq!(backup_manifest.instance_name, instance_name);
    assert_eq!(
        backup_manifest.instance_uuid.as_str(),
        instance_uuid_literal
    );
    assert_eq!(
        backup_manifest.consistency_level,
        BackupConsistencyLevel::Offline
    );
    assert_eq!(backup_manifest.disks.len(), 1);
    assert_eq!(backup_manifest.disks[0].target_device, "sda");
    assert_eq!(backup_manifest.disks[0].archive_filename, "sda.qcow2");
    assert_eq!(
        backup_manifest.disks[0].virtual_size_bytes,
        20 * 1024 * 1024
    );
    let expected_base_sha256 = storage
        .compute_file_sha256(&base_path)
        .expect("compute base image sha256");
    assert_eq!(expected_base_sha256.len(), 64);
    assert_eq!(
        backup_manifest.golden_master_sha256.as_deref(),
        Some(expected_base_sha256.as_str())
    );

    // Physical file assertions
    let archive_path = backup_directory.join("sda.qcow2");
    assert!(archive_path.exists(), "Archive file must exist on disk");
    let inspection = storage
        .inspect_image(&archive_path)
        .expect("inspect archive");
    assert_eq!(inspection.format, "qcow2");
    assert_eq!(inspection.virtual_size_bytes, 20 * 1024 * 1024);
    assert_eq!(inspection.backing_file, Some(base_path));

    let nvram_backup = backup_directory.join("nvram.fd");
    assert!(nvram_backup.exists(), "NVRAM file must exist in backup");
    assert_eq!(
        std::fs::read(&nvram_backup).expect("read nvram"),
        b"NVRAM_OFFLINE_DATA"
    );

    let snapshot = hypervisor.snapshot();
    assert_eq!(
        snapshot
            .domains
            .get(instance_name)
            .map(|entry| entry.info.state),
        Some(DomainState::Shutoff)
    );
    let devices = &snapshot
        .domains
        .get(instance_name)
        .expect("block devices")
        .block_devices;
    assert_eq!(devices[0].source_file, Some(overlay_path));
    assert!(
        !pool_directory
            .join(format!("{instance_name}.sda.snap"))
            .exists(),
        "Offline backup should not create snapshots"
    );
}

#[test]
fn test_online_backup_vss_quiesced_success() {
    let instance_name = "win11-online";
    let instance_uuid_literal = "b2c3d4e5-f6a7-4b5c-8d9e-1f2a3b4c5d6e";
    let temporary_directory = tempdir().expect("create tempdir");
    let depot_directory = temporary_directory.path().join("depot");
    let pool_directory = temporary_directory.path().join("pool");
    let backup_directory = depot_directory.join("backup");
    let nvram_directory = temporary_directory.path().join("nvram");

    std::fs::create_dir_all(&depot_directory).expect("create depot dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let storage = QemuImgStorage::new();

    let base_path = depot_directory.join("win11-base.qcow2");
    storage
        .create_empty_disk(&base_path, 20 * 1024 * 1024)
        .expect("create base disk");

    let overlay_path = pool_directory.join(format!("{instance_name}.qcow2"));
    storage
        .create_cow_overlay(&base_path, &overlay_path)
        .expect("create overlay");

    let nvram_path = nvram_directory.join(format!("{instance_name}_VARS.fd"));
    std::fs::write(&nvram_path, b"NVRAM_ONLINE_DATA").expect("write nvram");

    let domain_xml = create_sample_domain_xml(
        instance_name,
        instance_uuid_literal,
        &overlay_path,
        &nvram_path,
    );

    let domain_info = DomainInfo {
        name: instance_name.to_string(),
        state: DomainState::Running,
        vcpu_count: Some(8),
        memory_kib: Some(16_777_216),
        autostart: true,
    };

    let hypervisor = FakeHypervisor::new().with_domain(domain_info, &domain_xml);
    let engine = BackupEngine::new(&hypervisor, &storage);

    let options = BackupOptions {
        quiesce: true,
        compress: true,
        timestamp: Some("2026-09-26T21:00:00Z".to_string()),
    };

    let backup_manifest = engine
        .backup_instance(instance_name, &backup_directory, &options, None)
        .expect("Online backup should succeed");

    assert_eq!(
        backup_manifest.consistency_level,
        BackupConsistencyLevel::VssQuiesced
    );

    let snapshot = hypervisor.snapshot();
    assert_eq!(
        snapshot
            .domains
            .get(instance_name)
            .map(|entry| entry.info.state),
        Some(DomainState::Running)
    );
    let devices = &snapshot
        .domains
        .get(instance_name)
        .expect("block devices")
        .block_devices;
    assert_eq!(devices[0].source_file, Some(overlay_path.clone()));
    assert!(
        !pool_directory
            .join(format!("{instance_name}.sda.snap"))
            .exists(),
        "temporary snapshot overlay must be collapsed and unlinked"
    );

    // Physical disk state verification
    let archive_path = backup_directory.join("sda.qcow2");
    assert!(archive_path.exists());
    assert!(storage.check_image(&archive_path).is_ok());

    let nvram_backup = backup_directory.join("nvram.fd");
    assert!(nvram_backup.exists());

    let snapshot_path = pool_directory.join(format!("{instance_name}.sda.snap"));
    assert!(
        !snapshot_path.exists(),
        "Temporary .snap overlay should be unlinked after successful blockcommit"
    );
}

#[test]
fn test_online_backup_quiesce_fallback_to_crash_consistent() {
    let instance_name = "win11-fallback";
    let instance_uuid_literal = "c3d4e5f6-a7b8-4c5d-9e1f-2a3b4c5d6e7f";
    let temporary_directory = tempdir().expect("create tempdir");
    let depot_directory = temporary_directory.path().join("depot");
    let pool_directory = temporary_directory.path().join("pool");
    let backup_directory = depot_directory.join("backup");
    let nvram_directory = temporary_directory.path().join("nvram");

    std::fs::create_dir_all(&depot_directory).expect("create depot dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let storage = QemuImgStorage::new();

    let base_path = depot_directory.join("win11-base.qcow2");
    storage
        .create_empty_disk(&base_path, 20 * 1024 * 1024)
        .expect("create base disk");

    let overlay_path = pool_directory.join(format!("{instance_name}.qcow2"));
    storage
        .create_cow_overlay(&base_path, &overlay_path)
        .expect("create overlay");

    let nvram_path = nvram_directory.join(format!("{instance_name}_VARS.fd"));
    std::fs::write(&nvram_path, b"NVRAM_FALLBACK_DATA").expect("write nvram");

    let domain_xml = create_sample_domain_xml(
        instance_name,
        instance_uuid_literal,
        &overlay_path,
        &nvram_path,
    );

    let domain_info = DomainInfo {
        name: instance_name.to_string(),
        state: DomainState::Running,
        vcpu_count: Some(4),
        memory_kib: Some(8_388_608),
        autostart: true,
    };

    let hypervisor = FakeHypervisor::new()
        .with_domain(domain_info, &domain_xml)
        .with_quiesce_failure(true);

    let engine = BackupEngine::new(&hypervisor, &storage);

    let options = BackupOptions {
        quiesce: true,
        compress: true,
        timestamp: Some("2026-09-26T22:00:00Z".to_string()),
    };

    let backup_manifest = engine
        .backup_instance(instance_name, &backup_directory, &options, None)
        .expect("Backup should succeed via crash-consistent fallback");

    assert_eq!(
        backup_manifest.consistency_level,
        BackupConsistencyLevel::CrashConsistent
    );

    let snapshot = hypervisor.snapshot();
    assert_eq!(
        snapshot
            .domains
            .get(instance_name)
            .map(|entry| entry.info.state),
        Some(DomainState::Running)
    );
    let devices = &snapshot
        .domains
        .get(instance_name)
        .expect("block devices")
        .block_devices;
    assert_eq!(devices[0].source_file, Some(overlay_path.clone()));

    // Physical disk state verification
    let archive_path = backup_directory.join("sda.qcow2");
    assert!(archive_path.exists());
    assert!(storage.check_image(&archive_path).is_ok());

    let nvram_backup = backup_directory.join("nvram.fd");
    assert!(nvram_backup.exists());

    let snapshot_path = pool_directory.join(format!("{instance_name}.sda.snap"));
    assert!(!snapshot_path.exists());
}

#[test]
fn test_online_backup_raii_guard_triggers_blockcommit_on_failure() {
    let instance_name = "win11-raii-test";
    let instance_uuid_literal = "d4e5f6a7-b8c9-4d5e-1f2a-3b4c5d6e7f8a";
    let temporary_directory = tempdir().expect("create tempdir");
    let pool_directory = temporary_directory.path().join("pool");
    let backup_directory = temporary_directory.path().join("backup");
    let nvram_directory = temporary_directory.path().join("nvram");

    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let storage = QemuImgStorage::new();

    // The domain disk overlay_path is deliberately absent from disk so that
    // inspect_image fails after snapshot creation, triggering the RAII guard blockcommit.
    let overlay_path = pool_directory.join(format!("{instance_name}.qcow2"));

    let nvram_path = nvram_directory.join(format!("{instance_name}_VARS.fd"));
    std::fs::write(&nvram_path, b"NVRAM_RAII_DATA").expect("write nvram");

    let domain_xml = create_sample_domain_xml(
        instance_name,
        instance_uuid_literal,
        &overlay_path,
        &nvram_path,
    );

    let domain_info = DomainInfo {
        name: instance_name.to_string(),
        state: DomainState::Running,
        vcpu_count: Some(4),
        memory_kib: Some(8_388_608),
        autostart: true,
    };

    let hypervisor = FakeHypervisor::new().with_domain(domain_info, &domain_xml);
    let engine = BackupEngine::new(&hypervisor, &storage);

    let options = BackupOptions::default();

    let backup_result = engine.backup_instance(instance_name, &backup_directory, &options, None);

    assert!(
        backup_result.is_err(),
        "Backup must fail when storage conversion errors"
    );

    let snapshot = hypervisor.snapshot();
    let devices = &snapshot
        .domains
        .get(instance_name)
        .expect("block devices")
        .block_devices;
    assert_eq!(
        devices[0].source_file,
        Some(overlay_path),
        "RAII guard must execute blockcommit when conversion fails to restore base disk"
    );
    assert!(
        !pool_directory
            .join(format!("{instance_name}.sda.snap"))
            .exists(),
        "RAII guard must unlink temporary .snap overlay after rollback blockcommit"
    );
}

#[test]
fn test_multi_disk_atomic_snapshot_backup() {
    let instance_name = "win11-multidisk";
    let instance_uuid_literal = "e5f6a7b8-c9d0-4e1f-2a3b-4c5d6e7f8a9b";
    let temporary_directory = tempdir().expect("create tempdir");
    let depot_directory = temporary_directory.path().join("depot");
    let pool_directory = temporary_directory.path().join("pool");
    let backup_directory = depot_directory.join("backup");
    let nvram_directory = temporary_directory.path().join("nvram");

    std::fs::create_dir_all(&depot_directory).expect("create depot dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let storage = QemuImgStorage::new();

    let base_path = depot_directory.join("win11-base.qcow2");
    storage
        .create_empty_disk(&base_path, 20 * 1024 * 1024)
        .expect("create base disk");

    let disk1_path = pool_directory.join(format!("{instance_name}.qcow2"));
    storage
        .create_cow_overlay(&base_path, &disk1_path)
        .expect("create disk1 overlay");

    let disk2_path = pool_directory.join(format!("{instance_name}_data.qcow2"));
    storage
        .create_empty_disk(&disk2_path, 10 * 1024 * 1024)
        .expect("create disk2");

    let nvram_path = nvram_directory.join(format!("{instance_name}_VARS.fd"));
    std::fs::write(&nvram_path, b"NVRAM_MULTIDISK_DATA").expect("write nvram");

    let domain_xml = create_sample_multi_disk_domain_xml(
        instance_name,
        instance_uuid_literal,
        &disk1_path,
        &disk2_path,
        &nvram_path,
    );

    let domain_info = DomainInfo {
        name: instance_name.to_string(),
        state: DomainState::Running,
        vcpu_count: Some(8),
        memory_kib: Some(16_777_216),
        autostart: true,
    };

    let hypervisor = FakeHypervisor::new().with_domain(domain_info, &domain_xml);
    let engine = BackupEngine::new(&hypervisor, &storage);

    let options = BackupOptions::default();

    let backup_manifest = engine
        .backup_instance(instance_name, &backup_directory, &options, None)
        .expect("Multi-disk backup should succeed");

    assert_eq!(backup_manifest.disks.len(), 2);

    let snapshot = hypervisor.snapshot();
    let devices = &snapshot
        .domains
        .get(instance_name)
        .expect("block devices")
        .block_devices;
    assert_eq!(devices.len(), 2);
    assert_eq!(devices[0].source_file, Some(disk1_path.clone()));
    assert_eq!(devices[1].source_file, Some(disk2_path.clone()));

    // Physical disk state verification
    let sda_archive = backup_directory.join("sda.qcow2");
    let sdb_archive = backup_directory.join("sdb.qcow2");
    assert!(sda_archive.exists());
    assert!(sdb_archive.exists());
    assert!(storage.check_image(&sda_archive).is_ok());
    assert!(storage.check_image(&sdb_archive).is_ok());

    let nvram_backup = backup_directory.join("nvram.fd");
    assert!(nvram_backup.exists());

    let snap1 = pool_directory.join(format!("{instance_name}.sda.snap"));
    let snap2 = pool_directory.join(format!("{instance_name}_data.sdb.snap"));
    assert!(!snap1.exists(), "Snapshot 1 overlay must be unlinked");
    assert!(!snap2.exists(), "Snapshot 2 overlay must be unlinked");
}

#[test]
fn test_backup_fails_when_no_disks_attached() {
    let instance_name = "win11-nodisks";
    let instance_uuid_literal = "f5e4d3c2-b1a0-4f9e-8d7c-6b5a4e3d2c1b";
    let temporary_directory = tempdir().expect("create tempdir");
    let nvram_path = temporary_directory.path().join("win11-nodisks_VARS.fd");
    std::fs::write(&nvram_path, b"NVRAM").expect("write nvram");

    let domain_xml = format!(
        "<domain type='kvm'>\
           <name>{instance_name}</name>\
           <uuid>{instance_uuid_literal}</uuid>\
           <os>\
             <type arch='x86_64' machine='q35'>hvm</type>\
             <nvram>{}</nvram>\
           </os>\
           <devices>\
           </devices>\
         </domain>",
        nvram_path.display()
    );

    let domain_info = DomainInfo {
        name: instance_name.to_string(),
        state: DomainState::Running,
        vcpu_count: Some(2),
        memory_kib: Some(4_194_304),
        autostart: false,
    };

    let hypervisor = FakeHypervisor::new().with_domain(domain_info, domain_xml);
    let storage = QemuImgStorage::new();
    let engine = BackupEngine::new(&hypervisor, &storage);

    let backup_directory = temporary_directory.path().join("backup");
    let options = BackupOptions::default();

    let backup_result = engine.backup_instance(instance_name, &backup_directory, &options, None);

    assert!(
        matches!(backup_result, Err(BackupError::NoDisksFound { .. })),
        "Backup must fail with NoDisksFound when VM has no disks"
    );
}

#[test]
fn test_restore_engine_success() {
    let instance_name = "win11-restore";
    let instance_uuid_literal = "01234567-89ab-4cde-f012-3456789abcde";
    let temporary_directory = tempdir().expect("create tempdir");
    let backup_directory = temporary_directory.path().join("backup");
    let pool_directory = temporary_directory.path().join("pool");
    let depot_store_directory = temporary_directory.path().join("depot");
    let nvram_directory = temporary_directory.path().join("nvram");

    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&depot_store_directory).expect("create depot dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let pool_name = "default";
    let pool_xml = create_sample_pool_xml(pool_name, &pool_directory);
    let hypervisor = FakeHypervisor::new().with_pool_xml(pool_name, &pool_xml);

    let storage = QemuImgStorage::new();

    let golden_master_filename = "win11-26300-looking-glass-hash123.qcow2";
    let depot_golden_master_path = depot_store_directory.join(golden_master_filename);
    storage
        .create_empty_disk(&depot_golden_master_path, 20 * 1024 * 1024)
        .expect("create depot golden master");

    let pool_golden_master_path = pool_directory.join(golden_master_filename);

    let overlay_disk_path = pool_directory.join(format!("{instance_name}.qcow2"));
    let nvram_target_path = nvram_directory.join(format!("{instance_name}_VARS.fd"));

    let domain_xml = create_sample_domain_xml(
        instance_name,
        instance_uuid_literal,
        &overlay_disk_path,
        &nvram_target_path,
    );

    let backup_sda_path = backup_directory.join("sda.qcow2");
    storage
        .create_empty_disk(&backup_sda_path, 20 * 1024 * 1024)
        .expect("create backup sda disk");

    let depot_golden_master_sha256 = storage
        .compute_file_sha256(&depot_golden_master_path)
        .expect("hash depot golden master");

    let manifest = BackupManifest {
        instance_name: instance_name.to_string(),
        instance_uuid: InstanceUuid::parse(instance_uuid_literal).expect("Valid UUID"),
        timestamp: "2026-09-26T20:00:00Z".to_string(),
        consistency_level: BackupConsistencyLevel::VssQuiesced,
        storage_pool: Some(pool_name.to_string()),
        base_image_tag: Some("win11/26300/looking-glass".to_string()),
        golden_master_filename: Some(golden_master_filename.to_string()),
        golden_master_sha256: Some(depot_golden_master_sha256),
        disks: vec![DiskBackupEntry {
            target_device: "sda".to_string(),
            archive_filename: "sda.qcow2".to_string(),
            virtual_size_bytes: 20 * 1024 * 1024,
            archive_size_bytes: 1_500_000,
            backing_file: Some(pool_golden_master_path.clone()),
        }],
        domain_xml_filename: "domain.xml".to_string(),
        nvram_filename: "nvram.fd".to_string(),
    };

    let manifest_json = serde_json::to_string_pretty(&manifest).expect("Valid JSON");
    std::fs::write(backup_directory.join("manifest.json"), manifest_json).expect("write manifest");
    std::fs::write(backup_directory.join("domain.xml"), &domain_xml).expect("write domain xml");
    std::fs::write(backup_directory.join("nvram.fd"), b"NVRAM_BINARY_DATA").expect("write nvram");

    let restore_engine = RestoreEngine::new(&hypervisor, &storage);
    let options = RestoreOptions {
        target_pool: Some(pool_name.to_string()),
        depot_store_dir: Some(depot_store_directory),
        nvram_dir: None,
        allow_overwrite: false,
    };

    let restore_result = restore_engine.restore_instance(&backup_directory, &options, None);
    assert!(
        restore_result.is_ok(),
        "Restore should succeed without errors"
    );

    // Verify physical storage state
    assert!(
        pool_golden_master_path.exists(),
        "Base image should be copied to target pool cache"
    );
    assert!(storage.inspect_image(&pool_golden_master_path).is_ok());

    assert!(
        overlay_disk_path.exists(),
        "Restored overlay disk must exist in target pool"
    );
    let restored_inspection = storage
        .inspect_image(&overlay_disk_path)
        .expect("inspect restored overlay");
    assert_eq!(restored_inspection.format, "qcow2");
    assert_eq!(
        restored_inspection.backing_file,
        Some(pool_golden_master_path)
    );

    assert!(
        nvram_target_path.exists(),
        "NVRAM should be restored to host path from domain XML"
    );
    assert_eq!(
        std::fs::read(&nvram_target_path).expect("read nvram"),
        b"NVRAM_BINARY_DATA"
    );

    let snapshot = hypervisor.snapshot();
    assert!(
        snapshot.domains.contains_key(instance_name),
        "Domain should be registered with hypervisor"
    );
    assert_eq!(
        snapshot
            .domains
            .get(instance_name)
            .map(|entry| entry.info.state),
        Some(DomainState::Shutoff)
    );
    assert!(
        snapshot
            .domains
            .get(instance_name)
            .is_some_and(|entry| !entry.xml.is_empty()),
        "Domain XML should be defined in hypervisor"
    );
    assert!(
        snapshot.storage_pools.contains_key(pool_name),
        "Target storage pool should exist in hypervisor"
    );
}

#[test]
fn test_restore_engine_rejects_already_existing_domain() {
    let instance_name = "win11-existing";
    let instance_uuid_literal = "12345678-9abc-4def-0123-456789abcdef";
    let temporary_directory = tempdir().expect("create tempdir");
    let backup_directory = temporary_directory.path().join("backup");
    let pool_directory = temporary_directory.path().join("pool");
    let nvram_directory = temporary_directory.path().join("nvram");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let disk_path = pool_directory.join("existing.qcow2");
    let nvram_path = nvram_directory.join("existing_VARS.fd");

    let domain_xml = create_sample_domain_xml(
        instance_name,
        instance_uuid_literal,
        &disk_path,
        &nvram_path,
    );
    let domain_info = DomainInfo {
        name: instance_name.to_string(),
        state: DomainState::Shutoff,
        vcpu_count: Some(4),
        memory_kib: Some(8_388_608),
        autostart: true,
    };

    let hypervisor = FakeHypervisor::new().with_domain(domain_info, &domain_xml);

    let manifest = BackupManifest {
        instance_name: instance_name.to_string(),
        instance_uuid: InstanceUuid::parse(instance_uuid_literal).expect("Valid UUID"),
        timestamp: "2026-09-26T20:00:00Z".to_string(),
        consistency_level: BackupConsistencyLevel::Offline,
        storage_pool: Some("default".to_string()),
        base_image_tag: None,
        golden_master_filename: None,
        golden_master_sha256: None,
        disks: vec![DiskBackupEntry {
            target_device: "sda".to_string(),
            archive_filename: "sda.qcow2".to_string(),
            virtual_size_bytes: 20 * 1024 * 1024,
            archive_size_bytes: 1_000_000,
            backing_file: None,
        }],
        domain_xml_filename: "domain.xml".to_string(),
        nvram_filename: "nvram.fd".to_string(),
    };

    let manifest_json = serde_json::to_string_pretty(&manifest).expect("Valid JSON");
    std::fs::write(backup_directory.join("manifest.json"), manifest_json).expect("write manifest");

    let storage = QemuImgStorage::new();
    let restore_engine = RestoreEngine::new(&hypervisor, &storage);
    let options = RestoreOptions {
        allow_overwrite: false,
        ..Default::default()
    };

    let restore_result = restore_engine.restore_instance(&backup_directory, &options, None);

    assert!(
        matches!(
            restore_result,
            Err(RestoreError::DomainAlreadyExists { .. })
        ),
        "Restore must reject overwriting existing domain when allow_overwrite is false"
    );
}

#[test]
fn test_restore_engine_allows_overwrite_when_flag_set() {
    let instance_name = "win11-overwrite";
    let instance_uuid_literal = "23456789-abcd-4ef0-1234-56789abcdef0";
    let temporary_directory = tempdir().expect("create tempdir");
    let backup_directory = temporary_directory.path().join("backup");
    let pool_directory = temporary_directory.path().join("pool");
    let nvram_directory = temporary_directory.path().join("nvram");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let pool_name = "default";
    let pool_xml = create_sample_pool_xml(pool_name, &pool_directory);

    let disk_path = pool_directory.join(format!("{instance_name}.qcow2"));
    let nvram_path = nvram_directory.join(format!("{instance_name}_VARS.fd"));

    let domain_xml = create_sample_domain_xml(
        instance_name,
        instance_uuid_literal,
        &disk_path,
        &nvram_path,
    );
    let domain_info = DomainInfo {
        name: instance_name.to_string(),
        state: DomainState::Shutoff,
        vcpu_count: Some(4),
        memory_kib: Some(8_388_608),
        autostart: true,
    };

    let hypervisor = FakeHypervisor::new()
        .with_domain(domain_info, &domain_xml)
        .with_pool_xml(pool_name, &pool_xml);

    let storage = QemuImgStorage::new();
    storage
        .create_empty_disk(&backup_directory.join("sda.qcow2"), 20 * 1024 * 1024)
        .expect("create sda disk");

    let manifest = BackupManifest {
        instance_name: instance_name.to_string(),
        instance_uuid: InstanceUuid::parse(instance_uuid_literal).expect("Valid UUID"),
        timestamp: "2026-09-26T20:00:00Z".to_string(),
        consistency_level: BackupConsistencyLevel::Offline,
        storage_pool: Some(pool_name.to_string()),
        base_image_tag: None,
        golden_master_filename: None,
        golden_master_sha256: None,
        disks: vec![DiskBackupEntry {
            target_device: "sda".to_string(),
            archive_filename: "sda.qcow2".to_string(),
            virtual_size_bytes: 20 * 1024 * 1024,
            archive_size_bytes: 1_000_000,
            backing_file: None,
        }],
        domain_xml_filename: "domain.xml".to_string(),
        nvram_filename: "nvram.fd".to_string(),
    };

    let manifest_json = serde_json::to_string_pretty(&manifest).expect("Valid JSON");
    std::fs::write(backup_directory.join("manifest.json"), manifest_json).expect("write manifest");
    std::fs::write(backup_directory.join("domain.xml"), &domain_xml).expect("write domain xml");
    std::fs::write(backup_directory.join("nvram.fd"), b"NVRAM_DATA").expect("write nvram");

    let restore_engine = RestoreEngine::new(&hypervisor, &storage);
    let options = RestoreOptions {
        allow_overwrite: true,
        target_pool: Some(pool_name.to_string()),
        ..Default::default()
    };

    let restore_result = restore_engine.restore_instance(&backup_directory, &options, None);
    assert!(
        restore_result.is_ok(),
        "Restore must proceed when allow_overwrite is true"
    );
    assert!(disk_path.exists());
    assert!(nvram_path.exists());
}

#[test]
fn test_restore_engine_fails_when_base_image_not_found() {
    let instance_name = "win11-missing-base";
    let instance_uuid_literal = "3456789a-bcde-4f01-2345-6789abcdef01";
    let temporary_directory = tempdir().expect("create tempdir");
    let backup_directory = temporary_directory.path().join("backup");
    let pool_directory = temporary_directory.path().join("pool");
    let depot_store_dir = temporary_directory.path().join("depot");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&depot_store_dir).expect("create depot dir");

    let storage = QemuImgStorage::new();
    let pool_name = "default";
    let pool_xml = create_sample_pool_xml(pool_name, &pool_directory);

    let hypervisor = FakeHypervisor::new().with_pool_xml(pool_name, &pool_xml);

    let manifest = BackupManifest {
        instance_name: instance_name.to_string(),
        instance_uuid: InstanceUuid::parse(instance_uuid_literal).expect("Valid UUID"),
        timestamp: "2026-09-26T20:00:00Z".to_string(),
        consistency_level: BackupConsistencyLevel::Offline,
        storage_pool: Some(pool_name.to_string()),
        base_image_tag: Some("win11/26300/looking-glass".to_string()),
        golden_master_filename: Some("missing-master.qcow2".to_string()),
        golden_master_sha256: Some(
            "0000000000000000000000000000000000000000000000000000000000000000".to_string(),
        ),
        disks: vec![DiskBackupEntry {
            target_device: "sda".to_string(),
            archive_filename: "sda.qcow2".to_string(),
            virtual_size_bytes: 20 * 1024 * 1024,
            archive_size_bytes: 1_000_000,
            backing_file: Some(PathBuf::from(format!(
                "{}/missing-master.qcow2",
                pool_directory.display()
            ))),
        }],
        domain_xml_filename: "domain.xml".to_string(),
        nvram_filename: "nvram.fd".to_string(),
    };

    let manifest_json = serde_json::to_string_pretty(&manifest).expect("Valid JSON");
    std::fs::write(backup_directory.join("manifest.json"), manifest_json).expect("write manifest");
    storage
        .create_empty_disk(&backup_directory.join("sda.qcow2"), 20 * 1024 * 1024)
        .expect("create sda disk");

    let restore_engine = RestoreEngine::new(&hypervisor, &storage);
    let options = RestoreOptions {
        target_pool: Some(pool_name.to_string()),
        depot_store_dir: Some(depot_store_dir),
        ..Default::default()
    };

    let restore_result = restore_engine.restore_instance(&backup_directory, &options, None);

    assert!(
        matches!(restore_result, Err(RestoreError::BaseImageNotFound { .. })),
        "Restore must fail when golden master base image is missing from store"
    );
}

#[test]
fn test_restore_engine_rejects_missing_base_image_checksum() {
    let temporary_directory = tempdir().expect("create tempdir");
    let pool_directory = temporary_directory.path().join("pool");
    let backup_directory = temporary_directory.path().join("backup-missing-sha256");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");

    let storage = QemuImgStorage::new();
    let pool_name = "default";
    let pool_xml = create_sample_pool_xml(pool_name, &pool_directory);
    let hypervisor = FakeHypervisor::new().with_pool_xml(pool_name, &pool_xml);

    let manifest = BackupManifest {
        instance_name: "win11-missing-sha256".to_string(),
        instance_uuid: InstanceUuid::parse("f1f2f3f4-1111-2222-3333-444455556666")
            .expect("Valid UUID"),
        timestamp: "2026-09-26T20:00:00Z".to_string(),
        consistency_level: BackupConsistencyLevel::Offline,
        storage_pool: Some(pool_name.to_string()),
        base_image_tag: None,
        golden_master_filename: Some("base.qcow2".to_string()),
        golden_master_sha256: None,
        disks: vec![DiskBackupEntry {
            target_device: "sda".to_string(),
            archive_filename: "sda.qcow2".to_string(),
            virtual_size_bytes: 20 * 1024 * 1024,
            archive_size_bytes: 1_000_000,
            backing_file: Some(pool_directory.join("base.qcow2")),
        }],
        domain_xml_filename: "domain.xml".to_string(),
        nvram_filename: "nvram.fd".to_string(),
    };

    let manifest_json = serde_json::to_string_pretty(&manifest).expect("Valid JSON");
    std::fs::write(backup_directory.join("manifest.json"), manifest_json).expect("write manifest");

    let restore_engine = RestoreEngine::new(&hypervisor, &storage);
    let options = RestoreOptions {
        target_pool: Some(pool_name.to_string()),
        ..Default::default()
    };

    let restore_result = restore_engine.restore_instance(&backup_directory, &options, None);
    assert!(
        matches!(
            restore_result,
            Err(RestoreError::MissingBaseImageChecksum { ref filename }) if filename == "base.qcow2"
        ),
        "Expected MissingBaseImageChecksum error, got: {restore_result:?}"
    );
}

#[test]
fn test_restore_engine_empty_disks_validation() {
    let instance_name = "win11-empty-disks";
    let instance_uuid_literal = "456789ab-cdef-4012-3456-789abcdef012";
    let temporary_directory = tempdir().expect("create tempdir");
    let backup_directory = temporary_directory.path().join("backup");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");

    let hypervisor = FakeHypervisor::new();

    let manifest = BackupManifest {
        instance_name: instance_name.to_string(),
        instance_uuid: InstanceUuid::parse(instance_uuid_literal).expect("Valid UUID"),
        timestamp: "2026-09-26T20:00:00Z".to_string(),
        consistency_level: BackupConsistencyLevel::Offline,
        storage_pool: Some("default".to_string()),
        base_image_tag: None,
        golden_master_filename: None,
        golden_master_sha256: None,
        disks: Vec::new(),
        domain_xml_filename: "domain.xml".to_string(),
        nvram_filename: "nvram.fd".to_string(),
    };

    let manifest_json = serde_json::to_string_pretty(&manifest).expect("Valid JSON");
    std::fs::write(backup_directory.join("manifest.json"), manifest_json).expect("write manifest");

    let storage = QemuImgStorage::new();
    let restore_engine = RestoreEngine::new(&hypervisor, &storage);
    let options = RestoreOptions::default();

    let restore_result = restore_engine.restore_instance(&backup_directory, &options, None);

    assert!(
        matches!(restore_result, Err(RestoreError::EmptyDisks { .. })),
        "Restore must fail when manifest has no disk entries"
    );
}

#[test]
fn test_format_epoch_seconds_to_backup_dir_name_produces_sortable_utc_timestamp() {
    assert_eq!(
        format_epoch_seconds_to_backup_dir_name(0),
        "1970-01-01T00-00-00Z"
    );
    assert_eq!(
        format_epoch_seconds_to_backup_dir_name(1_797_283_731),
        "2026-12-14T21-28-51Z"
    );
}

#[test]
fn test_restore_engine_rejects_mismatched_cached_golden_master_sha256() {
    let instance_name = "win11-checksum-cached";
    let instance_uuid_literal = "56789abc-def0-4123-4567-89abcdef0123";
    let temporary_directory = tempdir().expect("create tempdir");
    let pool_directory = temporary_directory.path().join("pool");
    let backup_directory = temporary_directory.path().join("backup");
    let nvram_directory = temporary_directory.path().join("nvram");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let storage = QemuImgStorage::new();
    let golden_master_filename = "win11-master-rebuilt.qcow2";
    let pool_master_path = pool_directory.join(golden_master_filename);
    storage
        .create_empty_disk(&pool_master_path, 20 * 1024 * 1024)
        .expect("create cached golden master");

    let backup_sda_path = backup_directory.join("sda.qcow2");
    storage
        .create_empty_disk(&backup_sda_path, 20 * 1024 * 1024)
        .expect("create backup sda");

    let overlay_path = pool_directory.join(format!("{instance_name}.qcow2"));
    let nvram_path = nvram_directory.join(format!("{instance_name}_VARS.fd"));
    let domain_xml = create_sample_domain_xml(
        instance_name,
        instance_uuid_literal,
        &overlay_path,
        &nvram_path,
    );

    let wrong_sha256 = "0".repeat(64);
    let manifest = BackupManifest {
        instance_name: instance_name.to_string(),
        instance_uuid: InstanceUuid::parse(instance_uuid_literal).expect("Valid UUID"),
        timestamp: "2026-12-15T00:00:00Z".to_string(),
        consistency_level: BackupConsistencyLevel::VssQuiesced,
        storage_pool: Some("default".to_string()),
        base_image_tag: Some("win11/26300/looking-glass".to_string()),
        golden_master_filename: Some(golden_master_filename.to_string()),
        golden_master_sha256: Some(wrong_sha256.clone()),
        disks: vec![DiskBackupEntry {
            target_device: "sda".to_string(),
            archive_filename: "sda.qcow2".to_string(),
            virtual_size_bytes: 20 * 1024 * 1024,
            archive_size_bytes: 200_000,
            backing_file: Some(pool_master_path.clone()),
        }],
        domain_xml_filename: "domain.xml".to_string(),
        nvram_filename: "nvram.fd".to_string(),
    };

    std::fs::write(
        backup_directory.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).expect("serialize manifest"),
    )
    .expect("write manifest");
    std::fs::write(backup_directory.join("domain.xml"), &domain_xml).expect("write domain xml");
    std::fs::write(backup_directory.join("nvram.fd"), b"NVRAM").expect("write nvram");

    let pool_xml = create_sample_pool_xml("default", &pool_directory);
    let hypervisor = FakeHypervisor::new().with_pool_xml("default", &pool_xml);
    let restore_engine = RestoreEngine::new(&hypervisor, &storage);
    let options = RestoreOptions {
        target_pool: Some("default".to_string()),
        ..Default::default()
    };

    let error = restore_engine
        .restore_instance(&backup_directory, &options, None)
        .expect_err("Restore must fail on cached golden master SHA-256 mismatch");

    assert!(
        matches!(
            &error,
            RestoreError::BaseImageChecksumMismatch { expected, actual, .. }
            if expected == &wrong_sha256 && actual.len() == 64 && actual != &wrong_sha256
        ),
        "Unexpected restore error: {error:?}"
    );
    assert!(
        !overlay_path.exists(),
        "Overlay must not be created when golden master checksum fails"
    );
    assert!(!hypervisor.snapshot().domains.contains_key(instance_name));
}

#[test]
fn test_restore_engine_rejects_mismatched_depot_golden_master_sha256_before_copy() {
    let instance_name = "win11-checksum-depot";
    let instance_uuid_literal = "6789abcd-ef01-4234-5678-9abcdef01234";
    let temporary_directory = tempdir().expect("create tempdir");
    let pool_directory = temporary_directory.path().join("pool");
    let depot_directory = temporary_directory.path().join("depot");
    let backup_directory = temporary_directory.path().join("backup");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&depot_directory).expect("create depot dir");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");

    let storage = QemuImgStorage::new();
    let golden_master_filename = "win11-master-depot-rebuilt.qcow2";
    let depot_master_path = depot_directory.join(golden_master_filename);
    let pool_master_path = pool_directory.join(golden_master_filename);
    storage
        .create_empty_disk(&depot_master_path, 20 * 1024 * 1024)
        .expect("create depot golden master");

    let wrong_sha256 = "f".repeat(64);
    let manifest = BackupManifest {
        instance_name: instance_name.to_string(),
        instance_uuid: InstanceUuid::parse(instance_uuid_literal).expect("Valid UUID"),
        timestamp: "2026-12-15T00:00:00Z".to_string(),
        consistency_level: BackupConsistencyLevel::VssQuiesced,
        storage_pool: Some("default".to_string()),
        base_image_tag: Some("win11/26300/looking-glass".to_string()),
        golden_master_filename: Some(golden_master_filename.to_string()),
        golden_master_sha256: Some(wrong_sha256),
        disks: vec![DiskBackupEntry {
            target_device: "sda".to_string(),
            archive_filename: "sda.qcow2".to_string(),
            virtual_size_bytes: 20 * 1024 * 1024,
            archive_size_bytes: 200_000,
            backing_file: Some(pool_master_path.clone()),
        }],
        domain_xml_filename: "domain.xml".to_string(),
        nvram_filename: "nvram.fd".to_string(),
    };

    std::fs::write(
        backup_directory.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).expect("serialize manifest"),
    )
    .expect("write manifest");

    let pool_xml = create_sample_pool_xml("default", &pool_directory);
    let hypervisor = FakeHypervisor::new().with_pool_xml("default", &pool_xml);
    let restore_engine = RestoreEngine::new(&hypervisor, &storage);
    let options = RestoreOptions {
        target_pool: Some("default".to_string()),
        depot_store_dir: Some(depot_directory),
        ..Default::default()
    };

    let error = restore_engine
        .restore_instance(&backup_directory, &options, None)
        .expect_err("Restore must fail on depot golden master SHA-256 mismatch");

    assert!(matches!(
        error,
        RestoreError::BaseImageChecksumMismatch { .. }
    ));
    assert!(
        !pool_master_path.exists(),
        "Mismatched depot golden master must not be copied into pool"
    );
}

#[test]
fn test_backup_skips_readonly_cdrom_devices() {
    use onehost::hypervisor::traits::BlockDeviceInfo;

    let instance_name = "win11-cidata";
    let instance_uuid_literal = "e5a7d620-8931-4bf6-98ec-7e44a30e8c45";
    let temporary_directory = tempdir().expect("create tempdir");
    let depot_directory = temporary_directory.path().join("depot");
    let pool_directory = temporary_directory.path().join("pool");
    let backup_directory = depot_directory.join("backup");
    let nvram_directory = temporary_directory.path().join("nvram");

    std::fs::create_dir_all(&depot_directory).expect("create depot dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let storage = QemuImgStorage::new();
    let base_path = depot_directory.join("win11-base.qcow2");
    storage
        .create_empty_disk(&base_path, 20 * 1024 * 1024)
        .expect("create base disk");
    let overlay_path = pool_directory.join(format!("{instance_name}.qcow2"));
    storage
        .create_cow_overlay(&base_path, &overlay_path)
        .expect("create overlay");
    let seed_iso_path = temporary_directory.path().join("seed-cidata.iso");
    std::fs::write(&seed_iso_path, b"FAKE_CIDATA_ISO").expect("write seed iso");
    let nvram_path = nvram_directory.join(format!("{instance_name}_VARS.fd"));
    std::fs::write(&nvram_path, b"NVRAM_DATA").expect("write nvram");

    let domain_xml = create_sample_domain_xml(
        instance_name,
        instance_uuid_literal,
        &overlay_path,
        &nvram_path,
    );
    let domain_info = DomainInfo {
        name: instance_name.to_string(),
        state: DomainState::Shutoff,
        vcpu_count: Some(8),
        memory_kib: Some(16_777_216),
        autostart: false,
    };

    let hypervisor = FakeHypervisor::new()
        .with_domain(domain_info, &domain_xml)
        .with_block_devices(
            instance_name,
            vec![
                BlockDeviceInfo {
                    target_device: "sda".to_string(),
                    source_file: Some(overlay_path),
                    device_type: "disk".to_string(),
                },
                BlockDeviceInfo {
                    target_device: "sdb".to_string(),
                    source_file: Some(seed_iso_path),
                    device_type: "cdrom".to_string(),
                },
            ],
        );

    let engine = BackupEngine::new(&hypervisor, &storage);
    let manifest = engine
        .backup_instance(
            instance_name,
            &backup_directory,
            &BackupOptions::default(),
            None,
        )
        .expect("Backup should succeed while skipping read-only cdrom seed ISO");

    assert_eq!(manifest.disks.len(), 1);
    assert_eq!(manifest.disks[0].target_device, "sda");
}

#[test]
fn test_online_backup_cleans_stale_unattached_snapshot_file() {
    let instance_name = "win11-stale-snap";
    let instance_uuid_literal = "5f4e3d2c-1b0a-4987-a654-3210fedcba98";
    let temporary_directory = tempdir().expect("create tempdir");
    let depot_directory = temporary_directory.path().join("depot");
    let pool_directory = temporary_directory.path().join("pool");
    let backup_directory = depot_directory.join("backup");
    let nvram_directory = temporary_directory.path().join("nvram");

    std::fs::create_dir_all(&depot_directory).expect("create depot dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let storage = QemuImgStorage::new();
    let base_path = depot_directory.join("win11-base.qcow2");
    storage
        .create_empty_disk(&base_path, 20 * 1024 * 1024)
        .expect("create base disk");
    let overlay_path = pool_directory.join(format!("{instance_name}.qcow2"));
    storage
        .create_cow_overlay(&base_path, &overlay_path)
        .expect("create overlay");

    // Simulate an orphaned .snap file left on disk from an earlier killed backup
    let stale_snap_path = pool_directory.join(format!("{instance_name}.sda.snap"));
    std::fs::write(&stale_snap_path, b"STALE_ORPHAN_SNAPSHOT").expect("write stale snap");

    let nvram_path = nvram_directory.join(format!("{instance_name}_VARS.fd"));
    std::fs::write(&nvram_path, b"NVRAM_STALE_SNAP_DATA").expect("write nvram");

    let domain_xml = create_sample_domain_xml(
        instance_name,
        instance_uuid_literal,
        &overlay_path,
        &nvram_path,
    );
    let domain_info = DomainInfo {
        name: instance_name.to_string(),
        state: DomainState::Running,
        vcpu_count: Some(4),
        memory_kib: Some(8_388_608),
        autostart: true,
    };

    let hypervisor = FakeHypervisor::new().with_domain(domain_info, &domain_xml);
    let engine = BackupEngine::new(&hypervisor, &storage);

    let manifest = engine
        .backup_instance(
            instance_name,
            &backup_directory,
            &BackupOptions::default(),
            None,
        )
        .expect("Online backup must clean stale unattached .snap file and succeed");

    assert_eq!(
        manifest.consistency_level,
        BackupConsistencyLevel::VssQuiesced
    );
    assert_eq!(manifest.disks.len(), 1);
    assert_eq!(manifest.disks[0].backing_file, Some(base_path));
    assert!(
        !stale_snap_path.exists(),
        "Snapshot file must be unlinked after backup completes"
    );
    let snapshot = hypervisor.snapshot();
    assert_eq!(
        snapshot
            .domains
            .get(instance_name)
            .expect("domain entry")
            .block_devices[0]
            .source_file,
        Some(overlay_path)
    );
}

#[test]
fn test_online_backup_recovers_dangling_active_snapshot_before_backup() {
    let instance_name = "win11-dangling-active";
    let instance_uuid_literal = "6a5b4c3d-2e1f-4098-b765-43210fedcba9";
    let temporary_directory = tempdir().expect("create tempdir");
    let depot_directory = temporary_directory.path().join("depot");
    let pool_directory = temporary_directory.path().join("pool");
    let backup_directory = depot_directory.join("backup");
    let nvram_directory = temporary_directory.path().join("nvram");

    std::fs::create_dir_all(&depot_directory).expect("create depot dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let storage = QemuImgStorage::new();
    let base_path = depot_directory.join("win11-base.qcow2");
    storage
        .create_empty_disk(&base_path, 20 * 1024 * 1024)
        .expect("create base disk");
    let overlay_path = pool_directory.join(format!("{instance_name}.qcow2"));
    storage
        .create_cow_overlay(&base_path, &overlay_path)
        .expect("create overlay");

    // Simulate a VM still actively running on a dangling .snap left by a SIGTERM'd backup
    let dangling_snap_path = pool_directory.join(format!("{instance_name}.sda.snap"));
    storage
        .create_cow_overlay(&overlay_path, &dangling_snap_path)
        .expect("create dangling active snapshot");

    let nvram_path = nvram_directory.join(format!("{instance_name}_VARS.fd"));
    std::fs::write(&nvram_path, b"NVRAM_DANGLING_DATA").expect("write nvram");

    let domain_xml = create_sample_domain_xml(
        instance_name,
        instance_uuid_literal,
        &dangling_snap_path,
        &nvram_path,
    );
    let domain_info = DomainInfo {
        name: instance_name.to_string(),
        state: DomainState::Running,
        vcpu_count: Some(4),
        memory_kib: Some(8_388_608),
        autostart: true,
    };

    let hypervisor = FakeHypervisor::new().with_domain(domain_info, &domain_xml);
    let engine = BackupEngine::new(&hypervisor, &storage);

    let manifest = engine
        .backup_instance(
            instance_name,
            &backup_directory,
            &BackupOptions::default(),
            None,
        )
        .expect("Online backup must recover dangling active .snap via blockcommit and succeed");

    assert_eq!(
        manifest.consistency_level,
        BackupConsistencyLevel::VssQuiesced
    );
    assert_eq!(manifest.disks.len(), 1);
    assert_eq!(
        manifest.disks[0].backing_file,
        Some(base_path.clone()),
        "Backup must archive the real overlay backed by the golden master, not the .snap delta"
    );
    assert!(
        !dangling_snap_path.exists(),
        "Dangling active snapshot must be unlinked after recovery and backup"
    );
    let snapshot = hypervisor.snapshot();
    assert_eq!(
        snapshot
            .domains
            .get(instance_name)
            .expect("domain entry")
            .block_devices[0]
            .source_file,
        Some(overlay_path),
        "Running VM must be pivoted back onto its real overlay disk"
    );
    let archive_inspection = storage
        .inspect_image(&backup_directory.join("sda.qcow2"))
        .expect("inspect archive");
    assert_eq!(archive_inspection.backing_file, Some(base_path));
}

#[test]
fn test_offline_backup_rejects_dangling_snapshot() {
    let instance_name = "win11-dangling-offline";
    let instance_uuid_literal = "7b6c5d4e-3f2a-4109-c876-543210fedcba";
    let temporary_directory = tempdir().expect("create tempdir");
    let depot_directory = temporary_directory.path().join("depot");
    let pool_directory = temporary_directory.path().join("pool");
    let backup_directory = depot_directory.join("backup");
    let nvram_directory = temporary_directory.path().join("nvram");

    std::fs::create_dir_all(&depot_directory).expect("create depot dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let storage = QemuImgStorage::new();
    let base_path = depot_directory.join("win11-base.qcow2");
    storage
        .create_empty_disk(&base_path, 20 * 1024 * 1024)
        .expect("create base disk");
    let overlay_path = pool_directory.join(format!("{instance_name}.qcow2"));
    storage
        .create_cow_overlay(&base_path, &overlay_path)
        .expect("create overlay");
    let dangling_snap_path = pool_directory.join(format!("{instance_name}.sda.snap"));
    storage
        .create_cow_overlay(&overlay_path, &dangling_snap_path)
        .expect("create dangling snap");

    let nvram_path = nvram_directory.join(format!("{instance_name}_VARS.fd"));
    std::fs::write(&nvram_path, b"NVRAM_OFFLINE_DANGLING").expect("write nvram");

    let domain_xml = create_sample_domain_xml(
        instance_name,
        instance_uuid_literal,
        &dangling_snap_path,
        &nvram_path,
    );
    let domain_info = DomainInfo {
        name: instance_name.to_string(),
        state: DomainState::Shutoff,
        vcpu_count: Some(4),
        memory_kib: Some(8_388_608),
        autostart: false,
    };

    let hypervisor = FakeHypervisor::new().with_domain(domain_info, &domain_xml);
    let engine = BackupEngine::new(&hypervisor, &storage);

    let result = engine.backup_instance(
        instance_name,
        &backup_directory,
        &BackupOptions::default(),
        None,
    );

    assert!(
        matches!(result, Err(BackupError::DanglingOfflineSnapshot { .. })),
        "Offline backup must reject a shutoff VM still attached to a dangling .snap file"
    );
}

#[test]
fn test_online_backup_vss_fallback_cleans_leftover_unattached_snapshot_file() {
    let instance_name = "win11-vss-leftover-snap";
    let instance_uuid_literal = "8c7d6e5f-4a3b-4210-d987-543210fedcba";
    let temporary_directory = tempdir().expect("create tempdir");
    let depot_directory = temporary_directory.path().join("depot");
    let pool_directory = temporary_directory.path().join("pool");
    let backup_directory = depot_directory.join("backup");
    let nvram_directory = temporary_directory.path().join("nvram");

    std::fs::create_dir_all(&depot_directory).expect("create depot dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let storage = QemuImgStorage::new();
    let base_path = depot_directory.join("win11-base.qcow2");
    storage
        .create_empty_disk(&base_path, 20 * 1024 * 1024)
        .expect("create base disk");
    let overlay_path = pool_directory.join(format!("{instance_name}.qcow2"));
    storage
        .create_cow_overlay(&base_path, &overlay_path)
        .expect("create overlay");

    let nvram_path = nvram_directory.join(format!("{instance_name}_VARS.fd"));
    std::fs::write(&nvram_path, b"NVRAM_VSS_FALLBACK").expect("write nvram");

    let domain_xml = create_sample_domain_xml(
        instance_name,
        instance_uuid_literal,
        &overlay_path,
        &nvram_path,
    );
    let domain_info = DomainInfo {
        name: instance_name.to_string(),
        state: DomainState::Running,
        vcpu_count: Some(4),
        memory_kib: Some(8_388_608),
        autostart: true,
    };

    let hypervisor = FakeHypervisor::new()
        .with_domain(domain_info, &domain_xml)
        .with_quiesce_failure_leaving_snapshot_files(true);
    let engine = BackupEngine::new(&hypervisor, &storage);

    let manifest = engine
        .backup_instance(
            instance_name,
            &backup_directory,
            &BackupOptions::default(),
            None,
        )
        .expect("Crash-consistent fallback must clean leftover .snap file from failed VSS quiesce");

    let leftover_snap_path = pool_directory.join(format!("{instance_name}.sda.snap"));
    assert_eq!(
        manifest.consistency_level,
        BackupConsistencyLevel::CrashConsistent
    );
    assert_eq!(manifest.disks.len(), 1);
    assert_eq!(manifest.disks[0].backing_file, Some(base_path));
    assert!(
        !leftover_snap_path.exists(),
        "Snapshot file must be unlinked after fallback backup completes"
    );
    let snapshot = hypervisor.snapshot();
    assert_eq!(
        snapshot
            .domains
            .get(instance_name)
            .expect("domain entry")
            .block_devices[0]
            .source_file,
        Some(overlay_path)
    );
}

#[test]
fn test_restore_engine_rejects_running_domain_even_with_allow_overwrite() {
    let instance_name = "win11-running-restore";
    let instance_uuid_literal = "34567890-abcd-4ef0-1234-56789abcdef0";
    let temporary_directory = tempdir().expect("create tempdir");
    let backup_directory = temporary_directory.path().join("backup");
    let pool_directory = temporary_directory.path().join("pool");
    let nvram_directory = temporary_directory.path().join("nvram");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let disk_path = pool_directory.join(format!("{instance_name}.qcow2"));
    let nvram_path = nvram_directory.join(format!("{instance_name}_VARS.fd"));
    let domain_xml = create_sample_domain_xml(
        instance_name,
        instance_uuid_literal,
        &disk_path,
        &nvram_path,
    );
    let domain_info = DomainInfo {
        name: instance_name.to_string(),
        state: DomainState::Running,
        vcpu_count: Some(4),
        memory_kib: Some(8_388_608),
        autostart: false,
    };

    let hypervisor = FakeHypervisor::new().with_domain(domain_info, &domain_xml);

    let manifest = BackupManifest {
        instance_name: instance_name.to_string(),
        instance_uuid: InstanceUuid::parse(instance_uuid_literal).expect("Valid UUID"),
        timestamp: "2026-09-26T20:00:00Z".to_string(),
        consistency_level: BackupConsistencyLevel::Offline,
        storage_pool: Some("default".to_string()),
        base_image_tag: None,
        golden_master_filename: None,
        golden_master_sha256: None,
        disks: vec![DiskBackupEntry {
            target_device: "sda".to_string(),
            archive_filename: "sda.qcow2".to_string(),
            virtual_size_bytes: 20 * 1024 * 1024,
            archive_size_bytes: 1_000_000,
            backing_file: None,
        }],
        domain_xml_filename: "domain.xml".to_string(),
        nvram_filename: "nvram.fd".to_string(),
    };
    let manifest_json = serde_json::to_string_pretty(&manifest).expect("Valid JSON");
    std::fs::write(backup_directory.join("manifest.json"), manifest_json).expect("write manifest");

    let storage = QemuImgStorage::new();
    let restore_engine = RestoreEngine::new(&hypervisor, &storage);
    let options = RestoreOptions {
        allow_overwrite: true,
        ..Default::default()
    };

    let result = restore_engine.restore_instance(&backup_directory, &options, None);
    assert!(matches!(
        result,
        Err(RestoreError::DomainNotShutoff {
            ref instance_name,
            state: DomainState::Running,
        }) if instance_name == "win11-running-restore"
    ));
}

#[test]
fn test_backup_manifest_derives_base_image_from_live_backing_file_not_declared_manifest() {
    let instance_name = "win11-pre-upgrade";
    let instance_uuid_literal = "45678901-abcd-4ef0-1234-56789abcdef0";
    let temporary_directory = tempdir().expect("create tempdir");
    let depot_store_dir = temporary_directory.path().join("depot-store");
    let depot_iso_dir = temporary_directory.path().join("depot-iso");
    let backup_directory = temporary_directory.path().join("backup");
    let pool_directory = temporary_directory.path().join("pool-live");
    let nvram_directory = temporary_directory.path().join("nvram");
    std::fs::create_dir_all(&depot_store_dir).expect("create depot store");
    std::fs::create_dir_all(&depot_iso_dir).expect("create depot iso");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let storage = QemuImgStorage::new();
    let r1_filename = "ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2";
    let r1_base_path = pool_directory.join(r1_filename);
    storage
        .create_empty_disk(&r1_base_path, 20 * 1024 * 1024)
        .expect("create r1 base");
    let expected_r1_sha = storage
        .compute_file_sha256(&r1_base_path)
        .expect("hash r1 base");

    let overlay_path = pool_directory.join(format!("{instance_name}.qcow2"));
    storage
        .create_cow_overlay(&r1_base_path, &overlay_path)
        .expect("create r1-backed overlay");

    let nvram_path = nvram_directory.join(format!("{instance_name}_VARS.fd"));
    std::fs::write(&nvram_path, b"NVRAM_DATA").expect("write nvram");
    let oemdrv_path = temporary_directory.path().join("oemdrv.iso");
    std::fs::write(&oemdrv_path, b"oemdrv").expect("write oemdrv");

    let storage_config = StorageDirectoriesConfiguration::new(
        depot_store_dir,
        depot_iso_dir,
        backup_directory.clone(),
        nvram_directory,
        temporary_directory.path().join("OVMF_VARS.fd"),
        temporary_directory.path().join("OVMF_CODE.fd"),
    );
    // Manifest already declares r2 (pre-upgrade) while live VM is still on r1
    let declared_manifest = OnehostManifest::new(
        "1.0",
        storage_config,
        vec![
            "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/r2"
                .parse()
                .expect("valid iso tag"),
        ],
        HashMap::from([(
            "looking-glass".to_string(),
            FlavorConfiguration::new_simple(oemdrv_path),
        )]),
        HashMap::from([(
            instance_name.to_string(),
            InstanceConfiguration::new(
                InstanceUuid::parse(instance_uuid_literal).expect("valid uuid"),
                PathBuf::from("/nix/store/template.xml"),
                "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/looking-glass/r2"
                    .parse()
                    .expect("valid image tag"),
                "other-pool",
            ),
        )]),
    )
    .expect("valid manifest");

    let domain_xml = create_sample_domain_xml(
        instance_name,
        instance_uuid_literal,
        &overlay_path,
        &nvram_path,
    );
    let hypervisor = FakeHypervisor::new()
        .with_pool_xml(
            "live-pool",
            create_sample_pool_xml("live-pool", &pool_directory),
        )
        .with_domain(
            DomainInfo {
                name: instance_name.to_string(),
                state: DomainState::Shutoff,
                vcpu_count: Some(4),
                memory_kib: Some(8_388_608),
                autostart: false,
            },
            &domain_xml,
        );

    let engine = BackupEngine::new(&hypervisor, &storage);
    let backup_manifest = engine
        .backup_instance(
            instance_name,
            &backup_directory,
            &BackupOptions::default(),
            Some(&declared_manifest),
        )
        .expect("backup succeeds");

    assert_eq!(
        backup_manifest.golden_master_filename.as_deref(),
        Some(r1_filename),
        "backup manifest must record the live backing filename, not the manifest's r2 target"
    );
    assert_eq!(
        backup_manifest.base_image_tag, None,
        "base_image_tag must be omitted when live backing filename differs from manifest declaration"
    );
    assert_eq!(
        backup_manifest.golden_master_sha256.as_deref(),
        Some(expected_r1_sha.as_str())
    );
    assert_eq!(
        backup_manifest.storage_pool.as_deref(),
        Some("live-pool"),
        "storage_pool must reflect the live disk's actual pool"
    );
}

#[test]
fn test_restore_engine_rewrites_domain_xml_disk_and_nvram_paths_on_relocation() {
    let instance_name = "win11-relocate";
    let instance_uuid_literal = "56789012-abcd-4ef0-1234-56789abcdef0";
    let temporary_directory = tempdir().expect("create tempdir");
    let backup_directory = temporary_directory.path().join("backup");
    let new_pool_directory = temporary_directory.path().join("new-pool");
    let new_nvram_directory = temporary_directory.path().join("new-nvram");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&new_pool_directory).expect("create new pool dir");
    std::fs::create_dir_all(&new_nvram_directory).expect("create new nvram dir");

    let old_disk_path = PathBuf::from("/old-pool/win11-relocate.qcow2");
    let old_nvram_path = PathBuf::from("/old-nvram/win11-relocate_VARS.fd");
    let backup_domain_xml = create_sample_domain_xml(
        instance_name,
        instance_uuid_literal,
        &old_disk_path,
        &old_nvram_path,
    );

    let storage = QemuImgStorage::new();
    let backup_sda_path = backup_directory.join("sda.qcow2");
    storage
        .create_empty_disk(&backup_sda_path, 20 * 1024 * 1024)
        .expect("create backup disk");

    let manifest = BackupManifest {
        instance_name: instance_name.to_string(),
        instance_uuid: InstanceUuid::parse(instance_uuid_literal).expect("valid uuid"),
        timestamp: "2026-09-26T20:00:00Z".to_string(),
        consistency_level: BackupConsistencyLevel::Offline,
        storage_pool: Some("old-pool".to_string()),
        base_image_tag: None,
        golden_master_filename: None,
        golden_master_sha256: None,
        disks: vec![DiskBackupEntry {
            target_device: "sda".to_string(),
            archive_filename: "sda.qcow2".to_string(),
            virtual_size_bytes: 20 * 1024 * 1024,
            archive_size_bytes: 1_000_000,
            backing_file: None,
        }],
        domain_xml_filename: "domain.xml".to_string(),
        nvram_filename: "nvram.fd".to_string(),
    };
    std::fs::write(
        backup_directory.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).expect("serialize manifest"),
    )
    .expect("write manifest");
    std::fs::write(backup_directory.join("domain.xml"), &backup_domain_xml)
        .expect("write domain xml");
    std::fs::write(backup_directory.join("nvram.fd"), b"RELOCATED_NVRAM").expect("write nvram");

    let hypervisor = FakeHypervisor::new().with_pool_xml(
        "new-pool",
        create_sample_pool_xml("new-pool", &new_pool_directory),
    );
    let restore_engine = RestoreEngine::new(&hypervisor, &storage);
    let options = RestoreOptions {
        target_pool: Some("new-pool".to_string()),
        depot_store_dir: None,
        nvram_dir: Some(new_nvram_directory.clone()),
        allow_overwrite: false,
    };

    restore_engine
        .restore_instance(&backup_directory, &options, None)
        .expect("relocated restore succeeds");

    let expected_new_disk = new_pool_directory.join("win11-relocate.qcow2");
    let expected_new_nvram = new_nvram_directory.join("win11-relocate_VARS.fd");
    assert!(expected_new_disk.exists());
    assert!(expected_new_nvram.exists());

    let snapshot = hypervisor.snapshot();
    let defined_xml = &snapshot
        .domains
        .get(instance_name)
        .expect("domain must be defined")
        .xml;
    let parsed_defined = DomainXmlElement::parse(defined_xml).expect("parse defined xml");

    assert_eq!(
        parsed_defined.path_text(&["os", "nvram"]),
        Some(expected_new_nvram.to_string_lossy().as_ref()),
        "defined domain XML must rewrite <os><nvram> to restored path"
    );
    let defined_disk_source = parsed_defined
        .find_child_by_tag("devices")
        .and_then(|devices| devices.find_children("disk").next())
        .and_then(|disk| disk.child_attribute("source", "file"));
    assert_eq!(
        defined_disk_source,
        Some(expected_new_disk.to_string_lossy().as_ref()),
        "defined domain XML must rewrite disk <source file> to restored pool path"
    );
    assert!(!defined_xml.contains("/old-pool"));
    assert!(!defined_xml.contains("/old-nvram"));
}

#[test]
fn test_failed_backup_cleans_up_staging_directory_without_leaking_partial_artifacts() {
    let instance_name = "win11-partial-fail";
    let instance_uuid_literal = "67890123-abcd-4ef0-1234-56789abcdef0";
    let temporary_directory = tempdir().expect("create tempdir");
    let pool_directory = temporary_directory.path().join("pool");
    let backups_root = temporary_directory.path().join("backups");
    let target_backup_directory = backups_root.join("2026-12-25T14-00-00Z");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&backups_root).expect("create backups root");

    let storage = QemuImgStorage::new();
    let overlay_path = pool_directory.join(format!("{instance_name}.qcow2"));
    storage
        .create_empty_disk(&overlay_path, 20 * 1024 * 1024)
        .expect("create overlay");

    // NVRAM file is intentionally missing so backup fails AFTER disk conversion succeeds
    let missing_nvram_path = temporary_directory.path().join("missing_VARS.fd");
    let domain_xml = create_sample_domain_xml(
        instance_name,
        instance_uuid_literal,
        &overlay_path,
        &missing_nvram_path,
    );
    let hypervisor = FakeHypervisor::new().with_domain(
        DomainInfo {
            name: instance_name.to_string(),
            state: DomainState::Shutoff,
            vcpu_count: Some(4),
            memory_kib: Some(8_388_608),
            autostart: false,
        },
        &domain_xml,
    );

    let engine = BackupEngine::new(&hypervisor, &storage);
    let result = engine.backup_instance(
        instance_name,
        &target_backup_directory,
        &BackupOptions::default(),
        None,
    );

    assert!(
        result.is_err(),
        "backup must fail when NVRAM file is missing"
    );
    assert!(
        !target_backup_directory.exists(),
        "failed backup must not create partial target backup directory"
    );
    let remaining_entries: Vec<_> = std::fs::read_dir(&backups_root)
        .expect("read backups root")
        .collect::<Result<Vec<_>, _>>()
        .expect("collect entries");
    assert!(
        remaining_entries.is_empty(),
        "failed backup must clean up temporary staging directory, found: {remaining_entries:?}"
    );
}

#[test]
fn test_restore_engine_ejects_missing_cdrom_media_while_preserving_existing_cdrom() {
    let instance_name = "win11-cdrom-restore";
    let instance_uuid_literal = "78901234-abcd-4ef0-1234-56789abcdef0";
    let temporary_directory = tempdir().expect("create tempdir");
    let backup_directory = temporary_directory.path().join("backup");
    let pool_directory = temporary_directory.path().join("pool");
    let nvram_directory = temporary_directory.path().join("nvram");
    std::fs::create_dir_all(&backup_directory).expect("create backup dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let disk_path = pool_directory.join(format!("{instance_name}.qcow2"));
    let nvram_path = nvram_directory.join(format!("{instance_name}_VARS.fd"));
    let missing_cdrom_path = temporary_directory.path().join("gc-removed-seed.iso");
    let existing_cdrom_path = temporary_directory.path().join("present-drivers.iso");
    std::fs::write(&existing_cdrom_path, b"ISO_MEDIA").expect("write existing cdrom");

    let domain_xml = format!(
        "<domain type='kvm'>\
           <name>{instance_name}</name>\
           <uuid>{instance_uuid_literal}</uuid>\
           <metadata>\
             <onehost:instance os-disk='vda' xmlns:onehost='https://middle-earth.internal/onehost'/>\
           </metadata>\
           <os>\
             <type arch='x86_64' machine='q35'>hvm</type>\
             <nvram>{}</nvram>\
           </os>\
           <devices>\
             <disk type='file' device='disk'>\
               <driver name='qemu' type='qcow2'/>\
               <source file='{}'/>\
               <target dev='vda' bus='virtio'/>\
             </disk>\
             <disk type='file' device='cdrom'>\
               <driver name='qemu' type='raw'/>\
               <source file='{}'/>\
               <target dev='sdb' bus='sata'/>\
               <readonly/>\
             </disk>\
             <disk type='file' device='cdrom'>\
               <driver name='qemu' type='raw'/>\
               <source file='{}'/>\
               <target dev='sdc' bus='sata'/>\
               <readonly/>\
             </disk>\
           </devices>\
         </domain>",
        nvram_path.display(),
        disk_path.display(),
        missing_cdrom_path.display(),
        existing_cdrom_path.display(),
    );

    let storage = QemuImgStorage::new();
    storage
        .create_empty_disk(&backup_directory.join("vda.qcow2"), 20 * 1024 * 1024)
        .expect("create backup disk");

    let manifest = BackupManifest {
        instance_name: instance_name.to_string(),
        instance_uuid: InstanceUuid::parse(instance_uuid_literal).expect("valid uuid"),
        timestamp: "2026-12-25T15:00:00Z".to_string(),
        consistency_level: BackupConsistencyLevel::Offline,
        storage_pool: Some("default".to_string()),
        base_image_tag: None,
        golden_master_filename: None,
        golden_master_sha256: None,
        disks: vec![DiskBackupEntry {
            target_device: "vda".to_string(),
            archive_filename: "vda.qcow2".to_string(),
            virtual_size_bytes: 20 * 1024 * 1024,
            archive_size_bytes: 1_000_000,
            backing_file: None,
        }],
        domain_xml_filename: "domain.xml".to_string(),
        nvram_filename: "nvram.fd".to_string(),
    };
    std::fs::write(
        backup_directory.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).expect("serialize manifest"),
    )
    .expect("write manifest");
    std::fs::write(backup_directory.join("domain.xml"), &domain_xml).expect("write domain xml");
    std::fs::write(backup_directory.join("nvram.fd"), b"NVRAM_DATA").expect("write nvram");

    let hypervisor = FakeHypervisor::new().with_pool_xml(
        "default",
        create_sample_pool_xml("default", &pool_directory),
    );
    let restore_engine = RestoreEngine::new(&hypervisor, &storage);

    restore_engine
        .restore_instance(&backup_directory, &RestoreOptions::default(), None)
        .expect("restore with missing cdrom succeeds");

    let snapshot = hypervisor.snapshot();
    let defined_xml = &snapshot
        .domains
        .get(instance_name)
        .expect("domain must be defined")
        .xml;
    let parsed_defined = DomainXmlElement::parse(defined_xml).expect("parse defined xml");
    let cdrom_disks: Vec<&DomainXmlElement> = parsed_defined
        .find_child_by_tag("devices")
        .expect("devices node")
        .find_children("disk")
        .filter(|disk| disk.has_attribute_value("device", "cdrom"))
        .collect();

    assert_eq!(
        cdrom_disks.len(),
        2,
        "both CD-ROM hardware slots must be preserved"
    );

    let sdb_cdrom = cdrom_disks
        .iter()
        .find(|disk| disk.child_attribute("target", "dev") == Some("sdb"))
        .expect("sdb cdrom slot preserved");
    assert_eq!(
        sdb_cdrom.child_attribute("source", "file"),
        None,
        "missing CD-ROM media must be ejected (no <source> element)"
    );
    assert!(sdb_cdrom.find_child_by_tag("readonly").is_some());

    let sdc_cdrom = cdrom_disks
        .iter()
        .find(|disk| disk.child_attribute("target", "dev") == Some("sdc"))
        .expect("sdc cdrom slot preserved");
    assert_eq!(
        sdc_cdrom.child_attribute("source", "file"),
        Some(existing_cdrom_path.to_string_lossy().as_ref()),
        "existing CD-ROM media must remain mounted"
    );
    assert!(!defined_xml.contains("gc-removed-seed.iso"));
}

#[test]
fn test_multi_disk_backup_and_restore_bind_base_image_metadata_strictly_to_os_disk() {
    let instance_name = "win11-multidisk-os";
    let instance_uuid_literal = "89012345-abcd-4ef0-1234-56789abcdef0";
    let temp = tempdir().expect("create tempdir");
    let store_dir = temp.path().join("store");
    let pool_dir = temp.path().join("pool-os");
    let data_dir = temp.path().join("data-disks");
    let backup_dir = temp.path().join("backup");
    let nvram_dir = temp.path().join("nvram");
    std::fs::create_dir_all(&store_dir).expect("create store");
    std::fs::create_dir_all(&pool_dir).expect("create pool");
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    std::fs::create_dir_all(&nvram_dir).expect("create nvram");

    let storage = QemuImgStorage::new();
    let os_base_name = "win11-os-r1.qcow2";
    let os_base_store = store_dir.join(os_base_name);
    let os_base_pool = pool_dir.join(os_base_name);
    let os_overlay = pool_dir.join(format!("{instance_name}.qcow2"));
    storage
        .create_empty_disk(&os_base_store, 20 * 1024 * 1024)
        .expect("create os base");
    storage
        .copy_base_image(&os_base_store, &os_base_pool)
        .expect("cache os base");
    storage
        .create_cow_overlay(&os_base_pool, &os_overlay)
        .expect("create os overlay");
    let expected_os_sha = storage
        .compute_file_sha256(&os_base_pool)
        .expect("hash os base");

    // Secondary data disk has its OWN distinct backing file and appears FIRST in XML!
    let data_base = data_dir.join("games-base.qcow2");
    let data_overlay = data_dir.join("games-data.qcow2");
    storage
        .create_empty_disk(&data_base, 15 * 1024 * 1024)
        .expect("create data base");
    storage
        .create_cow_overlay(&data_base, &data_overlay)
        .expect("create data overlay");

    let nvram_path = nvram_dir.join(format!("{instance_name}_VARS.fd"));
    std::fs::write(&nvram_path, b"NVRAM_MULTIDISK").expect("write nvram");

    let domain_xml = format!(
        "<domain type='kvm'>\
           <name>{instance_name}</name>\
           <uuid>{instance_uuid_literal}</uuid>\
           <metadata>\
             <onehost:instance xmlns:onehost='https://middle-earth.internal/onehost' os-disk='vda'/>\
           </metadata>\
           <os><type arch='x86_64' machine='q35'>hvm</type><nvram>{}</nvram></os>\
           <devices>\
             <disk type='file' device='disk'>\
               <driver name='qemu' type='qcow2'/>\
               <source file='{}'/>\
               <target dev='vdb' bus='virtio'/>\
             </disk>\
             <disk type='file' device='disk'>\
               <driver name='qemu' type='qcow2'/>\
               <source file='{}'/>\
               <target dev='vda' bus='virtio'/>\
             </disk>\
           </devices>\
         </domain>",
        nvram_path.display(),
        data_overlay.display(),
        os_overlay.display(),
    );

    let hv_backup = FakeHypervisor::new()
        .with_pool_xml("os-pool", create_sample_pool_xml("os-pool", &pool_dir))
        .with_domain(
            DomainInfo {
                name: instance_name.to_string(),
                state: DomainState::Shutoff,
                vcpu_count: Some(8),
                memory_kib: Some(8_388_608),
                autostart: false,
            },
            &domain_xml,
        );

    let backup_manifest = BackupEngine::new(&hv_backup, &storage)
        .backup_instance(instance_name, &backup_dir, &BackupOptions::default(), None)
        .expect("multi-disk backup succeeds");

    assert_eq!(
        backup_manifest.golden_master_filename.as_deref(),
        Some(os_base_name),
        "golden_master_filename must come from os-disk (vda), not first disk (vdb)"
    );
    assert_eq!(
        backup_manifest.golden_master_sha256.as_deref(),
        Some(expected_os_sha.as_str())
    );
    assert_eq!(
        backup_manifest.storage_pool.as_deref(),
        Some("os-pool"),
        "storage_pool must resolve from os-disk (vda), not vdb"
    );

    // Restore into a fresh pool and verify vda uses os_base while vdb preserves data_base
    let restore_pool_dir = temp.path().join("restore-pool");
    let restore_nvram_dir = temp.path().join("restore-nvram");
    std::fs::create_dir_all(&restore_pool_dir).expect("create restore pool");
    std::fs::create_dir_all(&restore_nvram_dir).expect("create restore nvram");

    let hv_restore = FakeHypervisor::new().with_pool_xml(
        "restore-pool",
        create_sample_pool_xml("restore-pool", &restore_pool_dir),
    );
    let restore_options = RestoreOptions {
        target_pool: Some("restore-pool".to_string()),
        depot_store_dir: Some(store_dir),
        nvram_dir: Some(restore_nvram_dir),
        allow_overwrite: false,
    };
    RestoreEngine::new(&hv_restore, &storage)
        .restore_instance(&backup_dir, &restore_options, None)
        .expect("multi-disk restore succeeds");

    let restored_vda = restore_pool_dir.join(format!("{instance_name}.qcow2"));
    let restored_vdb = restore_pool_dir.join(format!("{instance_name}-vdb.qcow2"));
    assert_eq!(
        storage
            .inspect_image(&restored_vda)
            .expect("inspect vda")
            .backing_file,
        Some(restore_pool_dir.join(os_base_name)),
        "os-disk vda must be backed by the restored pool's OS Base Image"
    );
    assert_eq!(
        storage
            .inspect_image(&restored_vdb)
            .expect("inspect vdb")
            .backing_file,
        Some(data_base),
        "secondary disk vdb must preserve its own backing file, not be rebased onto the OS Base Image"
    );
}
