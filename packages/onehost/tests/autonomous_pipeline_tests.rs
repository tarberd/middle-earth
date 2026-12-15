use std::collections::HashMap;
use std::path::{Path, PathBuf};

use onehost::config::model::{
    FlavorConfiguration, InstanceConfiguration, OnehostManifest, StorageDirectoriesConfiguration,
};
use onehost::hypervisor::traits::Hypervisor;
use onehost::image::builder::ImageBuilder;
use onehost::image::iso_builder::BaseIsoBuilder;
use onehost::image::uup::UupPackageFetcher;
use onehost::lifecycle::applier::DomainLifecycleApplier;
use onehost::lifecycle::planner::{DomainLifecyclePlanner, InstancePlanAction};
use onehost::storage::QemuImgStorage;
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

struct CleanDepotWorkspace {
    temporary_directory: tempfile::TempDir,
    manifest: OnehostManifest,
    depot_store_dir: PathBuf,
    depot_iso_dir: PathBuf,
    pool_directory: PathBuf,
    bin_dir: PathBuf,
    en_content_hash: String,
    jp_content_hash: String,
    storage: QemuImgStorage,
}

impl CleanDepotWorkspace {
    fn new() -> Self {
        let temporary_directory = tempfile::tempdir().expect("create tempdir");
        let base = temporary_directory.path();

        let depot_store_dir = base.join("depot-store");
        let depot_iso_dir = base.join("depot-iso");
        let depot_backup_dir = base.join("depot-backup");
        let nvram_dir = base.join("nvram");
        let pool_directory = base.join("pool-default");
        let bin_dir = base.join("bin");
        let nvram_template = base.join("OVMF_VARS.fd");
        let ovmf_code = base.join("OVMF_CODE.fd");

        std::fs::create_dir_all(&depot_store_dir).expect("create depot store");
        std::fs::create_dir_all(&depot_iso_dir).expect("create depot iso");
        std::fs::create_dir_all(&depot_backup_dir).expect("create depot backup");
        std::fs::create_dir_all(&nvram_dir).expect("create nvram dir");
        std::fs::create_dir_all(&pool_directory).expect("create pool dir");
        std::fs::create_dir_all(&bin_dir).expect("create bin dir");
        std::fs::write(&nvram_template, b"OVMF_VARS").expect("write nvram template");
        std::fs::write(&ovmf_code, b"OVMF_CODE").expect("write ovmf code");

        let template_xml_path = base.join("template.xml");
        std::fs::write(&template_xml_path, TEMPLATE_XML).expect("write template xml");

        let oemdrv_en = base.join("oemdrv-en.iso");
        let oemdrv_jp = base.join("oemdrv-jp.iso");
        let virtio_iso = base.join("virtio-win.iso");
        std::fs::write(&oemdrv_en, b"OEMDRV_EN_PAYLOAD").expect("write oemdrv en");
        std::fs::write(&oemdrv_jp, b"OEMDRV_JP_PAYLOAD").expect("write oemdrv jp");
        std::fs::write(&virtio_iso, b"VIRTIO_WIN_PAYLOAD").expect("write virtio iso");

        let extra_isos = HashMap::from([("virtio".to_string(), virtio_iso)]);
        let storage = QemuImgStorage::new();
        let en_content_hash = storage
            .compute_content_hash(&oemdrv_en, &extra_isos)
            .expect("hash en");
        let jp_content_hash = storage
            .compute_content_hash(&oemdrv_jp, &extra_isos)
            .expect("hash jp");

        // Fake toolchain scripts for hermetic end-to-end build from clean depot
        write_executable_script(
            &bin_dir.join("fake-curl.sh"),
            r#"#!/bin/sh
OUT=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) OUT="$2"; shift 2 ;;
    *) shift ;;
  esac
done
printf 'https://example.invalid/pkg.esd\n  out=pkg.esd\n' > "$OUT"
exit 0
"#,
        );
        write_executable_script(
            &bin_dir.join("fake-aria2c.sh"),
            r#"#!/bin/sh
DEST="UUPs"
while [ $# -gt 0 ]; do
  case "$1" in
    -d) DEST="$2"; shift 2 ;;
    *) shift ;;
  esac
done
mkdir -p "$DEST"
echo aria2 > "$DEST/pkg.bin"
exit 0
"#,
        );
        write_executable_script(
            &bin_dir.join("fake-uup-converter.sh"),
            r#"#!/bin/sh
set -e
UUP_DIR="$2"
mkdir -p ISODIR/boot ISODIR/efi/microsoft/boot ISODIR/sources
printf 'BOOTWIM' > ISODIR/sources/boot.wim
cat "$UUP_DIR/pkg.bin" > ISODIR/sources/install.wim
cat <<'EOF' > uup-meta.env
ISO_LABEL=26100.1_X64_EN-US
ARCH=x64
EDITION_ID=Professional
EDITION_NAME=Windows 11 Professional
EOF
exit 0
"#,
        );
        write_executable_script(
            &bin_dir.join("fake-mkisofs.sh"),
            r#"#!/bin/sh
set -e
OUT=""
SRC=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) OUT="$2"; shift 2 ;;
    -b|-V|-iso-level|--hide) shift 2 ;;
    --*) shift ;;
    *) SRC="$1"; shift ;;
  esac
done
dd if=/dev/zero of="$OUT" bs=1 count=32769 2>/dev/null
printf 'CD001' >> "$OUT"
cat "$SRC/sources/install.wim" >> "$OUT"
exit 0
"#,
        );
        write_executable_script(
            &bin_dir.join("fake-swtpm.sh"),
            r#"#!/bin/sh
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
"#,
        );
        write_executable_script(&bin_dir.join("fake-qemu.sh"), "#!/bin/sh\nexit 0\n");

        let storage_config = StorageDirectoriesConfiguration::new(
            depot_store_dir.clone(),
            depot_iso_dir.clone(),
            depot_backup_dir,
            nvram_dir,
            nvram_template,
            ovmf_code,
        );

        let flavors = HashMap::from([
            (
                "looking-glass-en".to_string(),
                FlavorConfiguration::new(oemdrv_en, extra_isos.clone()),
            ),
            (
                "looking-glass-jp".to_string(),
                FlavorConfiguration::new(oemdrv_jp, extra_isos),
            ),
        ]);

        let isos = vec![
            "ba6eafb7-6fd3-4fb9-8462-3d86b81835b3/professional/en-us/r1"
                .parse()
                .expect("en iso tag"),
            "ba6eafb7-6fd3-4fb9-8462-3d86b81835b3/professional/ja-jp/r1"
                .parse()
                .expect("jp iso tag"),
        ];

        // Two instances share the exact same EN base image; one uses the JP base image
        let instances = HashMap::from([
            (
                "gollum".to_string(),
                InstanceConfiguration::new(
                    "e5a7d620-8931-4bf6-98ec-7e44a30e8c45"
                        .parse()
                        .expect("uuid"),
                    template_xml_path.clone(),
                    "ba6eafb7-6fd3-4fb9-8462-3d86b81835b3/professional/en-us/looking-glass-en/r1"
                        .parse()
                        .expect("tag"),
                    "default",
                ),
            ),
            (
                "gollum-secondary".to_string(),
                InstanceConfiguration::new(
                    "e5a7d620-8931-4bf6-98ec-7e44a30e8c46"
                        .parse()
                        .expect("uuid"),
                    template_xml_path.clone(),
                    "ba6eafb7-6fd3-4fb9-8462-3d86b81835b3/professional/en-us/looking-glass-en/r1"
                        .parse()
                        .expect("tag"),
                    "default",
                ),
            ),
            (
                "beruthiel".to_string(),
                InstanceConfiguration::new(
                    "b2c81f24-4b38-4c7f-a0c7-cae44c33b063"
                        .parse()
                        .expect("uuid"),
                    template_xml_path,
                    "ba6eafb7-6fd3-4fb9-8462-3d86b81835b3/professional/ja-jp/looking-glass-jp/r1"
                        .parse()
                        .expect("tag"),
                    "default",
                ),
            ),
        ]);

        let manifest = OnehostManifest::new("1.0", storage_config, isos, flavors, instances)
            .expect("valid manifest");

        Self {
            temporary_directory,
            manifest,
            depot_store_dir,
            depot_iso_dir,
            pool_directory,
            bin_dir,
            en_content_hash,
            jp_content_hash,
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

    fn image_builder(&self) -> ImageBuilder<'_> {
        let package_fetcher = UupPackageFetcher::new(&self.storage)
            .with_curl_binary(self.bin_dir.join("fake-curl.sh"))
            .with_aria2c_binary(self.bin_dir.join("fake-aria2c.sh"))
            .with_cache_dir(self.temporary_directory.path().join("xdg-uup-cache"));

        let base_iso_builder = BaseIsoBuilder::new(&self.storage)
            .with_package_fetcher(package_fetcher)
            .with_converter_binary(self.bin_dir.join("fake-uup-converter.sh"))
            .with_mkisofs_binary(self.bin_dir.join("fake-mkisofs.sh"));

        ImageBuilder::new(&self.storage)
            .with_swtpm_binary(self.bin_dir.join("fake-swtpm.sh"))
            .with_qemu_binary(self.bin_dir.join("fake-qemu.sh"))
            .with_base_iso_builder(base_iso_builder)
    }

    fn en_golden_master_path(&self) -> PathBuf {
        self.depot_store_dir.join(format!(
            "ba6eafb7-6fd3-4fb9-8462-3d86b81835b3-professional-en-us-looking-glass-en-{}-r1.qcow2",
            self.en_content_hash
        ))
    }

    fn jp_golden_master_path(&self) -> PathBuf {
        self.depot_store_dir.join(format!(
            "ba6eafb7-6fd3-4fb9-8462-3d86b81835b3-professional-ja-jp-looking-glass-jp-{}-r1.qcow2",
            self.jp_content_hash
        ))
    }
}

#[test]
fn test_plan_deduplicates_shared_prerequisite_base_image_builds() {
    let workspace = CleanDepotWorkspace::new();
    let hypervisor = FakeHypervisor::new().with_pool_xml("default", workspace.pool_xml());

    let planner = DomainLifecyclePlanner::new(&hypervisor, &workspace.storage);
    let plan = planner
        .plan(&workspace.manifest)
        .expect("plan from clean depot succeeds");

    // 3 instances share 2 distinct base images -> exactly 2 prerequisite builds
    assert_eq!(plan.prerequisite_image_builds.len(), 2);
    assert_eq!(plan.actions.len(), 3);
    assert!(
        plan.prerequisite_image_builds
            .iter()
            .all(|prereq| prereq.iso_fetch_required)
    );

    let planned_master_paths: Vec<PathBuf> = plan
        .prerequisite_image_builds
        .iter()
        .map(|prereq| prereq.golden_master_path.clone())
        .collect();
    assert!(planned_master_paths.contains(&workspace.en_golden_master_path()));
    assert!(planned_master_paths.contains(&workspace.jp_golden_master_path()));
}

#[test]
fn test_end_to_end_apply_from_clean_depot_fetches_isos_builds_masters_and_provisions_instances() {
    let workspace = CleanDepotWorkspace::new();
    let hypervisor = FakeHypervisor::new().with_pool_xml("default", workspace.pool_xml());

    let planner = DomainLifecyclePlanner::new(&hypervisor, &workspace.storage);
    let initial_plan = planner
        .plan(&workspace.manifest)
        .expect("initial plan succeeds");
    assert_eq!(initial_plan.prerequisite_image_builds.len(), 2);
    assert_eq!(initial_plan.actions.len(), 3);

    let applier = DomainLifecycleApplier::new(&hypervisor, &workspace.storage)
        .with_image_builder(workspace.image_builder());
    applier
        .apply_with_manifest(&initial_plan, &workspace.manifest)
        .expect("end-to-end apply from clean depot must succeed");

    // 1. Missing ISOs were fetched into depot_iso_dir
    assert!(
        workspace
            .depot_iso_dir
            .join("ba6eafb7-6fd3-4fb9-8462-3d86b81835b3-professional-en-us-r1.iso")
            .exists()
    );
    assert!(
        workspace
            .depot_iso_dir
            .join("ba6eafb7-6fd3-4fb9-8462-3d86b81835b3-professional-ja-jp-r1.iso")
            .exists()
    );

    // 2. Both golden masters built in depot store with strict 0444 permissions
    let masters = [
        workspace.en_golden_master_path(),
        workspace.jp_golden_master_path(),
    ];
    let verified_masters: Vec<()> = masters
        .iter()
        .map(|master_path| {
            assert!(master_path.exists());
            assert!(workspace.storage.check_image(master_path).is_ok());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(master_path)
                    .expect("master metadata")
                    .permissions()
                    .mode()
                    & 0o777;
                assert_eq!(mode, 0o444);
            }
        })
        .collect();
    assert_eq!(verified_masters.len(), 2);

    // 3. All 3 instances provisioned with CoW overlays backed by read-only cached base images
    let instances = ["gollum", "gollum-secondary", "beruthiel"];
    let verified_instances: Vec<()> = instances
        .iter()
        .map(|name| {
            assert!(hypervisor.domain_info(name).is_ok());
            let overlay_path = workspace.pool_directory.join(format!("{name}.qcow2"));
            assert!(overlay_path.exists());
            let inspection = workspace
                .storage
                .inspect_image(&overlay_path)
                .expect("inspect overlay");
            let backing = inspection.backing_file.expect("overlay has backing file");
            assert!(backing.exists());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let backing_mode = std::fs::metadata(&backing)
                    .expect("backing metadata")
                    .permissions()
                    .mode()
                    & 0o777;
                assert_eq!(backing_mode, 0o444);
            }
        })
        .collect();
    assert_eq!(verified_instances.len(), 3);

    // 4. Subsequent plan emits 0 prerequisite builds and all NoOp
    let followup_plan = planner
        .plan(&workspace.manifest)
        .expect("follow-up plan succeeds");
    assert!(followup_plan.prerequisite_image_builds.is_empty());
    assert_eq!(followup_plan.actions.len(), 3);
    assert!(
        followup_plan
            .actions
            .iter()
            .all(|action| matches!(action, InstancePlanAction::NoOp { .. }))
    );
}
