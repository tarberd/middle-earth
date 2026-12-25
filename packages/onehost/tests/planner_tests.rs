use std::collections::HashMap;
use std::path::PathBuf;

use onehost::config::model::{
    FlavorConfiguration, InstanceConfiguration, OnehostManifest, StorageDirectoriesConfiguration,
};
use onehost::hypervisor::traits::{BlockDeviceInfo, DomainInfo, DomainState};
use onehost::image::tag::FlavorResolutionError;
use onehost::lifecycle::{
    DanglingSnapshotAlert, DomainLifecyclePlanner, InstancePlanAction, LifecycleError,
};
use onehost::storage::QemuImgStorage;
use onehost_test_support::FakeHypervisor;

const SAMPLE_TEMPLATE_XML: &str = r#"<domain type='kvm'>
  <name>TEMPLATE-PLACEHOLDER</name>
  <uuid>00000000-0000-0000-0000-000000000000</uuid>
  <metadata>
    <onehost:instance xmlns:onehost='https://middle-earth.internal/onehost' os-disk='sda'/>
  </metadata>
  <memory unit='KiB'>16777216</memory>
  <vcpu placement='static'>16</vcpu>
  <os>
    <type arch='x86_64' machine='pc-q35-9.1'>hvm</type>
    <loader readonly='yes' type='pflash'>/run/libvirt/nix-ovmf/edk2-x86_64-secure-code.fd</loader>
    <nvram template='/run/libvirt/nix-ovmf/edk2-i386-vars.fd'>/placeholder/nvram.fd</nvram>
  </os>
  <devices>
    <disk type='file' device='disk'>
      <target dev='sda' bus='sata'/>
    </disk>
  </devices>
</domain>"#;

pub struct PlannerTestFixture {
    pub temporary_directory: tempfile::TempDir,
    pub manifest: OnehostManifest,
    pub depot_store_dir: PathBuf,
    pub nvram_dir: PathBuf,
    pub pool_directory: PathBuf,
    pub bulk_pool_directory: PathBuf,
    pub storage: QemuImgStorage,
}

impl PlannerTestFixture {
    fn new() -> Self {
        let temporary_directory = tempfile::tempdir().expect("create tempdir");
        let temporary_path = temporary_directory.path();

        let depot_store_dir = temporary_path.join("depot/store");
        let depot_iso_dir = temporary_path.join("depot/iso");
        let depot_backup_dir = temporary_path.join("depot/backup");
        let nvram_dir = temporary_path.join("nvram");
        let nvram_template = temporary_path.join("edk2-vars.fd");
        let ovmf_code = temporary_path.join("edk2-code.fd");
        let pool_directory = temporary_path.join("pool-default");
        let bulk_pool_directory = temporary_path.join("pool-bulk");

        std::fs::create_dir_all(&depot_store_dir).expect("create depot store");
        std::fs::create_dir_all(&depot_iso_dir).expect("create depot iso");
        std::fs::create_dir_all(&depot_backup_dir).expect("create depot backup");
        std::fs::create_dir_all(&nvram_dir).expect("create nvram dir");
        std::fs::create_dir_all(&pool_directory).expect("create pool dir");
        std::fs::create_dir_all(&bulk_pool_directory).expect("create bulk pool dir");
        std::fs::write(&nvram_template, b"NVRAM_TEMPLATE").expect("write nvram template");
        std::fs::write(&ovmf_code, b"OVMF_CODE").expect("write ovmf code");

        let oemdrv_path = temporary_path.join("oemdrv");
        std::fs::write(&oemdrv_path, b"test-oemdrv-content").expect("write oemdrv");
        let extra_isos = HashMap::new();

        let storage_config = StorageDirectoriesConfiguration::new(
            depot_store_dir.clone(),
            depot_iso_dir,
            depot_backup_dir,
            nvram_dir.clone(),
            nvram_template,
            ovmf_code,
        );

        let isos = vec![
            "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/r1"
                .parse()
                .expect("valid iso tag"),
        ];

        let mut flavors = HashMap::new();
        flavors.insert(
            "looking-glass".to_string(),
            FlavorConfiguration::new(oemdrv_path, extra_isos),
        );

        let mut instances = HashMap::new();
        instances.insert(
            "win11-gollum".to_string(),
            InstanceConfiguration::new(
                "e5a7d620-8931-4bf6-98ec-7e44a30e8c45"
                    .parse()
                    .expect("valid uuid"),
                PathBuf::from("/nix/store/7q8w9e12345678-win11-template.xml"),
                "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/looking-glass/r1"
                    .parse()
                    .expect("valid image tag"),
                "default",
            ),
        );

        let manifest = OnehostManifest::new("1.0", storage_config, isos, flavors, instances)
            .expect("manifest validation succeeds");

        Self {
            temporary_directory,
            manifest,
            depot_store_dir,
            nvram_dir,
            pool_directory,
            bulk_pool_directory,
            storage: QemuImgStorage::new(),
        }
    }

    fn default_pool_xml(&self) -> String {
        format!(
            "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
            self.pool_directory.display()
        )
    }

    fn bulk_pool_xml(&self) -> String {
        format!(
            "<pool type='dir'><name>bulk-data</name><target><path>{}</path></target></pool>",
            self.bulk_pool_directory.display()
        )
    }
}

#[test]
fn test_plan_creates_new_domain_when_unregistered_in_hypervisor() {
    let fixture = PlannerTestFixture::new();
    let hypervisor = FakeHypervisor::new().with_pool_xml("default", fixture.default_pool_xml());

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let plan = planner
        .plan(&fixture.manifest)
        .expect("planning should succeed");

    assert_eq!(plan.actions.len(), 1);
    assert!(plan.dangling_snapshots.is_empty());

    match &plan.actions[0] {
        InstancePlanAction::Create(state) => {
            let desired = &state.desired;
            assert_eq!(desired.instance_name, "win11-gollum");
            assert_eq!(desired.target_pool, "default");
            assert_eq!(
                desired.overlay_path,
                fixture.pool_directory.join("win11-gollum.qcow2")
            );
            assert_eq!(
                desired.base_cache_path,
                fixture
                    .pool_directory
                    .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2")
            );
            assert_eq!(
                desired.golden_master_path,
                fixture
                    .depot_store_dir
                    .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2")
            );
            assert_eq!(
                desired.nvram_path,
                fixture.nvram_dir.join("win11-gollum_VARS.fd")
            );
            assert_eq!(
                desired.nvram_template_path,
                fixture.manifest.storage.nvram_template
            );
            assert!(desired.concrete_xml.contains("<name>win11-gollum</name>"));
            assert!(
                desired
                    .concrete_xml
                    .contains("<uuid>e5a7d620-8931-4bf6-98ec-7e44a30e8c45</uuid>")
            );
            assert!(
                desired.concrete_xml.contains(
                    &fixture
                        .pool_directory
                        .join("win11-gollum.qcow2")
                        .to_string_lossy()
                        .to_string()
                )
            );
        }
        other_action => {
            unreachable!("expected Create action, but got: {:?}", other_action);
        }
    }
}

#[test]
fn test_plan_emits_noop_when_live_state_matches_declared_state() {
    let fixture = PlannerTestFixture::new();
    let hypervisor = FakeHypervisor::new().with_pool_xml("default", fixture.default_pool_xml());

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let initial_plan = planner.plan(&fixture.manifest).expect("initial plan");
    let expected_concrete_xml = match &initial_plan.actions[0] {
        InstancePlanAction::Create(state) => state.desired.concrete_xml.clone(),
        _ => unreachable!(),
    };

    let domain_info = DomainInfo {
        name: "win11-gollum".to_string(),
        state: DomainState::Shutoff,
        vcpu_count: Some(16),
        memory_kib: Some(16777216),
        autostart: true,
    };

    let base_cache_path = fixture
        .pool_directory
        .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2");
    let overlay_path = fixture.pool_directory.join("win11-gollum.qcow2");
    fixture
        .storage
        .create_empty_disk(&base_cache_path, 20 * 1024 * 1024)
        .expect("create base");
    fixture
        .storage
        .create_cow_overlay(&base_cache_path, &overlay_path)
        .expect("create overlay");

    let block_devices = vec![BlockDeviceInfo {
        target_device: "sda".to_string(),
        source_file: Some(overlay_path),
        device_type: "disk".to_string(),
    }];

    let hypervisor = hypervisor
        .with_domain(domain_info, expected_concrete_xml)
        .with_block_devices("win11-gollum", block_devices);

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let plan = planner
        .plan(&fixture.manifest)
        .expect("planning should succeed");

    assert_eq!(plan.actions.len(), 1);
    assert_eq!(
        plan.actions[0],
        InstancePlanAction::NoOp(onehost::lifecycle::ConvergedState {
            instance_name: "win11-gollum".to_string()
        })
    );
    assert!(plan.dangling_snapshots.is_empty());
}

#[test]
fn test_plan_emits_update_domain_xml_when_xml_drift_detected() {
    let fixture = PlannerTestFixture::new();
    let hypervisor = FakeHypervisor::new().with_pool_xml("default", fixture.default_pool_xml());

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let initial_plan = planner.plan(&fixture.manifest).expect("initial plan");
    let expected_concrete_xml = match &initial_plan.actions[0] {
        InstancePlanAction::Create(state) => state.desired.concrete_xml.clone(),
        _ => unreachable!(),
    };

    let drifted_live_xml = expected_concrete_xml.replace("16777216", "33554432");

    let domain_info = DomainInfo {
        name: "win11-gollum".to_string(),
        state: DomainState::Shutoff,
        vcpu_count: Some(16),
        memory_kib: Some(16777216),
        autostart: true,
    };

    let base_cache_path = fixture
        .pool_directory
        .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2");
    let overlay_path = fixture.pool_directory.join("win11-gollum.qcow2");
    fixture
        .storage
        .create_empty_disk(&base_cache_path, 20 * 1024 * 1024)
        .expect("create base");
    fixture
        .storage
        .create_cow_overlay(&base_cache_path, &overlay_path)
        .expect("create overlay");

    let block_devices = vec![BlockDeviceInfo {
        target_device: "sda".to_string(),
        source_file: Some(overlay_path),
        device_type: "disk".to_string(),
    }];

    let hypervisor = hypervisor
        .with_domain(domain_info, drifted_live_xml)
        .with_block_devices("win11-gollum", block_devices);

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let plan = planner
        .plan(&fixture.manifest)
        .expect("planning should succeed");

    assert_eq!(plan.actions.len(), 1);
    match &plan.actions[0] {
        InstancePlanAction::UpdateDomainXml(state) => {
            assert_eq!(state.instance_name, "win11-gollum");
            assert!(
                state
                    .concrete_xml
                    .contains("<memory unit=\"KiB\">16777216</memory>")
            );
            assert!(state.diff_summary.contains("Value mismatch"));
        }
        other_action => {
            unreachable!("expected UpdateDomainXml action, but got: {other_action:?}");
        }
    }
}

#[test]
fn test_plan_emits_recreate_when_base_image_revision_changes() {
    let fixture = PlannerTestFixture::new();
    let hypervisor = FakeHypervisor::new().with_pool_xml("default", fixture.default_pool_xml());

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let initial_plan = planner.plan(&fixture.manifest).expect("initial plan");
    let expected_concrete_xml = match &initial_plan.actions[0] {
        InstancePlanAction::Create(state) => state.desired.concrete_xml.clone(),
        _ => unreachable!(),
    };

    let domain_info = DomainInfo {
        name: "win11-gollum".to_string(),
        state: DomainState::Shutoff,
        vcpu_count: Some(16),
        memory_kib: Some(16777216),
        autostart: true,
    };

    let old_base_path = fixture
        .pool_directory
        .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r0.qcow2");
    let overlay_path = fixture.pool_directory.join("win11-gollum.qcow2");
    fixture
        .storage
        .create_empty_disk(&old_base_path, 20 * 1024 * 1024)
        .expect("create old base");
    fixture
        .storage
        .create_cow_overlay(&old_base_path, &overlay_path)
        .expect("create overlay");

    let block_devices = vec![BlockDeviceInfo {
        target_device: "sda".to_string(),
        source_file: Some(overlay_path),
        device_type: "disk".to_string(),
    }];

    let hypervisor = hypervisor
        .with_domain(domain_info, expected_concrete_xml)
        .with_block_devices("win11-gollum", block_devices);

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let plan = planner
        .plan(&fixture.manifest)
        .expect("planning should succeed");

    assert_eq!(plan.actions.len(), 1);
    match &plan.actions[0] {
        InstancePlanAction::Recreate(state) => {
            assert_eq!(state.desired.instance_name, "win11-gollum");
            assert_eq!(state.desired.target_pool, "default");
            assert!(
                state.reason.contains(
                    "ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2"
                )
            );
            assert!(state.reason.contains("forces replacement"));
        }
        other_action => {
            unreachable!("expected Recreate action, but got: {other_action:?}");
        }
    }
}

#[test]
fn test_plan_emits_recreate_when_base_image_release_tuple_changes() {
    let fixture = PlannerTestFixture::new();
    let mut manifest = fixture.manifest.clone();
    manifest.isos.push(
        "ce863cb6-6967-4632-a567-eb965a6f2ea3/enterprise/en-us/r1"
            .parse()
            .expect("enterprise iso tag"),
    );
    if let Some(instance) = manifest.instances.get_mut("win11-gollum") {
        instance.image = "ce863cb6-6967-4632-a567-eb965a6f2ea3/enterprise/en-us/looking-glass/r1"
            .parse()
            .expect("image tag parsing");
    }

    let hypervisor = FakeHypervisor::new().with_pool_xml("default", fixture.default_pool_xml());

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let initial_plan = planner.plan(&manifest).expect("initial plan");
    let expected_concrete_xml = match &initial_plan.actions[0] {
        InstancePlanAction::Create(state) => state.desired.concrete_xml.clone(),
        _ => unreachable!(),
    };

    let domain_info = DomainInfo {
        name: "win11-gollum".to_string(),
        state: DomainState::Shutoff,
        vcpu_count: Some(16),
        memory_kib: Some(16777216),
        autostart: true,
    };

    let old_pro_base_path = fixture
        .pool_directory
        .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2");
    let overlay_path = fixture.pool_directory.join("win11-gollum.qcow2");
    fixture
        .storage
        .create_empty_disk(&old_pro_base_path, 20 * 1024 * 1024)
        .expect("create old pro base");
    fixture
        .storage
        .create_cow_overlay(&old_pro_base_path, &overlay_path)
        .expect("create overlay");

    let block_devices = vec![BlockDeviceInfo {
        target_device: "sda".to_string(),
        source_file: Some(overlay_path),
        device_type: "disk".to_string(),
    }];

    let hypervisor = hypervisor
        .with_domain(domain_info, expected_concrete_xml)
        .with_block_devices("win11-gollum", block_devices);

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let plan = planner.plan(&manifest).expect("planning should succeed");

    assert_eq!(plan.actions.len(), 1);
    match &plan.actions[0] {
        InstancePlanAction::Recreate(state) => {
            assert_eq!(state.desired.instance_name, "win11-gollum");
            assert_eq!(state.desired.target_pool, "default");
            assert!(
                state.reason.contains("enterprise"),
                "reason did not mention expected new base image: {}",
                state.reason
            );
        }
        other_action => {
            unreachable!("expected Recreate action, but got: {other_action:?}");
        }
    }
}

#[test]
fn test_plan_emits_relocate_storage_pool_when_pool_differs_with_unchanged_hash() {
    let fixture = PlannerTestFixture::new();
    let mut manifest = fixture.manifest.clone();
    if let Some(instance) = manifest.instances.get_mut("win11-gollum") {
        instance.pool = "bulk-data".to_string();
    }

    let hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", fixture.default_pool_xml())
        .with_pool_xml("bulk-data", fixture.bulk_pool_xml());

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let initial_plan = planner.plan(&manifest).expect("initial plan");
    let expected_concrete_xml = match &initial_plan.actions[0] {
        InstancePlanAction::Create(state) => state.desired.concrete_xml.clone(),
        _ => unreachable!(),
    };

    let domain_info = DomainInfo {
        name: "win11-gollum".to_string(),
        state: DomainState::Shutoff,
        vcpu_count: Some(16),
        memory_kib: Some(16777216),
        autostart: false,
    };

    let base_cache_path = fixture
        .pool_directory
        .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2");
    let overlay_path = fixture.pool_directory.join("win11-gollum.qcow2");
    fixture
        .storage
        .create_empty_disk(&base_cache_path, 20 * 1024 * 1024)
        .expect("create base");
    fixture
        .storage
        .create_cow_overlay(&base_cache_path, &overlay_path)
        .expect("create overlay");

    let block_devices = vec![BlockDeviceInfo {
        target_device: "sda".to_string(),
        source_file: Some(overlay_path.clone()),
        device_type: "disk".to_string(),
    }];

    let hypervisor = hypervisor
        .with_domain(domain_info, expected_concrete_xml)
        .with_block_devices("win11-gollum", block_devices);

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let plan = planner.plan(&manifest).expect("planning should succeed");

    assert_eq!(plan.actions.len(), 1);
    match &plan.actions[0] {
        InstancePlanAction::RelocateStoragePool(state) => {
            assert_eq!(state.instance_name, "win11-gollum");
            assert_eq!(state.source_pool, "default");
            assert_eq!(state.target_pool, "bulk-data");
            assert_eq!(state.source_overlay_path, overlay_path);
            assert_eq!(
                state.target_overlay_path,
                fixture.bulk_pool_directory.join("win11-gollum.qcow2")
            );
            assert_eq!(
                state.target_base_cache_path,
                fixture
                    .bulk_pool_directory
                    .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2")
            );
            assert_eq!(
                state.golden_master_path,
                fixture
                    .depot_store_dir
                    .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2")
            );
        }
        other_action => {
            unreachable!("expected RelocateStoragePool action, but got: {other_action:?}");
        }
    }
}

#[test]
fn test_plan_detects_dangling_snapshot_from_interrupted_backup() {
    let fixture = PlannerTestFixture::new();
    let hypervisor = FakeHypervisor::new().with_pool_xml("default", fixture.default_pool_xml());

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let initial_plan = planner.plan(&fixture.manifest).expect("initial plan");
    let expected_concrete_xml = match &initial_plan.actions[0] {
        InstancePlanAction::Create(state) => state.desired.concrete_xml.clone(),
        _ => unreachable!(),
    };

    let domain_info = DomainInfo {
        name: "win11-gollum".to_string(),
        state: DomainState::Shutoff,
        vcpu_count: Some(16),
        memory_kib: Some(16777216),
        autostart: true,
    };

    let snap_path = fixture.pool_directory.join("win11-gollum.snap");
    let block_devices = vec![BlockDeviceInfo {
        target_device: "sda".to_string(),
        source_file: Some(snap_path.clone()),
        device_type: "disk".to_string(),
    }];

    let hypervisor = hypervisor
        .with_domain(domain_info, expected_concrete_xml)
        .with_block_devices("win11-gollum", block_devices);

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let plan = planner
        .plan(&fixture.manifest)
        .expect("planning should succeed");

    assert_eq!(plan.dangling_snapshots.len(), 1);
    assert_eq!(
        plan.dangling_snapshots[0],
        DanglingSnapshotAlert {
            instance_name: "win11-gollum".to_string(),
            target_device: "sda".to_string(),
            snapshot_path: snap_path.clone(),
        }
    );
    assert!(
        matches!(
            plan.actions.as_slice(),
            [InstancePlanAction::RecoverDanglingSnapshot(state)]
                if state.instance_name == "win11-gollum"
                    && state.snapshots.len() == 1
                    && state.snapshots[0].snapshot_path == snap_path
        ),
        "dangling snapshot must plan RecoverDanglingSnapshot, never Recreate or NoOp; got: {:?}",
        plan.actions
    );
}

#[test]
fn test_plan_dangling_snapshot_with_real_overlay_emits_recover_not_recreate() {
    let fixture = PlannerTestFixture::new();
    let hypervisor = FakeHypervisor::new().with_pool_xml("default", fixture.default_pool_xml());
    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let base_path = fixture
        .pool_directory
        .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2");
    let overlay_path = fixture.pool_directory.join("win11-gollum.qcow2");
    let snap_path = fixture.pool_directory.join("win11-gollum.sda.snap");
    fixture
        .storage
        .create_empty_disk(&base_path, 20 * 1024 * 1024)
        .expect("create base");
    fixture
        .storage
        .create_cow_overlay(&base_path, &overlay_path)
        .expect("create overlay");
    fixture
        .storage
        .create_cow_overlay(&overlay_path, &snap_path)
        .expect("create dangling snap");

    let initial_plan = planner.plan(&fixture.manifest).expect("initial plan");
    let snap_xml = match &initial_plan.actions[0] {
        InstancePlanAction::Create(state) => state.desired.concrete_xml.replace(
            &overlay_path.display().to_string(),
            &snap_path.display().to_string(),
        ),
        other => unreachable!("expected Create, got {other:?}"),
    };

    let live_hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", fixture.default_pool_xml())
        .with_domain(
            DomainInfo {
                name: "win11-gollum".to_string(),
                state: DomainState::Shutoff,
                vcpu_count: Some(16),
                memory_kib: Some(16777216),
                autostart: false,
            },
            snap_xml,
        );
    let live_planner = DomainLifecyclePlanner::new(&live_hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let plan = live_planner
        .plan(&fixture.manifest)
        .expect("plan with real dangling snap succeeds");

    assert!(
        matches!(
            plan.actions.as_slice(),
            [InstancePlanAction::RecoverDanglingSnapshot(state)]
                if state.instance_name == "win11-gollum"
                    && state.snapshots[0].snapshot_path == snap_path
                    && state.snapshots[0].backing_file == Some(overlay_path)
        ),
        "real dangling .snap backed by overlay must schedule RecoverDanglingSnapshot, never Recreate; got: {:?}",
        plan.actions
    );
}

#[test]
fn test_plan_returns_error_when_flavor_not_registered() {
    let fixture = PlannerTestFixture::new();
    let mut manifest = fixture.manifest.clone();
    if let Some(instance) = manifest.instances.get_mut("win11-gollum") {
        instance.image = "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/unregistered-flavor/r1"
            .parse()
            .expect("image tag parsing");
    }

    let hypervisor = FakeHypervisor::new().with_pool_xml("default", fixture.default_pool_xml());

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let plan_result = planner.plan(&manifest);

    assert!(plan_result.is_err());
    match plan_result.expect_err("is error") {
        LifecycleError::FlavorResolutionError {
            source:
                FlavorResolutionError::UnknownFlavor {
                    requested_flavor, ..
                },
        } => {
            assert_eq!(requested_flavor, "unregistered-flavor");
        }
        other_error => {
            unreachable!("expected FlavorResolutionError, but got: {other_error:?}");
        }
    }
}

#[test]
fn test_plan_propagates_hypervisor_pool_resolution_error() {
    let fixture = PlannerTestFixture::new();
    let hypervisor = FakeHypervisor::new();

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let plan_result = planner.plan(&fixture.manifest);

    assert!(plan_result.is_err());
    match plan_result.expect_err("is error") {
        LifecycleError::HypervisorError { .. } => {}
        other_error => {
            unreachable!("expected HypervisorError, but got: {other_error:?}");
        }
    }
}

#[test]
fn test_plan_propagates_domain_synthesis_error_on_invalid_template() {
    let fixture = PlannerTestFixture::new();
    let hypervisor = FakeHypervisor::new().with_pool_xml("default", fixture.default_pool_xml());

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok("<invalid>Not a domain template</invalid>".to_string()));

    let plan_result = planner.plan(&fixture.manifest);

    assert!(plan_result.is_err());
    match plan_result.expect_err("is error") {
        LifecycleError::DomainSynthesisError { .. } => {}
        other_error => {
            unreachable!("expected DomainSynthesisError, but got: {other_error:?}");
        }
    }
}

#[test]
fn test_plan_iso_revision_bump_does_not_force_stage2_rebuild_until_image_revision_bumps() {
    let fixture = PlannerTestFixture::new();
    let hypervisor = FakeHypervisor::new().with_pool_xml("default", fixture.default_pool_xml());

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let r1_master_path = fixture
        .depot_store_dir
        .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2");
    let r1_pool_base = fixture
        .pool_directory
        .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2");
    let overlay_path = fixture.pool_directory.join("win11-gollum.qcow2");
    fixture
        .storage
        .create_empty_disk(&r1_master_path, 20 * 1024 * 1024)
        .expect("create r1 master");
    fixture
        .storage
        .create_empty_disk(&r1_pool_base, 20 * 1024 * 1024)
        .expect("create r1 pool base");
    fixture
        .storage
        .create_cow_overlay(&r1_pool_base, &overlay_path)
        .expect("create overlay");

    let initial_plan = planner.plan(&fixture.manifest).expect("initial plan");
    let expected_concrete_xml = match &initial_plan.actions[0] {
        InstancePlanAction::Create(state) => state.desired.concrete_xml.clone(),
        other => unreachable!("expected Create, got {other:?}"),
    };

    let live_hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", fixture.default_pool_xml())
        .with_domain(
            DomainInfo {
                name: "win11-gollum".to_string(),
                state: DomainState::Shutoff,
                vcpu_count: Some(16),
                memory_kib: Some(16777216),
                autostart: false,
            },
            expected_concrete_xml,
        )
        .with_block_devices(
            "win11-gollum",
            vec![BlockDeviceInfo {
                target_device: "sda".to_string(),
                source_file: Some(overlay_path),
                device_type: "disk".to_string(),
            }],
        );

    let live_planner = DomainLifecyclePlanner::new(&live_hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    // 1. Bump Stage 1 ISO revision r1 -> r2 while keeping Stage 2 image revision at r1:
    //    No prerequisite rebuild and NoOp for existing VM.
    let mut iso_bumped_manifest = fixture.manifest.clone();
    iso_bumped_manifest.isos = vec![
        "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/r2"
            .parse()
            .expect("iso r2"),
    ];
    let iso_bumped_plan = live_planner
        .plan(&iso_bumped_manifest)
        .expect("plan after iso revision bump");
    assert!(iso_bumped_plan.prerequisite_image_builds.is_empty());
    assert!(matches!(
        iso_bumped_plan.actions.as_slice(),
        [InstancePlanAction::NoOp(_)]
    ));

    // 2. Bump Stage 2 image revision r1 -> r2:
    //    Schedules prerequisite build for -r2.qcow2 using declared -r2.iso + Recreate.
    let mut image_bumped_manifest = iso_bumped_manifest;
    if let Some(instance) = image_bumped_manifest.instances.get_mut("win11-gollum") {
        instance.image = "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/looking-glass/r2"
            .parse()
            .expect("image r2");
    }
    let image_bumped_plan = live_planner
        .plan(&image_bumped_manifest)
        .expect("plan after image revision bump");
    assert_eq!(image_bumped_plan.prerequisite_image_builds.len(), 1);
    assert_eq!(
        image_bumped_plan.prerequisite_image_builds[0].depot_iso_path,
        fixture
            .manifest
            .storage
            .depot_iso_dir
            .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-r2.iso")
    );
    assert_eq!(
        image_bumped_plan.prerequisite_image_builds[0].golden_master_path,
        fixture
            .depot_store_dir
            .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r2.qcow2")
    );
    assert!(matches!(
        image_bumped_plan.actions.as_slice(),
        [InstancePlanAction::Recreate(_)]
    ));
}

#[test]
fn test_plan_missing_primary_overlay_schedules_recreate_not_noop() {
    let fixture = PlannerTestFixture::new();
    let hypervisor = FakeHypervisor::new().with_pool_xml("default", fixture.default_pool_xml());
    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));

    let initial_plan = planner.plan(&fixture.manifest).expect("initial plan");
    let expected_concrete_xml = match &initial_plan.actions[0] {
        InstancePlanAction::Create(state) => state.desired.concrete_xml.clone(),
        other => unreachable!("expected Create, got {other:?}"),
    };

    let missing_overlay_path = fixture.pool_directory.join("win11-gollum.qcow2");
    assert!(!missing_overlay_path.exists());

    let live_hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", fixture.default_pool_xml())
        .with_domain(
            DomainInfo {
                name: "win11-gollum".to_string(),
                state: DomainState::Shutoff,
                vcpu_count: Some(16),
                memory_kib: Some(16777216),
                autostart: false,
            },
            expected_concrete_xml,
        )
        .with_block_devices(
            "win11-gollum",
            vec![BlockDeviceInfo {
                target_device: "sda".to_string(),
                source_file: Some(missing_overlay_path),
                device_type: "disk".to_string(),
            }],
        );

    let live_planner = DomainLifecyclePlanner::new(&live_hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));
    let plan = live_planner
        .plan(&fixture.manifest)
        .expect("planning with missing overlay succeeds");

    assert!(
        matches!(
            plan.actions.as_slice(),
            [InstancePlanAction::Recreate(state)] if state.desired.instance_name == "win11-gollum"
        ),
        "missing primary overlay file must schedule Recreate, not NoOp"
    );
}

#[test]
fn test_plan_filter_for_instance_filters_dangling_snapshots() {
    let plan = onehost::lifecycle::planner::OnehostPlan {
        prerequisite_image_builds: Vec::new(),
        actions: Vec::new(),
        dangling_snapshots: vec![
            DanglingSnapshotAlert {
                instance_name: "win11-gollum".to_string(),
                target_device: "vda".to_string(),
                snapshot_path: PathBuf::from("/var/lib/onehost/images/win11-gollum.vda.snap"),
            },
            DanglingSnapshotAlert {
                instance_name: "win11-beruthiel".to_string(),
                target_device: "vda".to_string(),
                snapshot_path: PathBuf::from("/var/lib/onehost/images/win11-beruthiel.vda.snap"),
            },
        ],
    };

    let filtered = plan.filter_for_instance("win11-gollum");
    assert_eq!(filtered.dangling_snapshots.len(), 1);
    assert_eq!(filtered.dangling_snapshots[0].instance_name, "win11-gollum");
}

#[test]
fn test_plan_rejects_unmanaged_domain_name_collision_and_missing_os_disk_metadata() {
    let fixture = PlannerTestFixture::new();

    // 1. Unmanaged domain colliding with declared instance name
    let hv_unmanaged = FakeHypervisor::new()
        .with_pool_xml("default", fixture.default_pool_xml())
        .with_domain(
            DomainInfo {
                name: "win11-gollum".to_string(),
                state: DomainState::Shutoff,
                vcpu_count: Some(4),
                memory_kib: Some(4_194_304),
                autostart: false,
            },
            "<domain type='kvm'><name>win11-gollum</name></domain>",
        );
    let planner_unmanaged = DomainLifecyclePlanner::new(&hv_unmanaged, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));
    let unmanaged_err = planner_unmanaged
        .plan(&fixture.manifest)
        .expect_err("plan must reject colliding unmanaged domain");
    assert!(matches!(
        unmanaged_err,
        LifecycleError::UnmanagedDomainConflict { ref instance_name }
            if instance_name == "win11-gollum"
    ));

    // 2. Managed domain missing os-disk attribute
    let hv_missing_os = FakeHypervisor::new()
        .with_pool_xml("default", fixture.default_pool_xml())
        .with_domain(
            DomainInfo {
                name: "win11-gollum".to_string(),
                state: DomainState::Shutoff,
                vcpu_count: Some(4),
                memory_kib: Some(4_194_304),
                autostart: false,
            },
            "<domain type='kvm'><name>win11-gollum</name><metadata><onehost:instance xmlns:onehost='https://middle-earth.internal/onehost'/></metadata></domain>",
        );
    let planner_missing_os = DomainLifecyclePlanner::new(&hv_missing_os, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));
    let missing_os_err = planner_missing_os
        .plan(&fixture.manifest)
        .expect_err("plan must reject managed domain missing os-disk attribute");
    assert!(matches!(
        missing_os_err,
        LifecycleError::MissingOsDiskMetadata { ref instance_name }
            if instance_name == "win11-gollum"
    ));
}

#[test]
fn test_plan_detached_os_disk_inspects_target_overlay_for_reattach_or_recreate() {
    let fixture = PlannerTestFixture::new();
    let detached_xml = "<domain type='kvm'>\
        <name>win11-gollum</name>\
        <uuid>e5a7d620-8931-4bf6-98ec-7e44a30e8c45</uuid>\
        <metadata><onehost:instance xmlns:onehost='https://middle-earth.internal/onehost' os-disk='sda'/></metadata>\
        <devices/>\
      </domain>";
    let domain_info = DomainInfo {
        name: "win11-gollum".to_string(),
        state: DomainState::Shutoff,
        vcpu_count: Some(16),
        memory_kib: Some(16_777_216),
        autostart: false,
    };

    let overlay_path = fixture.pool_directory.join("win11-gollum.qcow2");
    let matching_base = fixture
        .pool_directory
        .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2");
    let wrong_base = fixture
        .pool_directory
        .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r0.qcow2");

    // 1. Detached OS disk + missing overlay file on disk -> Recreate
    let hv = FakeHypervisor::new()
        .with_pool_xml("default", fixture.default_pool_xml())
        .with_domain(domain_info.clone(), detached_xml);
    let planner = DomainLifecyclePlanner::new(&hv, &fixture.storage)
        .with_template_resolver(|_| Ok(SAMPLE_TEMPLATE_XML.to_string()));
    let missing_plan = planner
        .plan(&fixture.manifest)
        .expect("plan detached with missing overlay");
    assert!(
        matches!(
            missing_plan.actions.as_slice(),
            [InstancePlanAction::Recreate(state)] if state.reason.contains("detached")
        ),
        "detached disk with missing overlay must Recreate, got: {:?}",
        missing_plan.actions
    );

    // 2. Detached OS disk + existing overlay backed by wrong base -> Recreate
    fixture
        .storage
        .create_empty_disk(&wrong_base, 20 * 1024 * 1024)
        .expect("create wrong base");
    fixture
        .storage
        .create_cow_overlay(&wrong_base, &overlay_path)
        .expect("create wrong-base overlay");
    let wrong_base_plan = planner
        .plan(&fixture.manifest)
        .expect("plan detached with wrong base overlay");
    assert!(
        matches!(
            wrong_base_plan.actions.as_slice(),
            [InstancePlanAction::Recreate(state)] if state.reason.contains("detached")
        ),
        "detached disk with wrong base overlay must Recreate, got: {:?}",
        wrong_base_plan.actions
    );

    // 3. Detached OS disk + intact overlay matching declared base -> UpdateDomainXml (safe re-attach)
    fixture
        .storage
        .delete_image(&overlay_path)
        .expect("remove wrong overlay");
    fixture
        .storage
        .create_empty_disk(&matching_base, 20 * 1024 * 1024)
        .expect("create matching base");
    fixture
        .storage
        .create_cow_overlay(&matching_base, &overlay_path)
        .expect("create matching overlay");
    let intact_plan = planner
        .plan(&fixture.manifest)
        .expect("plan detached with intact matching overlay");
    assert!(
        matches!(
            intact_plan.actions.as_slice(),
            [InstancePlanAction::UpdateDomainXml(state)] if state.instance_name == "win11-gollum"
        ),
        "detached disk with intact matching overlay must UpdateDomainXml to re-attach safely, got: {:?}",
        intact_plan.actions
    );
}
