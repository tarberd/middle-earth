use std::path::{Path, PathBuf};
use tempfile::tempdir;

use onehost::hypervisor::traits::{DomainInfo, DomainState, Hypervisor};
use onehost::lifecycle::planner::InstancePlanAction;
use onehost::lifecycle::state::{
    AbsentState, BrokenStorageReason, ConvergedState, DanglingSnapshotInfo, DesiredInstance,
    ObservedInstanceState, ObservedStorageState, OrphanState, PoolDriftedState,
    ReconciledInstanceState, RecreateState, RemovedState, XmlDriftedState,
    backup_snapshot_filename, classify_instance, is_dangling_snapshot_path, observe_instance,
};
use onehost::lifecycle::{LifecycleError, QuiescentHypervisor};
use onehost::storage::QemuImgStorage;
use onehost_test_support::FakeHypervisor;

fn shutoff_info(name: &str) -> DomainInfo {
    DomainInfo {
        name: name.to_string(),
        state: DomainState::Shutoff,
        vcpu_count: Some(8),
        memory_kib: Some(8_388_608),
        autostart: false,
    }
}

fn managed_xml(name: &str, os_disk: &str, disk_path: &Path) -> String {
    format!(
        "<domain type='kvm'>\
           <name>{name}</name>\
           <metadata>\
             <onehost:instance xmlns:onehost='https://middle-earth.internal/onehost' os-disk='{os_disk}'/>\
           </metadata>\
           <devices>\
             <disk type='file' device='disk'>\
               <source file='{}'/>\
               <target dev='{os_disk}' bus='virtio'/>\
             </disk>\
           </devices>\
         </domain>",
        disk_path.display()
    )
}

#[test]
fn test_snapshot_path_helpers() {
    assert_eq!(backup_snapshot_filename("gollum", "vda"), "gollum.vda.snap");
    assert!(is_dangling_snapshot_path(Path::new(
        "/var/lib/onehost/images/gollum.vda.snap"
    )));
    assert!(!is_dangling_snapshot_path(Path::new(
        "/var/lib/onehost/images/gollum.qcow2"
    )));
}

#[test]
fn test_observe_instance_returns_absent_when_domain_not_defined() {
    let hypervisor = FakeHypervisor::new();
    let storage = QemuImgStorage::new();

    let observed = observe_instance(&hypervisor, &storage, "gollum").expect("observe absent");
    assert_eq!(observed, ObservedInstanceState::Absent);
}

#[test]
fn test_observe_instance_classifies_clean_overlay_and_management_flag() {
    let temp = tempdir().expect("create tempdir");
    let base_path = temp.path().join("base-r1.qcow2");
    let overlay_path = temp.path().join("gollum.qcow2");
    let storage = QemuImgStorage::new();
    storage
        .create_empty_disk(&base_path, 20 * 1024 * 1024)
        .expect("create base");
    storage
        .create_cow_overlay(&base_path, &overlay_path)
        .expect("create overlay");

    let hypervisor = FakeHypervisor::new().with_domain(
        shutoff_info("gollum"),
        managed_xml("gollum", "vda", &overlay_path),
    );

    let observed = observe_instance(&hypervisor, &storage, "gollum").expect("observe clean");
    match observed {
        ObservedInstanceState::Defined(domain) => {
            assert!(domain.is_managed);
            assert_eq!(domain.os_disk_target.as_deref(), Some("vda"));
            assert_eq!(
                domain.primary_disk_path().as_deref(),
                Some(overlay_path.as_path())
            );
            match domain.storage {
                ObservedStorageState::CleanOverlay {
                    target_device,
                    overlay_path: observed_overlay,
                    inspection,
                } => {
                    assert_eq!(target_device, "vda");
                    assert_eq!(observed_overlay, overlay_path);
                    assert_eq!(inspection.backing_file, Some(base_path));
                }
                other => unreachable!("expected CleanOverlay, got {other:?}"),
            }
        }
        ObservedInstanceState::Absent => unreachable!("expected Defined"),
    }
}

#[test]
fn test_observe_instance_classifies_dangling_snapshot_with_backing_file() {
    let temp = tempdir().expect("create tempdir");
    let base_path = temp.path().join("base-r1.qcow2");
    let overlay_path = temp.path().join("gollum.qcow2");
    let snap_path = temp.path().join(backup_snapshot_filename("gollum", "vda"));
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

    let hypervisor = FakeHypervisor::new().with_domain(
        shutoff_info("gollum"),
        managed_xml("gollum", "vda", &snap_path),
    );

    let observed = observe_instance(&hypervisor, &storage, "gollum").expect("observe snap");
    match observed {
        ObservedInstanceState::Defined(domain) => match domain.storage {
            ObservedStorageState::DanglingSnapshot { snapshots } => {
                assert_eq!(
                    snapshots,
                    vec![DanglingSnapshotInfo {
                        target_device: "vda".to_string(),
                        snapshot_path: snap_path,
                        backing_file: Some(overlay_path),
                    }]
                );
            }
            other => unreachable!("expected DanglingSnapshot, got {other:?}"),
        },
        ObservedInstanceState::Absent => unreachable!("expected Defined"),
    }
}

#[test]
fn test_observe_instance_classifies_all_broken_storage_reasons() {
    let temp = tempdir().expect("create tempdir");
    let storage = QemuImgStorage::new();

    // 1. Missing os-disk metadata
    let missing_meta_xml = "<domain type='kvm'><name>unmanaged</name></domain>";
    let hv_meta = FakeHypervisor::new().with_domain(shutoff_info("unmanaged"), missing_meta_xml);
    match observe_instance(&hv_meta, &storage, "unmanaged").expect("observe missing meta") {
        ObservedInstanceState::Defined(domain) => {
            assert!(!domain.is_managed);
            assert_eq!(
                domain.storage,
                ObservedStorageState::Broken {
                    reason: BrokenStorageReason::MissingOsDiskMetadata,
                }
            );
        }
        ObservedInstanceState::Absent => unreachable!("expected Defined"),
    }

    // 2. Detached os-disk
    let detached_xml = "<domain type='kvm'>\
        <name>detached</name>\
        <metadata><onehost:instance xmlns:onehost='https://middle-earth.internal/onehost' os-disk='vda'/></metadata>\
        <devices/>\
      </domain>";
    let hv_detached = FakeHypervisor::new().with_domain(shutoff_info("detached"), detached_xml);
    match observe_instance(&hv_detached, &storage, "detached").expect("observe detached") {
        ObservedInstanceState::Defined(domain) => {
            assert_eq!(
                domain.storage,
                ObservedStorageState::Broken {
                    reason: BrokenStorageReason::DetachedOsDisk {
                        target_device: "vda".to_string(),
                    },
                }
            );
        }
        ObservedInstanceState::Absent => unreachable!("expected Defined"),
    }

    // 3. Missing overlay file on disk
    let missing_overlay = temp.path().join("does-not-exist.qcow2");
    let hv_missing = FakeHypervisor::new().with_domain(
        shutoff_info("missing-file"),
        managed_xml("missing-file", "vda", &missing_overlay),
    );
    match observe_instance(&hv_missing, &storage, "missing-file").expect("observe missing file") {
        ObservedInstanceState::Defined(domain) => {
            assert_eq!(
                domain.storage,
                ObservedStorageState::Broken {
                    reason: BrokenStorageReason::MissingOverlayFile {
                        target_device: "vda".to_string(),
                        path: missing_overlay,
                    },
                }
            );
        }
        ObservedInstanceState::Absent => unreachable!("expected Defined"),
    }
}

fn sample_desired(root: &Path, name: &str, pool: &str, base_filename: &str) -> DesiredInstance {
    let pool_dir = root.join(pool);
    let overlay_path = pool_dir.join(format!("{name}.qcow2"));
    DesiredInstance {
        instance_name: name.to_string(),
        concrete_xml: managed_xml(name, "vda", &overlay_path),
        target_pool: pool.to_string(),
        overlay_path,
        base_cache_path: pool_dir.join(base_filename),
        golden_master_path: root.join("store").join(base_filename),
        nvram_path: root.join("nvram").join(format!("{name}_VARS.fd")),
        nvram_template_path: root.join("OVMF_VARS.fd"),
    }
}

#[test]
fn test_classify_instance_covers_all_manifest_relative_states() {
    let temp = tempdir().expect("create tempdir");
    let storage = QemuImgStorage::new();
    let pool_a = temp.path().join("pool-a");
    let pool_b = temp.path().join("pool-b");
    std::fs::create_dir_all(&pool_a).expect("create pool-a");
    std::fs::create_dir_all(&pool_b).expect("create pool-b");

    let base_r1 = "base-r1.qcow2";
    let base_r2 = "base-r2.qcow2";
    let base_r1_path = pool_a.join(base_r1);
    let overlay_a = pool_a.join("gollum.qcow2");
    storage
        .create_empty_disk(&base_r1_path, 20 * 1024 * 1024)
        .expect("create base r1");
    storage
        .create_cow_overlay(&base_r1_path, &overlay_a)
        .expect("create overlay");

    let desired_a_r1 = sample_desired(temp.path(), "gollum", "pool-a", base_r1);
    let resolve_pool = |dir: &Path| {
        if dir == pool_a {
            Some("pool-a".to_string())
        } else if dir == pool_b {
            Some("pool-b".to_string())
        } else {
            None
        }
    };

    // 1. Absent
    let absent = classify_instance(
        ObservedInstanceState::Absent,
        desired_a_r1.clone(),
        base_r1,
        resolve_pool,
    )
    .expect("classify absent");
    assert!(matches!(absent, ReconciledInstanceState::Absent(_)));

    // 2. Converged
    let hv_clean = FakeHypervisor::new().with_domain(
        shutoff_info("gollum"),
        managed_xml("gollum", "vda", &overlay_a),
    );
    let observed_clean = observe_instance(&hv_clean, &storage, "gollum").expect("observe clean");
    let converged = classify_instance(
        observed_clean.clone(),
        desired_a_r1.clone(),
        base_r1,
        resolve_pool,
    )
    .expect("classify converged");
    assert_eq!(
        converged,
        ReconciledInstanceState::Converged(ConvergedState {
            instance_name: "gollum".to_string()
        })
    );

    // 3. XmlDrifted
    let mut desired_xml_drift = desired_a_r1.clone();
    desired_xml_drift.concrete_xml = desired_xml_drift
        .concrete_xml
        .replace("</domain>", "<vcpu>8</vcpu></domain>");
    let xml_drifted = classify_instance(
        observed_clean.clone(),
        desired_xml_drift,
        base_r1,
        resolve_pool,
    )
    .expect("classify xml drifted");
    assert!(matches!(
        xml_drifted,
        ReconciledInstanceState::XmlDrifted(_)
    ));

    // 4. PoolDrifted
    let desired_pool_b = sample_desired(temp.path(), "gollum", "pool-b", base_r1);
    let pool_drifted = classify_instance(
        observed_clean.clone(),
        desired_pool_b,
        base_r1,
        resolve_pool,
    )
    .expect("classify pool drifted");
    assert!(matches!(
        pool_drifted,
        ReconciledInstanceState::PoolDrifted(ref state)
            if state.source_pool == "pool-a" && state.target_pool == "pool-b"
    ));

    // 5. BaseImageDrifted
    let desired_r2 = sample_desired(temp.path(), "gollum", "pool-a", base_r2);
    let base_drifted = classify_instance(observed_clean, desired_r2, base_r2, resolve_pool)
        .expect("classify base drifted");
    assert!(matches!(
        base_drifted,
        ReconciledInstanceState::BaseImageDrifted(_)
    ));

    // 6. BrokenStorage
    let hv_broken = FakeHypervisor::new().with_domain(
        shutoff_info("gollum"),
        managed_xml("gollum", "vda", &PathBuf::from("/nonexistent/gollum.qcow2")),
    );
    let observed_broken = observe_instance(&hv_broken, &storage, "gollum").expect("observe broken");
    let broken = classify_instance(observed_broken, desired_a_r1.clone(), base_r1, resolve_pool)
        .expect("classify broken");
    assert!(matches!(broken, ReconciledInstanceState::BrokenStorage(_)));

    // 7. DanglingSnapshot
    let snap_path = pool_a.join(backup_snapshot_filename("gollum", "vda"));
    storage
        .create_cow_overlay(&overlay_a, &snap_path)
        .expect("create snap");
    let hv_snap = FakeHypervisor::new().with_domain(
        shutoff_info("gollum"),
        managed_xml("gollum", "vda", &snap_path),
    );
    let observed_snap = observe_instance(&hv_snap, &storage, "gollum").expect("observe snap");
    let dangling = classify_instance(observed_snap, desired_a_r1, base_r1, resolve_pool)
        .expect("classify snap");
    assert!(matches!(
        dangling,
        ReconciledInstanceState::DanglingSnapshot(_)
    ));
}

#[test]
fn test_quiescent_witness_and_typed_state_transitions() {
    let temp = tempdir().expect("create tempdir");
    let store_dir = temp.path().join("store");
    let pool_a = temp.path().join("pool-a");
    let pool_b = temp.path().join("pool-b");
    let nvram_dir = temp.path().join("nvram");
    std::fs::create_dir_all(&store_dir).expect("create store");
    std::fs::create_dir_all(&pool_a).expect("create pool-a");
    std::fs::create_dir_all(&pool_b).expect("create pool-b");
    std::fs::create_dir_all(&nvram_dir).expect("create nvram");
    std::fs::write(temp.path().join("OVMF_VARS.fd"), b"NVRAM").expect("write nvram template");

    let storage = QemuImgStorage::new();
    let master_r1 = store_dir.join("base-r1.qcow2");
    storage
        .create_empty_disk(&master_r1, 20 * 1024 * 1024)
        .expect("create master r1");

    let pool_a_xml = format!(
        "<pool type='dir'><name>pool-a</name><target><path>{}</path></target></pool>",
        pool_a.display()
    );
    let pool_b_xml = format!(
        "<pool type='dir'><name>pool-b</name><target><path>{}</path></target></pool>",
        pool_b.display()
    );

    // 1. QuiescentHypervisor rejects running managed domain
    let hv_running = FakeHypervisor::new().with_domain(
        DomainInfo {
            name: "gollum".to_string(),
            state: DomainState::Running,
            vcpu_count: Some(8),
            memory_kib: Some(8_388_608),
            autostart: false,
        },
        managed_xml("gollum", "vda", &pool_a.join("gollum.qcow2")),
    );
    let quiescence_err = QuiescentHypervisor::verify(&hv_running, ["gollum".to_string()])
        .err()
        .expect("running managed domain must fail quiescence verification");
    assert!(matches!(
        quiescence_err,
        LifecycleError::HypervisorNotQuiescent { ref active_domains } if active_domains == &vec!["gollum".to_string()]
    ));

    // 2. Typed transitions: Absent -> Converged -> XmlDrifted -> PoolDrifted -> Recreate -> Orphan -> Removed
    let hv = FakeHypervisor::new()
        .with_pool_xml("pool-a", pool_a_xml)
        .with_pool_xml("pool-b", pool_b_xml);
    let quiescent = QuiescentHypervisor::verify(&hv, ["gollum".to_string()]).expect("quiescent");

    let desired_a = sample_desired(temp.path(), "gollum", "pool-a", "base-r1.qcow2");
    let converged = AbsentState {
        desired: desired_a.clone(),
    }
    .create(&quiescent, &storage)
    .expect("Absent -> Converged");
    assert_eq!(converged.instance_name, "gollum");

    let updated_xml = desired_a
        .concrete_xml
        .replace("</domain>", "<vcpu>4</vcpu></domain>");
    let converged_xml = XmlDriftedState {
        instance_name: "gollum".to_string(),
        concrete_xml: updated_xml,
        diff_summary: "vcpu added".to_string(),
    }
    .update_domain_xml(&quiescent)
    .expect("XmlDrifted -> Converged");
    assert_eq!(converged_xml.instance_name, "gollum");

    let desired_b = sample_desired(temp.path(), "gollum", "pool-b", "base-r1.qcow2");
    let converged_relocated = PoolDriftedState {
        instance_name: "gollum".to_string(),
        source_pool: "pool-a".to_string(),
        target_pool: "pool-b".to_string(),
        source_overlay_path: desired_a.overlay_path.clone(),
        target_overlay_path: desired_b.overlay_path.clone(),
        target_base_cache_path: desired_b.base_cache_path.clone(),
        golden_master_path: desired_b.golden_master_path.clone(),
        concrete_xml: desired_b.concrete_xml.clone(),
    }
    .relocate_storage_pool(&quiescent, &storage)
    .expect("PoolDrifted -> Converged");
    assert_eq!(converged_relocated.instance_name, "gollum");
    assert!(desired_b.overlay_path.exists());

    let converged_recreated = RecreateState {
        reason: "rebuild".to_string(),
        previous_overlay_path: None,
        previous_pool: None,
        desired: desired_b.clone(),
    }
    .recreate(&quiescent, &storage)
    .expect("BaseImageDrifted -> Converged");
    assert_eq!(converged_recreated.instance_name, "gollum");

    let removed = OrphanState {
        instance_name: "gollum".to_string(),
        target_pool: Some("pool-b".to_string()),
        overlay_path: Some(desired_b.overlay_path.clone()),
    }
    .delete(&quiescent, &storage)
    .expect("Orphan -> Removed");
    assert_eq!(
        removed,
        RemovedState {
            instance_name: "gollum".to_string()
        }
    );
    assert!(hv.domain_info("gollum").is_err());
    assert!(!desired_b.overlay_path.exists());

    // 3. Verify flat JSON round-trip via #[serde(flatten)] on wrapped state structs
    let action = InstancePlanAction::Create(AbsentState { desired: desired_a });
    let json = serde_json::to_string(&action).expect("serialize action");
    assert!(json.contains("\"instance_name\":\"gollum\""));
    let parsed: InstancePlanAction = serde_json::from_str(&json).expect("deserialize action");
    assert_eq!(parsed, action);
}

#[test]
fn test_classify_instance_rejects_unmanaged_conflict_and_missing_os_disk_metadata() {
    let temp = tempdir().expect("create tempdir");
    let storage = QemuImgStorage::new();
    let desired = sample_desired(temp.path(), "gollum", "pool-a", "base-r1.qcow2");
    let resolve_pool = |_dir: &Path| Some("pool-a".to_string());

    // 1. Unmanaged domain (no <onehost:instance/>) -> UnmanagedDomainConflict
    let unmanaged_xml = "<domain type='kvm'><name>gollum</name></domain>";
    let hv_unmanaged = FakeHypervisor::new().with_domain(shutoff_info("gollum"), unmanaged_xml);
    let observed_unmanaged =
        observe_instance(&hv_unmanaged, &storage, "gollum").expect("observe unmanaged");
    let unmanaged_err = classify_instance(
        observed_unmanaged,
        desired.clone(),
        "base-r1.qcow2",
        resolve_pool,
    )
    .expect_err("unmanaged domain with declared name must be rejected");
    assert!(matches!(
        unmanaged_err,
        LifecycleError::UnmanagedDomainConflict { ref instance_name } if instance_name == "gollum"
    ));

    // 2. Managed domain (<onehost:instance/>) missing os-disk attribute -> MissingOsDiskMetadata
    let missing_os_disk_xml = "<domain type='kvm'>\
        <name>gollum</name>\
        <metadata><onehost:instance xmlns:onehost='https://middle-earth.internal/onehost'/></metadata>\
      </domain>";
    let hv_missing_os =
        FakeHypervisor::new().with_domain(shutoff_info("gollum"), missing_os_disk_xml);
    let observed_missing_os =
        observe_instance(&hv_missing_os, &storage, "gollum").expect("observe missing os-disk");
    let missing_os_err =
        classify_instance(observed_missing_os, desired, "base-r1.qcow2", resolve_pool)
            .expect_err("managed domain missing os-disk must be rejected");
    assert!(matches!(
        missing_os_err,
        LifecycleError::MissingOsDiskMetadata { ref instance_name } if instance_name == "gollum"
    ));
}
