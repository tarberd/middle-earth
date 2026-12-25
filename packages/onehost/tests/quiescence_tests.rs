use std::collections::HashMap;
use std::path::PathBuf;

use onehost::config::model::{
    FlavorConfiguration, InstanceConfiguration, OnehostManifest, StorageDirectoriesConfiguration,
};
use onehost::hypervisor::traits::{DomainInfo, DomainState, Hypervisor};
use onehost::lifecycle::LifecycleError;
use onehost::lifecycle::applier::DomainLifecycleApplier;
use onehost::lifecycle::planner::{DomainLifecyclePlanner, InstancePlanAction, OnehostPlan};
use onehost::lifecycle::state::{AbsentState, DesiredInstance};
use onehost::storage::QemuImgStorage;
use onehost_test_support::FakeHypervisor;

const TEMPLATE_XML: &str = r#"<domain type='kvm'>
  <name>TEMPLATE</name>
  <uuid>00000000-0000-0000-0000-000000000000</uuid>
  <metadata>
    <onehost:instance xmlns:onehost='https://middle-earth.internal/onehost' os-disk='sda'/>
  </metadata>
  <memory unit='KiB'>8388608</memory>
  <vcpu placement='static'>4</vcpu>
  <os>
    <type arch='x86_64' machine='pc-q35-8.2'>hvm</type>
    <nvram>/placeholder/nvram.fd</nvram>
  </os>
  <devices>
    <disk type='file' device='disk'>
      <target dev='sda' bus='sata'/>
    </disk>
  </devices>
</domain>"#;

const MANAGED_DOMAIN_XML: &str = r#"<domain type='kvm'>
  <name>orphan-win11</name>
  <uuid>11111111-1111-1111-1111-111111111111</uuid>
  <metadata>
    <onehost:instance xmlns:onehost="https://middle-earth.internal/onehost"/>
  </metadata>
</domain>"#;

const UNMANAGED_DOMAIN_XML: &str = r#"<domain type='kvm'>
  <name>manual-linux</name>
  <uuid>22222222-2222-2222-2222-222222222222</uuid>
</domain>"#;

struct QuiescenceFixture {
    temporary_directory: tempfile::TempDir,
    manifest: OnehostManifest,
    pool_directory: PathBuf,
    depot_store_dir: PathBuf,
    nvram_dir: PathBuf,
    storage: QemuImgStorage,
}

impl QuiescenceFixture {
    fn new() -> Self {
        let temp_dir = tempfile::tempdir().expect("create tempdir");
        let base = temp_dir.path();

        let depot_store_dir = base.join("depot-store");
        let depot_iso_dir = base.join("depot-iso");
        let depot_backup_dir = base.join("depot-backup");
        let nvram_dir = base.join("nvram");
        let nvram_template = base.join("OVMF_VARS.fd");
        let ovmf_code = base.join("OVMF_CODE.fd");
        let pool_directory = base.join("pool-default");

        std::fs::create_dir_all(&depot_store_dir).expect("create depot store");
        std::fs::create_dir_all(&depot_iso_dir).expect("create depot iso");
        std::fs::create_dir_all(&depot_backup_dir).expect("create depot backup");
        std::fs::create_dir_all(&nvram_dir).expect("create nvram dir");
        std::fs::create_dir_all(&pool_directory).expect("create pool dir");
        std::fs::write(&nvram_template, b"NVRAM_TEMPLATE").expect("write nvram template");
        std::fs::write(&ovmf_code, b"OVMF_CODE").expect("write ovmf code");

        let oemdrv_path = base.join("oemdrv.iso");
        std::fs::write(&oemdrv_path, b"oemdrv").expect("write oemdrv");

        let storage = QemuImgStorage::new();

        let golden_master_path = depot_store_dir
            .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2");
        storage
            .create_empty_disk(&golden_master_path, 20 * 1024 * 1024)
            .expect("create golden master");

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
        let flavors = HashMap::from([(
            "looking-glass".to_string(),
            FlavorConfiguration::new_simple(oemdrv_path),
        )]);
        let instances = HashMap::from([(
            "win11-gollum".to_string(),
            InstanceConfiguration::new(
                "e5a7d620-8931-4bf6-98ec-7e44a30e8c45"
                    .parse()
                    .expect("valid uuid"),
                PathBuf::from("/nix/store/template.xml"),
                "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/looking-glass/r1"
                    .parse()
                    .expect("valid tag"),
                "default",
            ),
        )]);
        let manifest = OnehostManifest::new("1.0", storage_config, isos, flavors, instances)
            .expect("valid manifest");

        Self {
            temporary_directory: temp_dir,
            manifest,
            pool_directory,
            depot_store_dir,
            nvram_dir,
            storage,
        }
    }

    fn pool_xml(&self) -> String {
        assert!(self.temporary_directory.path().exists());
        format!(
            "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
            self.pool_directory.display()
        )
    }
}

#[test]
fn test_hypervisor_list_domains_enumerates_defined_domains() {
    let hypervisor = FakeHypervisor::new()
        .with_domain(
            DomainInfo {
                name: "win11-gollum".to_string(),
                state: DomainState::Shutoff,
                vcpu_count: Some(8),
                memory_kib: Some(8_388_608),
                autostart: false,
            },
            MANAGED_DOMAIN_XML,
        )
        .with_domain(
            DomainInfo {
                name: "manual-linux".to_string(),
                state: DomainState::Running,
                vcpu_count: Some(4),
                memory_kib: Some(4_194_304),
                autostart: false,
            },
            UNMANAGED_DOMAIN_XML,
        );

    let domains = hypervisor.list_domains().expect("list domains");
    assert_eq!(
        domains,
        vec!["manual-linux".to_string(), "win11-gollum".to_string()]
    );
}

#[test]
fn test_plan_allows_active_declared_instance_while_apply_halts() {
    let fixture = QuiescenceFixture::new();

    let active_states = [DomainState::Running, DomainState::Paused];
    let apply_errors: Vec<LifecycleError> = active_states
        .into_iter()
        .map(|state| {
            let hypervisor = FakeHypervisor::new()
                .with_pool_xml("default", fixture.pool_xml())
                .with_domain(
                    DomainInfo {
                        name: "win11-gollum".to_string(),
                        state,
                        vcpu_count: Some(4),
                        memory_kib: Some(8_388_608),
                        autostart: false,
                    },
                    "<domain type='kvm'><name>win11-gollum</name><metadata><onehost:instance xmlns:onehost='https://middle-earth.internal/onehost' os-disk='sda'/></metadata></domain>",
                );
            let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
                .with_template_resolver(|_| Ok(TEMPLATE_XML.to_string()));
            let plan = planner
                .plan(&fixture.manifest)
                .expect("read-only plan must succeed even when declared instance is active");

            let applier = DomainLifecycleApplier::new(&hypervisor, &fixture.storage);
            applier
                .apply_with_manifest(&plan, &fixture.manifest)
                .expect_err("apply must fail when declared instance is active")
        })
        .collect();

    assert!(apply_errors.iter().all(|error| matches!(
        error,
        LifecycleError::HypervisorNotQuiescent { active_domains }
            if active_domains == &vec!["win11-gollum".to_string()]
    )));
}

#[test]
fn test_plan_allows_active_unlisted_managed_domain_while_apply_halts() {
    let fixture = QuiescenceFixture::new();

    let hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", fixture.pool_xml())
        .with_domain(
            DomainInfo {
                name: "orphan-win11".to_string(),
                state: DomainState::Paused,
                vcpu_count: Some(4),
                memory_kib: Some(8_388_608),
                autostart: false,
            },
            MANAGED_DOMAIN_XML,
        );

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(TEMPLATE_XML.to_string()));

    let plan = planner
        .plan(&fixture.manifest)
        .expect("read-only plan must succeed even when an unlisted managed domain is active");

    let applier = DomainLifecycleApplier::new(&hypervisor, &fixture.storage);
    let error = applier
        .apply_with_manifest(&plan, &fixture.manifest)
        .expect_err("apply must halt when an unlisted onehost-tagged domain is active");

    assert!(matches!(
        error,
        LifecycleError::HypervisorNotQuiescent { active_domains }
            if active_domains == vec!["orphan-win11".to_string()]
    ));
}

#[test]
fn test_running_unmanaged_domain_does_not_block_plan_or_apply() {
    let fixture = QuiescenceFixture::new();

    let hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", fixture.pool_xml())
        .with_domain(
            DomainInfo {
                name: "manual-linux".to_string(),
                state: DomainState::Running,
                vcpu_count: Some(2),
                memory_kib: Some(2_097_152),
                autostart: false,
            },
            UNMANAGED_DOMAIN_XML,
        );

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage)
        .with_template_resolver(|_| Ok(TEMPLATE_XML.to_string()));
    let plan = planner
        .plan(&fixture.manifest)
        .expect("unmanaged running domain must not block planning");
    assert_eq!(plan.actions.len(), 1);

    let applier = DomainLifecycleApplier::new(&hypervisor, &fixture.storage);
    applier
        .apply(&plan)
        .expect("unmanaged running domain must not block apply");

    assert!(hypervisor.snapshot().domains.contains_key("win11-gollum"));
}

#[test]
fn test_apply_halts_without_mutations_when_managed_domain_is_running() {
    let fixture = QuiescenceFixture::new();

    let hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", fixture.pool_xml())
        .with_domain(
            DomainInfo {
                name: "orphan-win11".to_string(),
                state: DomainState::Running,
                vcpu_count: Some(4),
                memory_kib: Some(8_388_608),
                autostart: false,
            },
            MANAGED_DOMAIN_XML,
        );

    let overlay_path = fixture.pool_directory.join("win11-gollum.qcow2");
    let base_cache_path = fixture
        .pool_directory
        .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2");
    let golden_master_path = fixture
        .depot_store_dir
        .join("ce863cb6-6967-4632-a567-eb965a6f2ea3-pro-en-us-looking-glass-r1.qcow2");
    let nvram_path = fixture.nvram_dir.join("win11-gollum_VARS.fd");

    let plan = OnehostPlan {
        prerequisite_image_builds: Vec::new(),
        actions: vec![InstancePlanAction::Create(AbsentState {
            desired: DesiredInstance {
                instance_name: "win11-gollum".to_string(),
                concrete_xml: "<domain type='kvm'><name>win11-gollum</name></domain>".to_string(),
                target_pool: "default".to_string(),
                overlay_path: overlay_path.clone(),
                base_cache_path: base_cache_path.clone(),
                golden_master_path,
                nvram_path: nvram_path.clone(),
                nvram_template_path: fixture.manifest.storage.nvram_template.clone(),
            },
        })],
        dangling_snapshots: Vec::new(),
    };

    let applier = DomainLifecycleApplier::new(&hypervisor, &fixture.storage);
    let error = applier
        .apply(&plan)
        .expect_err("apply must halt when any managed domain is active");

    assert!(matches!(
        error,
        LifecycleError::HypervisorNotQuiescent { active_domains }
            if active_domains == vec!["orphan-win11".to_string()]
    ));
    assert!(!overlay_path.exists());
    assert!(!base_cache_path.exists());
    assert!(!nvram_path.exists());
    assert!(!hypervisor.snapshot().domains.contains_key("win11-gollum"));
}
