use std::time::Duration;
use tempfile::tempdir;

use onehost::config::loader::ManifestLoader;
use onehost::hypervisor::traits::{DomainInfo, DomainState};
use onehost::lifecycle::LifecycleError;
use onehost::lifecycle::applier::DomainLifecycleApplier;
use onehost::lifecycle::destroyer::{DestroyOptions, DomainLifecycleDestroyer};
use onehost::lifecycle::planner::{InstancePlanAction, OnehostPlan};
use onehost::lifecycle::state::{
    AbsentState, DanglingSnapshotInfo, DanglingSnapshotState, DesiredInstance, OrphanState,
    PoolDriftedState, RecreateState, XmlDriftedState,
};
use onehost::storage::qemu_img::QemuImgStorage;
use onehost_test_support::FakeHypervisor;

const SAMPLE_MANIFEST_JSON: &str = r#"{
  "$schema": "https://middle-earth.internal/schemas/onehost.v1.json",
  "version": "1.0",
  "storage": {
    "depot_store_dir": "/data/depot/virtualization/libvirt/store",
    "depot_iso_dir": "/data/depot/virtualization/libvirt/iso",
    "depot_backup_dir": "/data/depot/virtualization/libvirt/backup",
    "nvram_dir": "/var/lib/libvirt/qemu/nvram",
    "nvram_template": "/run/libvirt/nix-ovmf/edk2-i386-vars.fd",
    "ovmf_code": "/run/libvirt/nix-ovmf/edk2-x86_64-secure-code.fd"
  },
  "isos": [
    {
      "uup_id": "ce863cb6-6967-4632-a567-eb965a6f2ea3",
      "edition": "pro",
      "language": "en-us",
      "revision": 1
    }
  ],
  "flavors": {
    "looking-glass": {
      "oemdrv_path": "/nix/store/ba6eafb712345678-oemdrv-looking-glass",
      "extra_isos": {}
    }
  },
  "instances": {
    "win11-gollum": {
      "uuid": "e5a7d620-8931-4bf6-98ec-7e44a30e8c45",
      "template_xml": "/nix/store/7q8w9e12345678-win11-template.xml",
      "image": {
        "uup_id": "ce863cb6-6967-4632-a567-eb965a6f2ea3",
        "edition": "pro",
        "language": "en-us",
        "flavor": "looking-glass",
        "revision": 1
      },
      "pool": "default"
    }
  }
}"#;

const CONCRETE_XML: &str = "<domain type='kvm'><name>win11-gollum</name><metadata><onehost:instance xmlns:onehost='https://middle-earth.internal/onehost' os-disk='sda'/></metadata></domain>";

#[test]
fn test_apply_create_provisions_storage_and_registers_domain() {
    let temporary_directory = tempdir().expect("create tempdir");
    let depot_directory = temporary_directory.path().join("depot");
    let pool_directory = temporary_directory.path().join("pool");
    let nvram_directory = temporary_directory.path().join("nvram");

    std::fs::create_dir_all(&depot_directory).expect("create depot dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let storage = QemuImgStorage::new();

    let golden_master_path = depot_directory.join("win11-base.qcow2");
    storage
        .create_empty_disk(&golden_master_path, 20 * 1024 * 1024)
        .expect("create golden master");

    let nvram_template_path = temporary_directory.path().join("edk2-vars.fd");
    std::fs::write(&nvram_template_path, b"NVRAM_TEMPLATE_VARS").expect("write nvram template");

    let base_cache_path = pool_directory.join("win11-base-cached.qcow2");
    let overlay_path = pool_directory.join("win11-gollum.qcow2");
    let nvram_path = nvram_directory.join("win11-gollum_VARS.fd");

    let pool_xml = format!(
        "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
        pool_directory.display()
    );

    let hypervisor = FakeHypervisor::new().with_pool_xml("default", pool_xml);

    let plan = OnehostPlan {
        prerequisite_image_builds: Vec::new(),
        actions: vec![InstancePlanAction::Create(AbsentState {
            desired: DesiredInstance {
                instance_name: "win11-gollum".to_string(),
                concrete_xml: CONCRETE_XML.to_string(),
                target_pool: "default".to_string(),
                overlay_path: overlay_path.clone(),
                base_cache_path: base_cache_path.clone(),
                golden_master_path,
                nvram_path: nvram_path.clone(),
                nvram_template_path,
            },
        })],
        dangling_snapshots: Vec::new(),
    };

    let applier = DomainLifecycleApplier::new(&hypervisor, &storage);
    applier.apply(&plan).expect("apply create should succeed");

    // Verify physical storage state
    assert!(
        base_cache_path.exists(),
        "Base cache image must exist on disk"
    );
    let base_inspection = storage
        .inspect_image(&base_cache_path)
        .expect("inspect base cache");
    assert_eq!(base_inspection.format, "qcow2");
    assert_eq!(base_inspection.virtual_size_bytes, 20 * 1024 * 1024);
    assert_eq!(base_inspection.backing_file, None);
    assert!(storage.check_image(&base_cache_path).is_ok());

    assert!(overlay_path.exists(), "CoW overlay must exist on disk");
    let overlay_inspection = storage
        .inspect_image(&overlay_path)
        .expect("inspect overlay image");
    assert_eq!(overlay_inspection.format, "qcow2");
    assert_eq!(overlay_inspection.backing_file, Some(base_cache_path));
    assert!(storage.check_image(&overlay_path).is_ok());

    assert!(nvram_path.exists(), "NVRAM file must exist on disk");
    assert_eq!(
        std::fs::read(&nvram_path).expect("read nvram"),
        b"NVRAM_TEMPLATE_VARS"
    );

    // Verify observable hypervisor state
    let snapshot = hypervisor.snapshot();
    assert!(snapshot.domains.contains_key("win11-gollum"));
    assert_eq!(
        snapshot
            .domains
            .get("win11-gollum")
            .map(|entry| entry.info.state),
        Some(DomainState::Shutoff)
    );
    assert_eq!(
        snapshot
            .domains
            .get("win11-gollum")
            .map(|entry| entry.xml.as_str()),
        Some(CONCRETE_XML)
    );
    assert!(snapshot.storage_pools.contains_key("default"));
}

#[test]
fn test_apply_update_domain_xml_redefines_domain() {
    let pool_directory = tempdir().expect("create tempdir");
    let pool_xml = format!(
        "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
        pool_directory.path().display()
    );
    let initial_domain_info = DomainInfo {
        name: "win11-gollum".to_string(),
        state: DomainState::Shutoff,
        vcpu_count: Some(16),
        memory_kib: Some(16777216),
        autostart: true,
    };
    let hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", pool_xml)
        .with_domain(initial_domain_info, CONCRETE_XML);
    let storage = QemuImgStorage::new();

    let updated_xml = "<domain><name>win11-gollum</name><vcpu>32</vcpu></domain>";
    let plan = OnehostPlan {
        prerequisite_image_builds: Vec::new(),
        actions: vec![InstancePlanAction::UpdateDomainXml(XmlDriftedState {
            instance_name: "win11-gollum".to_string(),
            concrete_xml: updated_xml.to_string(),
            diff_summary: "Value mismatch at /domain/vcpu".to_string(),
        })],
        dangling_snapshots: Vec::new(),
    };

    let applier = DomainLifecycleApplier::new(&hypervisor, &storage);
    applier.apply(&plan).expect("apply update should succeed");

    let snapshot = hypervisor.snapshot();
    assert!(snapshot.domains.contains_key("win11-gollum"));
    assert_eq!(
        snapshot
            .domains
            .get("win11-gollum")
            .map(|entry| entry.xml.as_str()),
        Some(updated_xml)
    );
}

#[test]
fn test_apply_recreate_succeeds_with_auto_approve() {
    let temporary_directory = tempdir().expect("create tempdir");
    let depot_directory = temporary_directory.path().join("depot");
    let pool_directory = temporary_directory.path().join("pool");
    let nvram_directory = temporary_directory.path().join("nvram");

    std::fs::create_dir_all(&depot_directory).expect("create depot dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");
    std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");

    let storage = QemuImgStorage::new();

    let new_golden_master = depot_directory.join("new_master.qcow2");
    storage
        .create_empty_disk(&new_golden_master, 20 * 1024 * 1024)
        .expect("create new golden master");

    let old_overlay_path = pool_directory.join("win11-gollum.qcow2");
    storage
        .create_empty_disk(&old_overlay_path, 10 * 1024 * 1024)
        .expect("create old overlay");

    let nvram_template_path = temporary_directory.path().join("template.fd");
    std::fs::write(&nvram_template_path, b"NEW_NVRAM_TEMPLATE").expect("write nvram template");

    let new_base_cache_path = pool_directory.join("new_base.qcow2");
    let nvram_path = nvram_directory.join("vars.fd");

    let pool_xml = format!(
        "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
        pool_directory.display()
    );

    let domain_info = DomainInfo {
        name: "win11-gollum".to_string(),
        state: DomainState::Shutoff,
        vcpu_count: Some(16),
        memory_kib: Some(16777216),
        autostart: true,
    };

    let hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", pool_xml)
        .with_domain(domain_info, CONCRETE_XML);

    let plan = OnehostPlan {
        prerequisite_image_builds: Vec::new(),
        actions: vec![InstancePlanAction::Recreate(RecreateState {
            reason: "Base image changed (forces replacement)".to_string(),
            previous_overlay_path: None,
            previous_pool: None,
            desired: DesiredInstance {
                instance_name: "win11-gollum".to_string(),
                concrete_xml: CONCRETE_XML.to_string(),
                target_pool: "default".to_string(),
                overlay_path: old_overlay_path.clone(),
                base_cache_path: new_base_cache_path.clone(),
                golden_master_path: new_golden_master,
                nvram_path: nvram_path.clone(),
                nvram_template_path,
            },
        })],
        dangling_snapshots: Vec::new(),
    };

    let applier = DomainLifecycleApplier::new(&hypervisor, &storage);
    applier.apply(&plan).expect("apply recreate should succeed");

    // Physical storage state verification
    assert!(new_base_cache_path.exists());
    let base_inspected = storage
        .inspect_image(&new_base_cache_path)
        .expect("inspect base");
    assert_eq!(base_inspected.virtual_size_bytes, 20 * 1024 * 1024);
    assert!(storage.check_image(&new_base_cache_path).is_ok());

    assert!(old_overlay_path.exists());
    let overlay_inspected = storage
        .inspect_image(&old_overlay_path)
        .expect("inspect recreated overlay");
    assert_eq!(overlay_inspected.backing_file, Some(new_base_cache_path));
    assert!(storage.check_image(&old_overlay_path).is_ok());

    assert!(nvram_path.exists());
    assert_eq!(
        std::fs::read(&nvram_path).expect("read nvram"),
        b"NEW_NVRAM_TEMPLATE"
    );

    // Verify observable hypervisor state
    let snapshot = hypervisor.snapshot();
    assert!(snapshot.domains.contains_key("win11-gollum"));
    assert_eq!(
        snapshot
            .domains
            .get("win11-gollum")
            .map(|entry| entry.info.state),
        Some(DomainState::Shutoff)
    );
    assert_eq!(
        snapshot
            .domains
            .get("win11-gollum")
            .map(|entry| entry.xml.as_str()),
        Some(CONCRETE_XML)
    );
    assert!(snapshot.storage_pools.contains_key("default"));
}

#[test]
fn test_apply_relocate_storage_pool_moves_overlay_and_rebases() {
    let temporary_directory = tempdir().expect("create tempdir");
    let depot_directory = temporary_directory.path().join("depot");
    let default_pool_directory = temporary_directory.path().join("default_pool");
    let bulk_pool_directory = temporary_directory.path().join("bulk_pool");

    std::fs::create_dir_all(&depot_directory).expect("create depot dir");
    std::fs::create_dir_all(&default_pool_directory).expect("create default pool dir");
    std::fs::create_dir_all(&bulk_pool_directory).expect("create bulk pool dir");

    let storage = QemuImgStorage::new();

    let golden_master_path = depot_directory.join("master.qcow2");
    storage
        .create_empty_disk(&golden_master_path, 20 * 1024 * 1024)
        .expect("create master");

    let source_overlay_path = default_pool_directory.join("win11-gollum.qcow2");
    storage
        .create_cow_overlay(&golden_master_path, &source_overlay_path)
        .expect("create source overlay");

    let target_base_cache_path = bulk_pool_directory.join("base.qcow2");
    let target_overlay_path = bulk_pool_directory.join("win11-gollum.qcow2");

    let default_pool_xml = format!(
        "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
        default_pool_directory.display()
    );
    let bulk_pool_xml = format!(
        "<pool type='dir'><name>bulk-data</name><target><path>{}</path></target></pool>",
        bulk_pool_directory.display()
    );

    let domain_info = DomainInfo {
        name: "win11-gollum".to_string(),
        state: DomainState::Shutoff,
        vcpu_count: Some(16),
        memory_kib: Some(16777216),
        autostart: false,
    };

    let concrete_xml = format!(
        "<domain><name>win11-gollum</name><source file='{}'/></domain>",
        target_overlay_path.display()
    );

    let hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", default_pool_xml)
        .with_pool_xml("bulk-data", bulk_pool_xml)
        .with_domain(domain_info, CONCRETE_XML);

    let plan = OnehostPlan {
        prerequisite_image_builds: Vec::new(),
        actions: vec![InstancePlanAction::RelocateStoragePool(PoolDriftedState {
            instance_name: "win11-gollum".to_string(),
            source_pool: "default".to_string(),
            target_pool: "bulk-data".to_string(),
            source_overlay_path: source_overlay_path.clone(),
            target_overlay_path: target_overlay_path.clone(),
            target_base_cache_path: target_base_cache_path.clone(),
            golden_master_path,
            concrete_xml: concrete_xml.clone(),
        })],
        dangling_snapshots: Vec::new(),
    };

    let applier = DomainLifecycleApplier::new(&hypervisor, &storage);
    applier
        .apply(&plan)
        .expect("relocate storage pool should succeed");

    // Physical storage state verification
    assert!(
        !source_overlay_path.exists(),
        "Source overlay must no longer exist after move"
    );
    assert!(
        target_overlay_path.exists(),
        "Target overlay must exist in target pool"
    );
    assert!(
        target_base_cache_path.exists(),
        "Target base cache must exist in target pool"
    );

    let inspected_target = storage
        .inspect_image(&target_overlay_path)
        .expect("inspect relocated overlay");
    assert_eq!(
        inspected_target.backing_file,
        Some(target_base_cache_path.clone())
    );
    assert!(storage.check_image(&target_overlay_path).is_ok());
    assert!(storage.check_image(&target_base_cache_path).is_ok());

    // Verify observable hypervisor state
    let snapshot = hypervisor.snapshot();
    assert!(snapshot.domains.contains_key("win11-gollum"));
    assert_eq!(
        snapshot
            .domains
            .get("win11-gollum")
            .map(|entry| entry.info.state),
        Some(DomainState::Shutoff)
    );
    assert_eq!(
        snapshot
            .domains
            .get("win11-gollum")
            .map(|entry| entry.xml.as_str()),
        Some(concrete_xml.as_str())
    );
    assert!(snapshot.storage_pools.contains_key("default"));
    assert!(snapshot.storage_pools.contains_key("bulk-data"));
}

#[test]
fn test_apply_delete_action_deprovisions() {
    let pool_directory = tempdir().expect("create tempdir");
    let pool_xml = format!(
        "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
        pool_directory.path().display()
    );
    let domain_info = DomainInfo {
        name: "win11-gollum".to_string(),
        state: DomainState::Shutoff,
        vcpu_count: Some(16),
        memory_kib: Some(16777216),
        autostart: true,
    };
    let hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", pool_xml)
        .with_domain(domain_info, CONCRETE_XML);
    let storage = QemuImgStorage::new();

    let delete_plan = OnehostPlan {
        prerequisite_image_builds: Vec::new(),
        actions: vec![InstancePlanAction::Delete(OrphanState {
            instance_name: "win11-gollum".to_string(),
            target_pool: Some("default".to_string()),
            overlay_path: None,
        })],
        dangling_snapshots: Vec::new(),
    };

    let applier = DomainLifecycleApplier::new(&hypervisor, &storage);
    applier
        .apply(&delete_plan)
        .expect("delete action should succeed");

    let snapshot = hypervisor.snapshot();
    assert!(!snapshot.domains.contains_key("win11-gollum"));
}

fn verify_destroyer_shutdown_and_undefine(force: bool) {
    let pool_directory = tempdir().expect("create tempdir");
    let pool_path = pool_directory.path();
    let base_image_path = pool_path.join("base.qcow2");
    let overlay_path = pool_path.join("win11-gollum.qcow2");

    let pool_xml = format!(
        "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
        pool_path.display()
    );

    let storage = QemuImgStorage::new();
    storage
        .create_empty_disk(&base_image_path, 20 * 1024 * 1024)
        .expect("create base image");
    storage
        .create_cow_overlay(&base_image_path, &overlay_path)
        .expect("create overlay on disk");

    assert!(overlay_path.exists(), "overlay must exist before destroy");
    let pre_inspection = storage
        .inspect_image(&overlay_path)
        .expect("inspect overlay before destroy");
    assert_eq!(pre_inspection.backing_file, Some(base_image_path.clone()));
    assert!(storage.check_image(&overlay_path).is_ok());

    let manifest =
        ManifestLoader::load_from_json_string(SAMPLE_MANIFEST_JSON).expect("load sample manifest");

    let domain_info = DomainInfo {
        name: "win11-gollum".to_string(),
        state: DomainState::Running,
        vcpu_count: Some(16),
        memory_kib: Some(16777216),
        autostart: true,
    };

    let hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", pool_xml)
        .with_domain(domain_info, CONCRETE_XML);

    let destroyer = DomainLifecycleDestroyer::new(&hypervisor, &storage);
    destroyer
        .destroy("win11-gollum", &manifest, &DestroyOptions { force })
        .expect("destroy should succeed");

    assert!(
        !overlay_path.exists(),
        "overlay disk must always be physically unlinked on destroy"
    );
    assert!(
        base_image_path.exists(),
        "base image must be preserved after overlay is unlinked"
    );
    assert!(storage.check_image(&base_image_path).is_ok());

    let snapshot = hypervisor.snapshot();
    assert!(!snapshot.domains.contains_key("win11-gollum"));
}

#[test]
fn test_destroyer_graceful_shutdown_and_undefine() {
    verify_destroyer_shutdown_and_undefine(false);
}

#[test]
fn test_destroyer_force_cuts_power_when_force_flag_is_set() {
    verify_destroyer_shutdown_and_undefine(true);
}

#[test]
fn test_destroyer_unlinks_cow_overlay_consistently() {
    let pool_directory = tempdir().expect("create tempdir");
    let pool_path = pool_directory.path();
    let base_image_path = pool_path.join("base.qcow2");
    let overlay_path = pool_path.join("win11-gollum.qcow2");

    let pool_xml = format!(
        "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
        pool_path.display()
    );

    let storage = QemuImgStorage::new();
    storage
        .create_empty_disk(&base_image_path, 20 * 1024 * 1024)
        .expect("create base image");
    storage
        .create_cow_overlay(&base_image_path, &overlay_path)
        .expect("create overlay on disk");

    assert!(overlay_path.exists(), "overlay must exist before destroy");
    let pre_inspection = storage
        .inspect_image(&overlay_path)
        .expect("inspect overlay before destroy");
    assert_eq!(pre_inspection.backing_file, Some(base_image_path.clone()));
    assert!(storage.check_image(&overlay_path).is_ok());

    let domain_info = DomainInfo {
        name: "win11-gollum".to_string(),
        state: DomainState::Running,
        vcpu_count: Some(16),
        memory_kib: Some(16777216),
        autostart: true,
    };
    let manifest =
        ManifestLoader::load_from_json_string(SAMPLE_MANIFEST_JSON).expect("load sample manifest");
    let hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", pool_xml)
        .with_domain(domain_info, CONCRETE_XML);

    let destroyer = DomainLifecycleDestroyer::new(&hypervisor, &storage);
    destroyer
        .destroy("win11-gollum", &manifest, &DestroyOptions { force: false })
        .expect("destroy should succeed");

    assert!(
        !overlay_path.exists(),
        "overlay disk must be physically unlinked from disk"
    );
    assert!(
        storage.inspect_image(&overlay_path).is_err(),
        "inspecting unlinked overlay should fail"
    );
    assert!(
        base_image_path.exists(),
        "base image must be preserved after overlay is unlinked"
    );
    assert!(
        storage.check_image(&base_image_path).is_ok(),
        "base image integrity must remain intact"
    );

    let snapshot = hypervisor.snapshot();
    assert!(!snapshot.domains.contains_key("win11-gollum"));
}

#[test]
fn test_destroyer_returns_instance_not_declared_for_unregistered_instance() {
    let manifest =
        ManifestLoader::load_from_json_string(SAMPLE_MANIFEST_JSON).expect("load sample manifest");
    let hypervisor = FakeHypervisor::new();
    let storage = QemuImgStorage::new();

    let destroyer = DomainLifecycleDestroyer::new(&hypervisor, &storage);
    let result = destroyer.destroy("non-existent-vm", &manifest, &DestroyOptions::default());

    let error = result.expect_err("expected InstanceNotDeclared error");
    assert!(matches!(
        error,
        LifecycleError::InstanceNotDeclared { instance_name } if instance_name == "non-existent-vm"
    ));
}

#[test]
fn test_destroyer_idempotent_undefine_ignores_domain_not_found_but_propagates_hypervisor_error() {
    let manifest =
        ManifestLoader::load_from_json_string(SAMPLE_MANIFEST_JSON).expect("load sample manifest");
    let pool_directory = tempdir().expect("create tempdir");
    let pool_xml = format!(
        "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
        pool_directory.path().display()
    );

    // Case 1: Domain does not exist in hypervisor -> idempotent success
    let hypervisor_without_domain =
        FakeHypervisor::new().with_pool_xml("default", pool_xml.clone());
    let storage = QemuImgStorage::new();
    let destroyer = DomainLifecycleDestroyer::new(&hypervisor_without_domain, &storage);

    let result = destroyer.destroy("win11-gollum", &manifest, &DestroyOptions::default());
    assert!(
        result.is_ok(),
        "destroying when domain is not found in hypervisor must succeed idempotently"
    );
    assert!(
        !hypervisor_without_domain
            .snapshot()
            .domains
            .contains_key("win11-gollum")
    );

    // Case 2: Hypervisor undefine fails with fatal error -> bubbles up error
    let hypervisor_with_error = FakeHypervisor::new()
        .with_pool_xml("default", pool_xml)
        .with_injected_domain_error("win11-gollum", "Libvirt daemon disconnected");
    let destroyer_error = DomainLifecycleDestroyer::new(&hypervisor_with_error, &storage);

    let error_result =
        destroyer_error.destroy("win11-gollum", &manifest, &DestroyOptions::default());
    assert!(error_result.is_err());
    assert!(matches!(
        error_result.expect_err("hypervisor error expected"),
        LifecycleError::HypervisorError { .. }
    ));
}

#[test]
fn test_destroyer_rejects_paused_domain_without_force_and_destroys_with_force() {
    let manifest =
        ManifestLoader::load_from_json_string(SAMPLE_MANIFEST_JSON).expect("load sample manifest");
    let pool_directory = tempdir().expect("create tempdir");
    let overlay_path = pool_directory.path().join("win11-gollum.qcow2");
    let pool_xml = format!(
        "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
        pool_directory.path().display()
    );
    let storage = QemuImgStorage::new();
    storage
        .create_empty_disk(&overlay_path, 20 * 1024 * 1024)
        .expect("create overlay");

    let domain_xml = format!(
        "<domain type='kvm'>\
           <name>win11-gollum</name>\
           <metadata><onehost:instance xmlns:onehost='https://middle-earth.internal/onehost' os-disk='sda'/></metadata>\
           <devices><disk type='file' device='disk'><source file='{}'/><target dev='sda' bus='sata'/></disk></devices>\
         </domain>",
        overlay_path.display()
    );
    let hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", pool_xml)
        .with_domain(
            DomainInfo {
                name: "win11-gollum".to_string(),
                state: DomainState::Paused,
                vcpu_count: Some(8),
                memory_kib: Some(8_388_608),
                autostart: false,
            },
            &domain_xml,
        );

    let destroyer = DomainLifecycleDestroyer::new(&hypervisor, &storage);
    let paused_error = destroyer
        .destroy("win11-gollum", &manifest, &DestroyOptions { force: false })
        .expect_err("paused domain must fail graceful destroy without --force");
    assert!(matches!(
        paused_error,
        LifecycleError::DomainShutdownFailed { ref instance_name, .. }
            if instance_name == "win11-gollum"
    ));
    assert!(overlay_path.exists());
    assert!(hypervisor.snapshot().domains.contains_key("win11-gollum"));

    destroyer
        .destroy("win11-gollum", &manifest, &DestroyOptions { force: true })
        .expect("paused domain must be destroyed when --force is set");
    assert!(!overlay_path.exists());
    assert!(!hypervisor.snapshot().domains.contains_key("win11-gollum"));
}

#[test]
fn test_destroyer_times_out_when_guest_ignores_graceful_shutdown() {
    let manifest =
        ManifestLoader::load_from_json_string(SAMPLE_MANIFEST_JSON).expect("load sample manifest");
    let pool_directory = tempdir().expect("create tempdir");
    let overlay_path = pool_directory.path().join("win11-gollum.qcow2");
    let pool_xml = format!(
        "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
        pool_directory.path().display()
    );
    let storage = QemuImgStorage::new();
    storage
        .create_empty_disk(&overlay_path, 20 * 1024 * 1024)
        .expect("create overlay");

    let hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", pool_xml)
        .with_unresponsive_guest_shutdown(true)
        .with_domain(
            DomainInfo {
                name: "win11-gollum".to_string(),
                state: DomainState::Running,
                vcpu_count: Some(8),
                memory_kib: Some(8_388_608),
                autostart: false,
            },
            CONCRETE_XML,
        );

    let destroyer = DomainLifecycleDestroyer::new(&hypervisor, &storage)
        .with_shutdown_polling(2, Duration::ZERO);
    let timeout_error = destroyer
        .destroy("win11-gollum", &manifest, &DestroyOptions { force: false })
        .expect_err("unresponsive guest must fail graceful destroy with timeout");
    assert!(matches!(
        timeout_error,
        LifecycleError::DomainShutdownFailed { ref instance_name, .. }
            if instance_name == "win11-gollum"
    ));
    assert!(overlay_path.exists());
    assert!(hypervisor.snapshot().domains.contains_key("win11-gollum"));
}

#[test]
fn test_destroyer_unlinks_relocated_live_attached_overlay() {
    let manifest =
        ManifestLoader::load_from_json_string(SAMPLE_MANIFEST_JSON).expect("load sample manifest");
    let temp_root = tempdir().expect("create tempdir");
    let declared_pool_dir = temp_root.path().join("declared-pool");
    let relocated_pool_dir = temp_root.path().join("relocated-pool");
    std::fs::create_dir_all(&declared_pool_dir).expect("create declared pool");
    std::fs::create_dir_all(&relocated_pool_dir).expect("create relocated pool");

    let relocated_overlay = relocated_pool_dir.join("win11-gollum.qcow2");
    let storage = QemuImgStorage::new();
    storage
        .create_empty_disk(&relocated_overlay, 20 * 1024 * 1024)
        .expect("create relocated overlay");

    let pool_xml = format!(
        "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
        declared_pool_dir.display()
    );
    let domain_xml = format!(
        "<domain type='kvm'>\
           <name>win11-gollum</name>\
           <metadata><onehost:instance xmlns:onehost='https://middle-earth.internal/onehost' os-disk='vda'/></metadata>\
           <devices><disk type='file' device='disk'><source file='{}'/><target dev='vda' bus='virtio'/></disk></devices>\
         </domain>",
        relocated_overlay.display()
    );
    let hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", pool_xml)
        .with_domain(
            DomainInfo {
                name: "win11-gollum".to_string(),
                state: DomainState::Shutoff,
                vcpu_count: Some(8),
                memory_kib: Some(8_388_608),
                autostart: false,
            },
            &domain_xml,
        );

    let destroyer = DomainLifecycleDestroyer::new(&hypervisor, &storage);
    destroyer
        .destroy("win11-gollum", &manifest, &DestroyOptions { force: false })
        .expect("destroy succeeds");

    assert!(
        !relocated_overlay.exists(),
        "destroyer must unlink the live attached OS disk even if relocated out of manifest pool"
    );
    assert!(!hypervisor.snapshot().domains.contains_key("win11-gollum"));
}

#[test]
fn test_apply_recover_dangling_snapshot_commits_unlinks_and_updates_xml() {
    let temp = tempdir().expect("create tempdir");
    let pool_dir = temp.path().join("pool");
    std::fs::create_dir_all(&pool_dir).expect("create pool dir");

    let base_path = pool_dir.join("base-r1.qcow2");
    let overlay_path = pool_dir.join("win11-gollum.qcow2");
    let snap_path = pool_dir.join("win11-gollum.vda.snap");
    let storage = QemuImgStorage::new();
    storage
        .create_empty_disk(&base_path, 20 * 1024 * 1024)
        .expect("create base");
    storage
        .create_cow_overlay(&base_path, &overlay_path)
        .expect("create overlay");
    storage
        .create_cow_overlay(&overlay_path, &snap_path)
        .expect("create dangling snap");

    let pool_xml = format!(
        "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
        pool_dir.display()
    );
    let snap_domain_xml = format!(
        "<domain type='kvm'>\
           <name>win11-gollum</name>\
           <metadata><onehost:instance xmlns:onehost='https://middle-earth.internal/onehost' os-disk='vda'/></metadata>\
           <devices>\
             <disk type='file' device='disk'>\
               <driver name='qemu' type='qcow2'/>\
               <source file='{}'/>\
               <target dev='vda' bus='virtio'/>\
             </disk>\
           </devices>\
         </domain>",
        snap_path.display()
    );

    let hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", pool_xml)
        .with_domain(
            DomainInfo {
                name: "win11-gollum".to_string(),
                state: DomainState::Shutoff,
                vcpu_count: Some(8),
                memory_kib: Some(8_388_608),
                autostart: false,
            },
            &snap_domain_xml,
        );

    let recovery_plan = OnehostPlan {
        prerequisite_image_builds: Vec::new(),
        actions: vec![InstancePlanAction::RecoverDanglingSnapshot(
            DanglingSnapshotState {
                instance_name: "win11-gollum".to_string(),
                snapshots: vec![DanglingSnapshotInfo {
                    target_device: "vda".to_string(),
                    snapshot_path: snap_path.clone(),
                    backing_file: Some(overlay_path.clone()),
                }],
                current_xml: snap_domain_xml,
            },
        )],
        dangling_snapshots: Vec::new(),
    };

    let applier = DomainLifecycleApplier::new(&hypervisor, &storage);
    applier
        .apply(&recovery_plan)
        .expect("offline recovery must commit .snap, update XML, and unlink .snap");

    assert!(
        !snap_path.exists(),
        "dangling .snap file must be unlinked after commit and XML update"
    );
    assert!(overlay_path.exists(), "real overlay disk must be preserved");
    assert!(storage.check_image(&overlay_path).is_ok());

    let snapshot = hypervisor.snapshot();
    let updated_entry = snapshot
        .domains
        .get("win11-gollum")
        .expect("domain must remain defined");
    assert!(
        updated_entry
            .xml
            .contains(&overlay_path.display().to_string())
    );
    assert!(!updated_entry.xml.contains(".snap"));
    assert_eq!(
        updated_entry.block_devices[0].source_file,
        Some(overlay_path)
    );
}

#[test]
fn test_apply_recover_dangling_snapshot_fails_safely_on_missing_backing_file() {
    let temp = tempdir().expect("create tempdir");
    let pool_dir = temp.path().join("pool");
    std::fs::create_dir_all(&pool_dir).expect("create pool dir");

    // Standalone .snap with NO backing file recorded
    let orphan_snap = pool_dir.join("win11-gollum.vda.snap");
    let storage = QemuImgStorage::new();
    storage
        .create_empty_disk(&orphan_snap, 20 * 1024 * 1024)
        .expect("create unbacked snap");

    let snap_xml = format!(
        "<domain type='kvm'>\
           <name>win11-gollum</name>\
           <metadata><onehost:instance xmlns:onehost='https://middle-earth.internal/onehost' os-disk='vda'/></metadata>\
           <devices><disk type='file' device='disk'><source file='{}'/><target dev='vda' bus='virtio'/></disk></devices>\
         </domain>",
        orphan_snap.display()
    );
    let hypervisor = FakeHypervisor::new().with_domain(
        DomainInfo {
            name: "win11-gollum".to_string(),
            state: DomainState::Shutoff,
            vcpu_count: Some(8),
            memory_kib: Some(8_388_608),
            autostart: false,
        },
        &snap_xml,
    );

    let plan = OnehostPlan {
        prerequisite_image_builds: Vec::new(),
        actions: vec![InstancePlanAction::RecoverDanglingSnapshot(
            DanglingSnapshotState {
                instance_name: "win11-gollum".to_string(),
                snapshots: vec![DanglingSnapshotInfo {
                    target_device: "vda".to_string(),
                    snapshot_path: orphan_snap.clone(),
                    backing_file: None,
                }],
                current_xml: snap_xml.clone(),
            },
        )],
        dangling_snapshots: Vec::new(),
    };

    let applier = DomainLifecycleApplier::new(&hypervisor, &storage);
    let error = applier
        .apply(&plan)
        .expect_err("recovery must fail safely when .snap has no backing overlay");
    assert!(matches!(
        error,
        LifecycleError::DanglingSnapshotRecoveryFailed { ref instance_name, .. }
            if instance_name == "win11-gollum"
    ));
    assert!(
        orphan_snap.exists(),
        "failed recovery must not delete .snap"
    );
    assert_eq!(
        hypervisor
            .snapshot()
            .domains
            .get("win11-gollum")
            .map(|d| d.xml.as_str()),
        Some(snap_xml.as_str())
    );
}

#[test]
fn test_apply_relocate_storage_pool_preserves_source_overlay_if_define_fails() {
    let temp = tempdir().expect("create tempdir");
    let depot_dir = temp.path().join("depot");
    let source_pool_dir = temp.path().join("pool-src");
    let target_pool_dir = temp.path().join("pool-dst");
    std::fs::create_dir_all(&depot_dir).expect("create depot");
    std::fs::create_dir_all(&source_pool_dir).expect("create src pool");
    std::fs::create_dir_all(&target_pool_dir).expect("create dst pool");

    let storage = QemuImgStorage::new();
    let master_path = depot_dir.join("base-r1.qcow2");
    storage
        .create_empty_disk(&master_path, 20 * 1024 * 1024)
        .expect("create master");

    let source_overlay = source_pool_dir.join("win11-gollum.qcow2");
    storage
        .create_cow_overlay(&master_path, &source_overlay)
        .expect("create source overlay");
    let original_sha = storage
        .compute_file_sha256(&source_overlay)
        .expect("hash source overlay");

    let target_base_cache = target_pool_dir.join("base-r1.qcow2");
    let target_overlay = target_pool_dir.join("win11-gollum.qcow2");

    let hypervisor = FakeHypervisor::new()
        .with_pool_xml(
            "default",
            format!(
                "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
                source_pool_dir.display()
            ),
        )
        .with_pool_xml(
            "fast-nvme",
            format!(
                "<pool type='dir'><name>fast-nvme</name><target><path>{}</path></target></pool>",
                target_pool_dir.display()
            ),
        )
        .with_domain(
            DomainInfo {
                name: "win11-gollum".to_string(),
                state: DomainState::Shutoff,
                vcpu_count: Some(8),
                memory_kib: Some(8_388_608),
                autostart: false,
            },
            CONCRETE_XML,
        );

    // Malformed XML forces define_domain to fail AFTER copy + rebase
    let plan = OnehostPlan {
        prerequisite_image_builds: Vec::new(),
        actions: vec![InstancePlanAction::RelocateStoragePool(PoolDriftedState {
            instance_name: "win11-gollum".to_string(),
            source_pool: "default".to_string(),
            target_pool: "fast-nvme".to_string(),
            source_overlay_path: source_overlay.clone(),
            target_overlay_path: target_overlay.clone(),
            target_base_cache_path: target_base_cache,
            golden_master_path: master_path,
            concrete_xml: "<domain><broken".to_string(),
        })],
        dangling_snapshots: Vec::new(),
    };

    let applier = DomainLifecycleApplier::new(&hypervisor, &storage);
    assert!(
        applier.apply(&plan).is_err(),
        "relocation must fail when define_domain rejects XML"
    );

    assert!(
        source_overlay.exists(),
        "source overlay must remain intact when define_domain fails"
    );
    assert_eq!(
        storage
            .compute_file_sha256(&source_overlay)
            .expect("rehash source overlay"),
        original_sha
    );
    assert!(
        !target_overlay.exists(),
        "partial target overlay must be cleaned up on relocation failure"
    );
    assert_eq!(
        hypervisor
            .snapshot()
            .domains
            .get("win11-gollum")
            .map(|d| d.xml.as_str()),
        Some(CONCRETE_XML)
    );
}

#[test]
fn test_apply_recreate_unlinks_previous_pool_overlay_on_simultaneous_image_and_pool_change() {
    let temp = tempdir().expect("create tempdir");
    let depot_dir = temp.path().join("depot");
    let old_pool_dir = temp.path().join("pool-old");
    let new_pool_dir = temp.path().join("pool-new");
    let nvram_dir = temp.path().join("nvram");
    std::fs::create_dir_all(&depot_dir).expect("create depot");
    std::fs::create_dir_all(&old_pool_dir).expect("create old pool");
    std::fs::create_dir_all(&new_pool_dir).expect("create new pool");
    std::fs::create_dir_all(&nvram_dir).expect("create nvram");

    let storage = QemuImgStorage::new();
    let old_base = old_pool_dir.join("base-r1.qcow2");
    let old_overlay = old_pool_dir.join("win11-gollum.qcow2");
    let new_master = depot_dir.join("base-r2.qcow2");
    let new_base_cache = new_pool_dir.join("base-r2.qcow2");
    let new_overlay = new_pool_dir.join("win11-gollum.qcow2");
    let nvram_template = temp.path().join("OVMF_VARS.fd");
    let nvram_path = nvram_dir.join("win11-gollum_VARS.fd");
    std::fs::write(&nvram_template, b"NVRAM").expect("write nvram template");

    storage
        .create_empty_disk(&old_base, 20 * 1024 * 1024)
        .expect("create old base");
    storage
        .create_cow_overlay(&old_base, &old_overlay)
        .expect("create old overlay");
    storage
        .create_empty_disk(&new_master, 20 * 1024 * 1024)
        .expect("create new master");

    let hypervisor = FakeHypervisor::new()
        .with_pool_xml(
            "pool-old",
            format!(
                "<pool type='dir'><name>pool-old</name><target><path>{}</path></target></pool>",
                old_pool_dir.display()
            ),
        )
        .with_pool_xml(
            "pool-new",
            format!(
                "<pool type='dir'><name>pool-new</name><target><path>{}</path></target></pool>",
                new_pool_dir.display()
            ),
        )
        .with_domain(
            DomainInfo {
                name: "win11-gollum".to_string(),
                state: DomainState::Shutoff,
                vcpu_count: Some(8),
                memory_kib: Some(8_388_608),
                autostart: false,
            },
            CONCRETE_XML,
        );

    let plan = OnehostPlan {
        prerequisite_image_builds: Vec::new(),
        actions: vec![InstancePlanAction::Recreate(RecreateState {
            reason: "Base image changed to 'base-r2.qcow2' (forces replacement)".to_string(),
            previous_overlay_path: Some(old_overlay.clone()),
            previous_pool: Some("pool-old".to_string()),
            desired: DesiredInstance {
                instance_name: "win11-gollum".to_string(),
                concrete_xml: CONCRETE_XML.to_string(),
                target_pool: "pool-new".to_string(),
                overlay_path: new_overlay.clone(),
                base_cache_path: new_base_cache.clone(),
                golden_master_path: new_master,
                nvram_path,
                nvram_template_path: nvram_template,
            },
        })],
        dangling_snapshots: Vec::new(),
    };

    let applier = DomainLifecycleApplier::new(&hypervisor, &storage);
    applier
        .apply(&plan)
        .expect("recreate across pools succeeds");

    assert!(
        !old_overlay.exists(),
        "previous pool's overlay must be unlinked during simultaneous image+pool recreate"
    );
    assert!(
        new_overlay.exists(),
        "new overlay must exist in target pool"
    );
    assert_eq!(
        storage
            .inspect_image(&new_overlay)
            .expect("inspect new overlay")
            .backing_file,
        Some(new_base_cache)
    );
}

#[test]
fn test_destroyer_destroys_managed_orphan_domain_and_rejects_unmanaged_domain() {
    let manifest =
        ManifestLoader::load_from_json_string(SAMPLE_MANIFEST_JSON).expect("load sample manifest");
    let temp = tempdir().expect("create tempdir");
    let pool_dir = temp.path().join("orphan-pool");
    std::fs::create_dir_all(&pool_dir).expect("create orphan pool dir");

    let orphan_overlay = pool_dir.join("win11-orphan.qcow2");
    let storage = QemuImgStorage::new();
    storage
        .create_empty_disk(&orphan_overlay, 20 * 1024 * 1024)
        .expect("create orphan overlay");

    let orphan_xml = format!(
        "<domain type='kvm'>\
           <name>win11-orphan</name>\
           <metadata><onehost:instance xmlns:onehost='https://middle-earth.internal/onehost' os-disk='vda'/></metadata>\
           <devices><disk type='file' device='disk'><source file='{}'/><target dev='vda' bus='virtio'/></disk></devices>\
         </domain>",
        orphan_overlay.display()
    );
    let unmanaged_xml = "<domain type='kvm'><name>manual-linux</name></domain>";

    let hypervisor = FakeHypervisor::new()
        .with_pool_xml(
            "orphan-pool",
            format!(
                "<pool type='dir'><name>orphan-pool</name><target><path>{}</path></target></pool>",
                pool_dir.display()
            ),
        )
        .with_domain(
            DomainInfo {
                name: "win11-orphan".to_string(),
                state: DomainState::Shutoff,
                vcpu_count: Some(8),
                memory_kib: Some(8_388_608),
                autostart: false,
            },
            &orphan_xml,
        )
        .with_domain(
            DomainInfo {
                name: "manual-linux".to_string(),
                state: DomainState::Shutoff,
                vcpu_count: Some(4),
                memory_kib: Some(4_194_304),
                autostart: false,
            },
            unmanaged_xml,
        );

    let destroyer = DomainLifecycleDestroyer::new(&hypervisor, &storage);

    // 1. Managed Orphan Domain can be destroyed directly via `destroy`
    destroyer
        .destroy("win11-orphan", &manifest, &DestroyOptions::default())
        .expect("destroy must support managed orphan domains");
    assert!(!orphan_overlay.exists());
    assert!(!hypervisor.snapshot().domains.contains_key("win11-orphan"));

    // 2. Unmanaged domain is strictly rejected
    let unmanaged_err = destroyer
        .destroy("manual-linux", &manifest, &DestroyOptions::default())
        .expect_err("destroy must reject unmanaged domains");
    assert!(matches!(
        unmanaged_err,
        LifecycleError::UnmanagedDomainConflict { ref instance_name }
            if instance_name == "manual-linux"
    ));
    assert!(hypervisor.snapshot().domains.contains_key("manual-linux"));
}
