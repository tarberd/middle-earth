use std::path::Path;
use tempfile::tempdir;

use onehost::hypervisor::traits::{DomainInfo, DomainState};
use onehost::lifecycle::state::{
    BrokenStorageReason, DanglingSnapshotInfo, ObservedInstanceState, ObservedStorageState,
    backup_snapshot_filename, is_dangling_snapshot_path, observe_instance,
};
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
             <onehost:instance xmlns:onehost='https://middle-earth.internal/onehost' managed='true' os-disk='{os_disk}'/>\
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
        <metadata><onehost:instance xmlns:onehost='https://middle-earth.internal/onehost' managed='true' os-disk='vda'/></metadata>\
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
