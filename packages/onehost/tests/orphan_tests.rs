use std::collections::HashMap;
use std::path::PathBuf;

use onehost::cli::{self, Cli, Commands, DomainManagementKind, InstanceStatusReport, StatusArgs};
use onehost::config::model::{
    FlavorConfiguration, InstanceConfiguration, OnehostManifest, StorageDirectoriesConfiguration,
};
use onehost::hypervisor::traits::{DomainInfo, DomainState, Hypervisor};
use onehost::lifecycle::applier::DomainLifecycleApplier;
use onehost::lifecycle::destroyer::{DestroyOptions, DomainLifecycleDestroyer};
use onehost::lifecycle::planner::{DomainLifecyclePlanner, InstancePlanAction};
use onehost::storage::QemuImgStorage;
use onehost::xdg::XdgBaseDirectories;
use onehost_test_support::FakeHypervisor;

const TEMPLATE_XML: &str = r#"<domain type='kvm' xmlns:onehost='https://middle-earth.internal/onehost'>
  <name>TEMPLATE</name>
  <uuid>00000000-0000-0000-0000-000000000000</uuid>
  <memory unit='KiB'>8388608</memory>
  <vcpu placement='static'>4</vcpu>
  <os>
    <type arch='x86_64' machine='pc-q35-8.2'>hvm</type>
    <nvram>/placeholder/nvram.fd</nvram>
  </os>
  <devices>
    <disk type='file' device='disk' onehost:role='os-disk'>
      <target dev='sda' bus='sata'/>
    </disk>
  </devices>
</domain>"#;

struct OrphanTestFixture {
    temporary_directory: tempfile::TempDir,
    manifest: OnehostManifest,
    manifest_path: PathBuf,
    pool_directory: PathBuf,
    nvram_directory: PathBuf,
    storage: QemuImgStorage,
}

impl OrphanTestFixture {
    fn new() -> Self {
        let temporary_directory = tempfile::tempdir().expect("create tempdir");
        let base = temporary_directory.path();

        let depot_store_dir = base.join("depot-store");
        let depot_iso_dir = base.join("depot-iso");
        let depot_backup_dir = base.join("depot-backup");
        let nvram_directory = base.join("nvram");
        let nvram_template = base.join("OVMF_VARS.fd");
        let ovmf_code = base.join("OVMF_CODE.fd");
        let pool_directory = base.join("pool-default");

        std::fs::create_dir_all(&depot_store_dir).expect("create depot store");
        std::fs::create_dir_all(&depot_iso_dir).expect("create depot iso");
        std::fs::create_dir_all(&depot_backup_dir).expect("create depot backup");
        std::fs::create_dir_all(&nvram_directory).expect("create nvram dir");
        std::fs::create_dir_all(&pool_directory).expect("create pool dir");
        std::fs::write(&nvram_template, b"NVRAM_TEMPLATE").expect("write nvram template");
        std::fs::write(&ovmf_code, b"OVMF_CODE").expect("write ovmf code");

        let template_xml_path = base.join("template.xml");
        std::fs::write(&template_xml_path, TEMPLATE_XML).expect("write template xml");

        let oemdrv_path = base.join("oemdrv.iso");
        std::fs::write(&oemdrv_path, b"oemdrv").expect("write oemdrv");

        let storage = QemuImgStorage::new();
        let content_hash = storage
            .compute_content_hash(&oemdrv_path, &HashMap::new())
            .expect("compute hash");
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
            nvram_directory.clone(),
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
                template_xml_path,
                "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/looking-glass/r1"
                    .parse()
                    .expect("valid tag"),
                "default",
            ),
        )]);
        let manifest = OnehostManifest::new("1.0", storage_config, isos, flavors, instances)
            .expect("valid manifest");
        let manifest_path = base.join("onehost.json");
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).expect("serialize manifest"),
        )
        .expect("write manifest");

        Self {
            temporary_directory,
            manifest,
            manifest_path,
            pool_directory,
            nvram_directory,
            storage,
        }
    }

    fn pool_xml(&self) -> String {
        format!(
            "<pool type='dir'><name>default</name><target><path>{}</path></target></pool>",
            self.pool_directory.display()
        )
    }

    fn xdg(&self) -> XdgBaseDirectories {
        let lock_path = self
            .temporary_directory
            .path()
            .join("run-lock")
            .join("onehost.lock")
            .to_string_lossy()
            .to_string();
        let home_dir = self
            .temporary_directory
            .path()
            .to_string_lossy()
            .to_string();
        XdgBaseDirectories::from_environment_lookup(move |key| match key {
            "ONEHOST_LOCK_PATH" => Some(lock_path.clone()),
            "HOME" => Some(home_dir.clone()),
            _ => None,
        })
    }
}

#[test]
fn test_plan_and_apply_discover_and_purge_orphan_domain_with_nvram_and_overlay() {
    let fixture = OrphanTestFixture::new();

    let orphan_overlay_path = fixture.pool_directory.join("win11-beruthiel.qcow2");
    let orphan_nvram_path = fixture.nvram_directory.join("win11-beruthiel_VARS.fd");
    fixture
        .storage
        .create_empty_disk(&orphan_overlay_path, 20 * 1024 * 1024)
        .expect("create orphan overlay");
    std::fs::write(&orphan_nvram_path, b"ORPHAN_NVRAM").expect("write orphan nvram");

    let orphan_xml = format!(
        r#"<domain type='kvm'>
  <name>win11-beruthiel</name>
  <uuid>b2c81f24-4b38-4c7f-a0c7-cae44c33b063</uuid>
  <metadata>
    <onehost:instance managed="true" xmlns:onehost="https://middle-earth.internal/onehost"/>
  </metadata>
  <os>
    <type arch='x86_64' machine='pc-q35-8.2'>hvm</type>
    <nvram>{}</nvram>
  </os>
  <devices>
    <disk type='file' device='disk'>
      <driver name='qemu' type='qcow2'/>
      <source file='{}'/>
      <target dev='sda' bus='sata'/>
    </disk>
  </devices>
</domain>"#,
        orphan_nvram_path.display(),
        orphan_overlay_path.display()
    );

    let unmanaged_xml = r#"<domain type='kvm'>
  <name>manual-linux</name>
  <uuid>11111111-1111-1111-1111-111111111111</uuid>
</domain>"#;

    let hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", fixture.pool_xml())
        .with_domain(
            DomainInfo {
                name: "win11-beruthiel".to_string(),
                state: DomainState::Shutoff,
                vcpu_count: Some(8),
                memory_kib: Some(8_388_608),
                autostart: false,
            },
            orphan_xml,
        )
        .with_domain(
            DomainInfo {
                name: "manual-linux".to_string(),
                state: DomainState::Running,
                vcpu_count: Some(2),
                memory_kib: Some(2_097_152),
                autostart: false,
            },
            unmanaged_xml,
        );

    let planner = DomainLifecyclePlanner::new(&hypervisor, &fixture.storage);
    let plan = planner.plan(&fixture.manifest).expect("plan succeeds");

    // Declared instance is scheduled for Create; orphan is scheduled for Delete; unmanaged is untouched
    let delete_action = plan.actions.iter().find(|action| {
        matches!(
            action,
            InstancePlanAction::Delete { instance_name, .. } if instance_name == "win11-beruthiel"
        )
    });
    assert!(
        matches!(
            delete_action,
            Some(InstancePlanAction::Delete {
                instance_name,
                target_pool,
                overlay_path,
            }) if instance_name == "win11-beruthiel"
                && target_pool.as_deref() == Some("default")
                && overlay_path.as_ref() == Some(&orphan_overlay_path)
        ),
        "expected orphan Delete action, got: {:?}",
        plan.actions
    );
    assert!(
        !plan
            .actions
            .iter()
            .any(|action| action.instance_name() == "manual-linux"),
        "unmanaged domain must never be scheduled for deletion"
    );

    // Apply purges orphan domain, NVRAM, and overlay disk while preserving unmanaged domain
    let applier = DomainLifecycleApplier::new(&hypervisor, &fixture.storage);
    applier.apply(&plan).expect("apply succeeds");

    assert!(hypervisor.domain_info("win11-beruthiel").is_err());
    assert!(!orphan_overlay_path.exists());
    assert!(!orphan_nvram_path.exists());
    assert!(hypervisor.domain_info("manual-linux").is_ok());
    assert!(hypervisor.domain_info("win11-gollum").is_ok());
}

#[test]
fn test_destroy_always_unlinks_overlay_disk_along_with_undefining_domain() {
    let fixture = OrphanTestFixture::new();
    let base_path = fixture.pool_directory.join("base.qcow2");
    let overlay_path = fixture.pool_directory.join("win11-gollum.qcow2");
    fixture
        .storage
        .create_empty_disk(&base_path, 20 * 1024 * 1024)
        .expect("create base");
    fixture
        .storage
        .create_cow_overlay(&base_path, &overlay_path)
        .expect("create overlay");

    let hypervisor = FakeHypervisor::new()
        .with_pool_xml("default", fixture.pool_xml())
        .with_domain(
            DomainInfo {
                name: "win11-gollum".to_string(),
                state: DomainState::Shutoff,
                vcpu_count: Some(4),
                memory_kib: Some(8_388_608),
                autostart: false,
            },
            "<domain type='kvm'><name>win11-gollum</name></domain>",
        );

    let destroyer = DomainLifecycleDestroyer::new(&hypervisor, &fixture.storage);
    destroyer
        .destroy(
            "win11-gollum",
            &fixture.manifest,
            &DestroyOptions::default(),
        )
        .expect("destroy succeeds");

    assert!(hypervisor.domain_info("win11-gollum").is_err());
    assert!(
        !overlay_path.exists(),
        "destroy must always unlink overlay disk"
    );
    assert!(
        base_path.exists(),
        "base image must remain intact after destroy"
    );
}

#[test]
fn test_status_displays_unmanaged_hypervisor_domains_informatively_without_error() {
    let fixture = OrphanTestFixture::new();

    let unmanaged_xml = r#"<domain type='kvm'>
  <name>manual-linux</name>
  <uuid>11111111-1111-1111-1111-111111111111</uuid>
</domain>"#;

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
            unmanaged_xml,
        );

    // JSON status report
    let json_cli = Cli {
        manifest: Some(fixture.manifest_path.clone()),
        json: true,
        command: Commands::Status(StatusArgs { instance: None }),
    };
    let mut json_output = Vec::new();
    let exit_code = cli::dispatch_with_xdg(
        json_cli,
        &hypervisor,
        &fixture.storage,
        &fixture.xdg(),
        &mut json_output,
    )
    .expect("status json succeeds");
    assert_eq!(exit_code, 0);

    let reports: Vec<InstanceStatusReport> =
        serde_json::from_slice(&json_output).expect("parse status json");
    assert_eq!(reports.len(), 2);

    let declared = reports
        .iter()
        .find(|report| report.instance_name == "win11-gollum")
        .expect("declared instance present");
    assert_eq!(declared.management, DomainManagementKind::Declared);

    let unmanaged = reports
        .iter()
        .find(|report| report.instance_name == "manual-linux")
        .expect("unmanaged domain present");
    assert_eq!(unmanaged.management, DomainManagementKind::Unmanaged);
    assert_eq!(unmanaged.domain_state.as_deref(), Some("running"));

    // Human-readable table output
    let table_cli = Cli {
        manifest: Some(fixture.manifest_path.clone()),
        json: false,
        command: Commands::Status(StatusArgs { instance: None }),
    };
    let mut table_output = Vec::new();
    let table_exit = cli::dispatch_with_xdg(
        table_cli,
        &hypervisor,
        &fixture.storage,
        &fixture.xdg(),
        &mut table_output,
    )
    .expect("status table succeeds");
    assert_eq!(table_exit, 0);

    let table_text = String::from_utf8(table_output).expect("valid utf8");
    assert!(table_text.contains("manual-linux"));
    assert!(table_text.contains("unmanaged"));
    assert!(table_text.contains("win11-gollum"));
}
