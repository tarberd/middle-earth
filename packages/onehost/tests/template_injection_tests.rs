use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use onehost::domain::template::{
    DomainTemplateEngine, DomainTemplateInjectionParameters, DomainTemplateSynthesisError,
};

const SAMPLE_TEMPLATE_XML: &str = r#"<domain type='kvm' xmlns:qemu='http://libvirt.org/schemas/domain/qemu/1.0'>
  <name>TEMPLATE-PLACEHOLDER</name>
  <uuid>00000000-0000-0000-0000-000000000000</uuid>
  <metadata>
    <onehost:instance xmlns:onehost='https://middle-earth.internal/onehost' os-disk='sda'/>
  </metadata>
  <memory unit='KiB'>16777216</memory>
  <currentMemory unit='KiB'>16777216</currentMemory>
  <vcpu placement='static'>16</vcpu>
  <os>
    <type arch='x86_64' machine='pc-q35-9.1'>hvm</type>
    <loader readonly='yes' type='pflash'>/run/libvirt/nix-ovmf/edk2-x86_64-secure-code.fd</loader>
    <nvram template='/run/libvirt/nix-ovmf/edk2-i386-vars.fd'>/placeholder/nvram.fd</nvram>
  </os>
  <devices>
    <emulator>/run/libvirt/nix-emulators/qemu-system-x86_64</emulator>
    <!-- Managed OS Disk -->
    <disk type='file' device='disk'>
      <target dev='sda' bus='sata'/>
      <address type='drive' controller='0' bus='0' target='0' unit='0'/>
    </disk>
    <!-- Unmanaged Secondary Data Disk -->
    <disk type='file' device='disk'>
      <driver name='qemu' type='qcow2'/>
      <source file='/data/games/data.qcow2'/>
      <target dev='sdb' bus='virtio'/>
    </disk>
    <!-- Passthrough device -->
    <hostdev mode='subsystem' type='pci' managed='yes'>
      <driver name='vfio'/>
      <source>
        <address domain='0x0000' bus='0x07' slot='0x00' function='0x1'/>
      </source>
    </hostdev>
  </devices>
  <qemu:commandline>
    <qemu:arg value='-device'/>
    <qemu:arg value='ivshmem-plain,memdev=looking-glass'/>
  </qemu:commandline>
</domain>"#;

#[test]
fn test_synthesize_domain_xml_with_single_os_disk() {
    let parameters = DomainTemplateInjectionParameters {
        instance_name: "win11-gollum",
        instance_uuid: "e5a7d620-8931-4bf6-98ec-7e44a30e8c45",
        overlay_disk_path: Path::new("/var/lib/libvirt/images/win11-gollum.qcow2"),
        instance_nvram_path: Path::new("/var/lib/libvirt/qemu/nvram/win11-gollum_VARS.fd"),
        nvram_template_path: Some(Path::new("/run/libvirt/nix-ovmf/edk2-i386-vars.fd")),
    };

    let synthesized_xml =
        DomainTemplateEngine::synthesize_concrete_domain_xml(SAMPLE_TEMPLATE_XML, &parameters)
            .expect("synthesize concrete domain xml");

    // 1. Instance identity injected
    assert!(synthesized_xml.contains("<name>win11-gollum</name>"));
    assert!(!synthesized_xml.contains("TEMPLATE-PLACEHOLDER"));
    assert!(synthesized_xml.contains("<uuid>e5a7d620-8931-4bf6-98ec-7e44a30e8c45</uuid>"));
    assert!(!synthesized_xml.contains("00000000-0000-0000-0000-000000000000"));

    // 2. NVRAM path injected
    assert!(synthesized_xml.contains("/var/lib/libvirt/qemu/nvram/win11-gollum_VARS.fd"));

    // 3. Managed OS Disk injected with driver and source
    assert!(
        synthesized_xml.contains("<driver name='qemu' type='qcow2'/>")
            || synthesized_xml.contains("<driver name=\"qemu\" type=\"qcow2\"/>")
    );
    assert!(synthesized_xml.contains("/var/lib/libvirt/images/win11-gollum.qcow2"));
    assert!(synthesized_xml.contains("dev='sda'") || synthesized_xml.contains("dev=\"sda\""));
    assert!(synthesized_xml.contains("bus='sata'") || synthesized_xml.contains("bus=\"sata\""));

    // 4. Custom role attributes stripped cleanly, root xmlns:onehost removed, and metadata with os-disk injected
    assert!(!synthesized_xml.contains("onehost:role"));
    assert!(synthesized_xml.contains("os-disk=\"sda\""));
    assert_eq!(
        DomainTemplateEngine::extract_os_disk_target(&synthesized_xml)
            .expect("extract os-disk metadata"),
        Some("sda".to_string())
    );
    let root_opening_tag = synthesized_xml.lines().next().unwrap_or("");
    assert!(
        !root_opening_tag.contains("xmlns:onehost"),
        "Root <domain> element must strip xmlns:onehost, got: {root_opening_tag}"
    );
    assert!(synthesized_xml.contains("<metadata>"));
    assert!(synthesized_xml.contains("onehost:instance"));
    assert!(synthesized_xml.contains("https://middle-earth.internal/onehost"));
    assert!(synthesized_xml.contains("os-disk=\"sda\""));
    assert!(
        DomainTemplateEngine::is_onehost_managed_domain(&synthesized_xml)
            .expect("parse synthesized xml")
    );

    // 5. Unmanaged data disk untouched
    assert!(synthesized_xml.contains("/data/games/data.qcow2"));
    assert!(synthesized_xml.contains("dev='sdb'") || synthesized_xml.contains("dev=\"sdb\""));

    // 6. Passthrough hostdev and Looking Glass arguments preserved
    assert!(synthesized_xml.contains("bus='0x07'") || synthesized_xml.contains("bus=\"0x07\""));
    assert!(synthesized_xml.contains("ivshmem-plain,memdev=looking-glass"));
}

#[test]
fn test_fails_when_onehost_metadata_is_missing() {
    let xml_without_metadata = SAMPLE_TEMPLATE_XML.replace(
        "<onehost:instance xmlns:onehost='https://middle-earth.internal/onehost' os-disk='sda'/>",
        "",
    );
    let parameters = DomainTemplateInjectionParameters {
        instance_name: "win11-gollum",
        instance_uuid: "e5a7d620-8931-4bf6-98ec-7e44a30e8c45",
        overlay_disk_path: Path::new("/var/lib/libvirt/images/win11-gollum.qcow2"),
        instance_nvram_path: Path::new("/var/lib/libvirt/qemu/nvram/win11-gollum_VARS.fd"),
        nvram_template_path: None,
    };

    let result =
        DomainTemplateEngine::synthesize_concrete_domain_xml(&xml_without_metadata, &parameters);
    assert_eq!(
        result,
        Err(DomainTemplateSynthesisError::MissingOnehostMetadata)
    );
}

#[test]
fn test_fails_when_no_disk_matches_os_disk_metadata() {
    let xml_mismatched_target = SAMPLE_TEMPLATE_XML.replace("os-disk='sda'", "os-disk='vda'");
    let parameters = DomainTemplateInjectionParameters {
        instance_name: "win11-gollum",
        instance_uuid: "e5a7d620-8931-4bf6-98ec-7e44a30e8c45",
        overlay_disk_path: Path::new("/var/lib/libvirt/images/win11-gollum.qcow2"),
        instance_nvram_path: Path::new("/var/lib/libvirt/qemu/nvram/win11-gollum_VARS.fd"),
        nvram_template_path: None,
    };

    let result =
        DomainTemplateEngine::synthesize_concrete_domain_xml(&xml_mismatched_target, &parameters);
    assert_eq!(
        result,
        Err(DomainTemplateSynthesisError::MissingDesignatedOsDisk {
            target_device: "vda".to_string(),
        })
    );
}

#[test]
fn test_fails_when_multiple_disks_match_os_disk_metadata() {
    // Give both disks target dev='sda'
    let xml_with_duplicate_target = SAMPLE_TEMPLATE_XML.replace("dev='sdb'", "dev='sda'");
    let parameters = DomainTemplateInjectionParameters {
        instance_name: "win11-gollum",
        instance_uuid: "e5a7d620-8931-4bf6-98ec-7e44a30e8c45",
        overlay_disk_path: Path::new("/var/lib/libvirt/images/win11-gollum.qcow2"),
        instance_nvram_path: Path::new("/var/lib/libvirt/qemu/nvram/win11-gollum_VARS.fd"),
        nvram_template_path: None,
    };

    let result = DomainTemplateEngine::synthesize_concrete_domain_xml(
        &xml_with_duplicate_target,
        &parameters,
    );
    assert_eq!(
        result,
        Err(
            DomainTemplateSynthesisError::MultipleDesignatedOsDisksFound {
                target_device: "sda".to_string(),
                count: 2,
            }
        )
    );
}

#[test]
fn test_fails_on_malformed_xml() {
    let malformed_xml = "<domain><name>broken</domain>";
    let parameters = DomainTemplateInjectionParameters {
        instance_name: "win11-gollum",
        instance_uuid: "e5a7d620-8931-4bf6-98ec-7e44a30e8c45",
        overlay_disk_path: Path::new("/var/lib/libvirt/images/win11-gollum.qcow2"),
        instance_nvram_path: Path::new("/var/lib/libvirt/qemu/nvram/win11-gollum_VARS.fd"),
        nvram_template_path: None,
    };

    let result = DomainTemplateEngine::synthesize_concrete_domain_xml(malformed_xml, &parameters);
    assert!(matches!(
        result,
        Err(DomainTemplateSynthesisError::XmlParseError(_))
    ));
}

#[test]
fn test_fails_if_root_is_not_domain() {
    let non_domain_xml = "<virtual-machine><name>test</name></virtual-machine>";
    let parameters = DomainTemplateInjectionParameters {
        instance_name: "win11-gollum",
        instance_uuid: "e5a7d620-8931-4bf6-98ec-7e44a30e8c45",
        overlay_disk_path: Path::new("/var/lib/libvirt/images/win11-gollum.qcow2"),
        instance_nvram_path: Path::new("/var/lib/libvirt/qemu/nvram/win11-gollum_VARS.fd"),
        nvram_template_path: None,
    };

    let result = DomainTemplateEngine::synthesize_concrete_domain_xml(non_domain_xml, &parameters);
    assert_eq!(
        result,
        Err(DomainTemplateSynthesisError::MissingRootDomainElement)
    );
}

#[test]
fn test_fails_when_name_element_missing() {
    let xml_without_name = SAMPLE_TEMPLATE_XML.replace("<name>TEMPLATE-PLACEHOLDER</name>", "");
    let parameters = DomainTemplateInjectionParameters {
        instance_name: "win11-gollum",
        instance_uuid: "e5a7d620-8931-4bf6-98ec-7e44a30e8c45",
        overlay_disk_path: Path::new("/var/lib/libvirt/images/win11-gollum.qcow2"),
        instance_nvram_path: Path::new("/var/lib/libvirt/qemu/nvram/win11-gollum_VARS.fd"),
        nvram_template_path: None,
    };

    let result =
        DomainTemplateEngine::synthesize_concrete_domain_xml(&xml_without_name, &parameters);
    assert_eq!(
        result,
        Err(DomainTemplateSynthesisError::MissingNameElement)
    );
}

#[test]
fn test_fails_when_uuid_element_missing() {
    let xml_without_uuid =
        SAMPLE_TEMPLATE_XML.replace("<uuid>00000000-0000-0000-0000-000000000000</uuid>", "");
    let parameters = DomainTemplateInjectionParameters {
        instance_name: "win11-gollum",
        instance_uuid: "e5a7d620-8931-4bf6-98ec-7e44a30e8c45",
        overlay_disk_path: Path::new("/var/lib/libvirt/images/win11-gollum.qcow2"),
        instance_nvram_path: Path::new("/var/lib/libvirt/qemu/nvram/win11-gollum_VARS.fd"),
        nvram_template_path: None,
    };

    let result =
        DomainTemplateEngine::synthesize_concrete_domain_xml(&xml_without_uuid, &parameters);
    assert_eq!(
        result,
        Err(DomainTemplateSynthesisError::MissingUuidElement)
    );
}

#[test]
fn test_synthesize_preserves_existing_metadata_and_validates_with_virt_xml_validate() {
    let template_with_existing_metadata = r#"<domain type='kvm'>
  <name>TEMPLATE-PLACEHOLDER</name>
  <uuid>00000000-0000-0000-0000-000000000000</uuid>
  <metadata>
    <libosinfo:libosinfo xmlns:libosinfo="http://libosinfo.org/xmlns/libvirt/domain/1.0">
      <libosinfo:os id="http://microsoft.com/win/11"/>
    </libosinfo:libosinfo>
    <onehost:instance xmlns:onehost="https://middle-earth.internal/onehost" os-disk="sda"/>
  </metadata>
  <memory unit='KiB'>8388608</memory>
  <vcpu placement='static'>4</vcpu>
  <os>
    <type arch='x86_64' machine='pc-q35-8.2'>hvm</type>
    <loader readonly='yes' type='pflash'>/run/libvirt/nix-ovmf/edk2-x86_64-secure-code.fd</loader>
    <nvram template='/run/libvirt/nix-ovmf/edk2-i386-vars.fd'>/placeholder/nvram.fd</nvram>
  </os>
  <devices>
    <disk type='file' device='disk'>
      <target dev='sda' bus='sata'/>
    </disk>
  </devices>
</domain>"#;

    let parameters = DomainTemplateInjectionParameters {
        instance_name: "win11-gollum",
        instance_uuid: "e5a7d620-8931-4bf6-98ec-7e44a30e8c45",
        overlay_disk_path: Path::new("/var/lib/libvirt/images/win11-gollum.qcow2"),
        instance_nvram_path: Path::new("/var/lib/libvirt/qemu/nvram/win11-gollum_VARS.fd"),
        nvram_template_path: Some(Path::new("/run/libvirt/nix-ovmf/edk2-i386-vars.fd")),
    };

    let synthesized_xml = DomainTemplateEngine::synthesize_concrete_domain_xml(
        template_with_existing_metadata,
        &parameters,
    )
    .expect("synthesize concrete domain xml");

    assert!(synthesized_xml.contains("libosinfo:libosinfo"));
    assert!(
        DomainTemplateEngine::is_onehost_managed_domain(&synthesized_xml)
            .expect("detect managed metadata")
    );
    assert!(
        !DomainTemplateEngine::is_onehost_managed_domain(
            "<domain type='kvm'><name>unmanaged</name></domain>"
        )
        .expect("detect unmanaged xml")
    );

    let temp_dir = tempfile::tempdir().expect("create tempdir");
    let xml_file_path = temp_dir.path().join("domain.xml");
    std::fs::write(&xml_file_path, &synthesized_xml).expect("write synthesized domain xml");

    let validation_output = std::process::Command::new("virt-xml-validate")
        .arg(&xml_file_path)
        .arg("domain")
        .output()
        .expect("execute virt-xml-validate");

    assert!(
        validation_output.status.success(),
        "virt-xml-validate failed:\nstdout: {}\nstderr: {}\nxml:\n{}",
        String::from_utf8_lossy(&validation_output.stdout),
        String::from_utf8_lossy(&validation_output.stderr),
        synthesized_xml
    );
}

#[test]
fn test_synthesize_preserves_os_disk_driver_tuning_attributes() {
    let template_with_virtio_driver = r#"<domain type='kvm'>
  <name>TEMPLATE-PLACEHOLDER</name>
  <uuid>00000000-0000-0000-0000-000000000000</uuid>
  <metadata>
    <onehost:instance xmlns:onehost='https://middle-earth.internal/onehost' os-disk='vda'/>
  </metadata>
  <memory unit='KiB'>8388608</memory>
  <vcpu placement='static'>4</vcpu>
  <iothreads>1</iothreads>
  <os>
    <type arch='x86_64' machine='pc-q35-8.2'>hvm</type>
    <loader readonly='yes' type='pflash'>/run/libvirt/nix-ovmf/edk2-x86_64-secure-code.fd</loader>
    <nvram template='/run/libvirt/nix-ovmf/edk2-i386-vars.fd'>/placeholder/nvram.fd</nvram>
  </os>
  <devices>
    <disk type='file' device='disk'>
      <driver name='qemu' type='raw' discard='unmap' iothread='1'/>
      <target dev='vda' bus='virtio'/>
    </disk>
  </devices>
</domain>"#;

    let parameters = DomainTemplateInjectionParameters {
        instance_name: "win11-gollum",
        instance_uuid: "e5a7d620-8931-4bf6-98ec-7e44a30e8c45",
        overlay_disk_path: Path::new("/var/lib/libvirt/images/win11-gollum.qcow2"),
        instance_nvram_path: Path::new("/var/lib/libvirt/qemu/nvram/win11-gollum_VARS.fd"),
        nvram_template_path: Some(Path::new("/run/libvirt/nix-ovmf/edk2-i386-vars.fd")),
    };

    let synthesized_xml = DomainTemplateEngine::synthesize_concrete_domain_xml(
        template_with_virtio_driver,
        &parameters,
    )
    .expect("synthesize virtio template xml");

    assert!(synthesized_xml.contains("name=\"qemu\""));
    assert!(synthesized_xml.contains("type=\"qcow2\""));
    assert!(
        synthesized_xml.contains("discard=\"unmap\""),
        "Expected discard='unmap' to be preserved:\n{synthesized_xml}"
    );
    assert!(
        synthesized_xml.contains("iothread=\"1\""),
        "Expected iothread='1' to be preserved:\n{synthesized_xml}"
    );
    assert_eq!(
        DomainTemplateEngine::extract_os_disk_target(&synthesized_xml)
            .expect("extract virtio os-disk metadata"),
        Some("vda".to_string())
    );

    let temp_dir = tempfile::tempdir().expect("create tempdir");
    let xml_file_path = temp_dir.path().join("domain.xml");
    std::fs::write(&xml_file_path, &synthesized_xml).expect("write synthesized domain xml");

    let validation_output = std::process::Command::new("virt-xml-validate")
        .arg(&xml_file_path)
        .arg("domain")
        .output()
        .expect("execute virt-xml-validate");

    assert!(
        validation_output.status.success(),
        "virt-xml-validate failed:\nstdout: {}\nstderr: {}\nxml:\n{}",
        String::from_utf8_lossy(&validation_output.stdout),
        String::from_utf8_lossy(&validation_output.stderr),
        synthesized_xml
    );
}

#[test]
fn test_rejects_non_utf8_injection_paths_with_typed_error() {
    let invalid_path = Path::new(OsStr::from_bytes(b"/var/lib/onehost/\xff/bad.qcow2"));
    let valid_overlay = Path::new("/var/lib/libvirt/images/win11-gollum.qcow2");
    let valid_nvram = Path::new("/var/lib/libvirt/qemu/nvram/win11-gollum_VARS.fd");

    let cases = [
        ("overlay_disk_path", invalid_path, valid_nvram, None),
        ("instance_nvram_path", valid_overlay, invalid_path, None),
        (
            "nvram_template_path",
            valid_overlay,
            valid_nvram,
            Some(invalid_path),
        ),
    ];

    assert!(cases.into_iter().all(|(expected_field, overlay, nvram, template)| {
        let parameters = DomainTemplateInjectionParameters {
            instance_name: "win11-gollum",
            instance_uuid: "e5a7d620-8931-4bf6-98ec-7e44a30e8c45",
            overlay_disk_path: overlay,
            instance_nvram_path: nvram,
            nvram_template_path: template,
        };
        matches!(
            DomainTemplateEngine::synthesize_concrete_domain_xml(SAMPLE_TEMPLATE_XML, &parameters),
            Err(DomainTemplateSynthesisError::NonUtf8Path { field_name, .. })
                if field_name == expected_field
        )
    }));
}
