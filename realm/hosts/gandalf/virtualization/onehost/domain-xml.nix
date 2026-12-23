{
  mkFlakeModule,
  flake,
  nixpkgs,
  ...
}:
let
  system = "x86_64-linux";
  pkgs = nixpkgs.legacyPackages.${system};
  lib = pkgs.lib;
  lanBridge = flake.realm.network.subnets.lan.bridge;
  hardware = flake.realm.hosts.gandalf.virtualization.hardware;
  firmware = hardware.firmware;
  gpu = hardware.gpu;
  esc = lib.escapeXML;

  mkDomainVFIOTemplateXml =
    {
      name,
      uuid,
      mac,
      kvmfr,
      spicePort,
      vfFunction,
      memory,
      cpus,
      cpuThreadsPerCore,
      vcpuPins,
      emulatorCpuset,
      seedIso,
    }:
    assert lib.assertMsg (builtins.length vcpuPins == cpus)
      "Instance '${name}': vcpuPins length (${toString (builtins.length vcpuPins)}) must equal cpus (${toString cpus})";
    assert lib.assertMsg (lib.mod cpus cpuThreadsPerCore == 0)
      "Instance '${name}': cpus (${toString cpus}) must be divisible by cpuThreadsPerCore (${toString cpuThreadsPerCore})";
    let
      osDiskDev = "vda";
      cores = cpus / cpuThreadsPerCore;
      vcpuPinXml = lib.concatStringsSep "\n          " (
        lib.imap0 (idx: hostCpu: "<vcpupin vcpu='${toString idx}' cpuset='${toString hostCpu}'/>") vcpuPins
      );
    in
    pkgs.writeText "${name}-domain-template.xml" ''
      <domain type='kvm' xmlns:qemu='http://libvirt.org/schemas/domain/qemu/1.0'>
        <name>${esc name}</name>
        <uuid>${esc uuid}</uuid>
        <metadata>
          <libosinfo:libosinfo xmlns:libosinfo="http://libosinfo.org/xmlns/libvirt/domain/1.0">
            <libosinfo:os id="http://microsoft.com/win/11"/>
          </libosinfo:libosinfo>
          <onehost:instance xmlns:onehost="https://middle-earth.internal/onehost" managed="true" os-disk="${esc osDiskDev}"/>
        </metadata>
        <memory unit='KiB'>${toString memory}</memory>
        <currentMemory unit='KiB'>${toString memory}</currentMemory>
        <vcpu placement='static'>${toString cpus}</vcpu>
        <iothreads>1</iothreads>
        <cputune>
          ${vcpuPinXml}
          <emulatorpin cpuset='${esc emulatorCpuset}'/>
          <iothreadpin iothread='1' cpuset='${esc emulatorCpuset}'/>
        </cputune>
        <os firmware='efi'>
          <!-- Pin machine type to prevent Windows virtual motherboard churn across QEMU bumps -->
          <type arch='x86_64' machine='pc-q35-11.1'>hvm</type>
          <firmware>
            <feature enabled='no' name='enrolled-keys'/>
            <feature enabled='yes' name='secure-boot'/>
          </firmware>
          <loader readonly='yes' secure='yes' type='pflash' format='raw'>${esc firmware.ovmfSecureCode}</loader>
          <nvram template='${esc firmware.nvramTemplate}' templateFormat='raw' format='raw'>${esc "${firmware.nvramDir}/${name}_VARS.fd"}</nvram>
          <boot dev='hd'/>
        </os>
        <features>
          <acpi/>
          <apic/>
          <hyperv mode='custom'>
            <relaxed state='on'/>
            <vapic state='on'/>
            <spinlocks state='on' retries='8191'/>
            <vpindex state='on'/>
            <runtime state='on'/>
            <synic state='on'/>
            <stimer state='on'/>
            <frequencies state='on'/>
            <tlbflush state='on'/>
            <ipi state='on'/>
            <avic state='on'/>
          </hyperv>
          <vmport state='off'/>
          <smm state='on'/>
        </features>
        <cpu mode='host-passthrough' check='none' migratable='on'>
          <topology sockets='1' dies='1' clusters='1' cores='${toString cores}' threads='${toString cpuThreadsPerCore}'/>
          <feature policy='require' name='topoext'/>
        </cpu>
        <clock offset='localtime'>
          <timer name='rtc' tickpolicy='catchup'/>
          <timer name='pit' tickpolicy='delay'/>
          <timer name='hpet' present='no'/>
          <timer name='hypervclock' present='yes'/>
        </clock>
        <on_poweroff>destroy</on_poweroff>
        <on_reboot>restart</on_reboot>
        <on_crash>destroy</on_crash>
        <pm>
          <suspend-to-mem enabled='no'/>
          <suspend-to-disk enabled='no'/>
        </pm>
        <devices>
          <emulator>/run/libvirt/nix-emulators/qemu-system-x86_64</emulator>
          <disk type='file' device='disk'>
            <driver name='qemu' type='qcow2' discard='unmap' iothread='1'/>
            <target dev='${esc osDiskDev}' bus='virtio'/>
            <address type='pci' domain='0x0000' bus='0x06' slot='0x00' function='0x0'/>
          </disk>
          <disk type='file' device='cdrom'>
            <driver name='qemu' type='raw'/>
            <source file='${esc (toString seedIso)}'/>
            <target dev='sdb' bus='sata'/>
            <readonly/>
            <address type='drive' controller='0' bus='0' target='0' unit='1'/>
          </disk>
          <controller type='usb' index='0' model='qemu-xhci' ports='15'>
            <address type='pci' domain='0x0000' bus='0x02' slot='0x00' function='0x0'/>
          </controller>
          <controller type='pci' index='0' model='pcie-root'/>
          <controller type='pci' index='1' model='pcie-root-port'>
            <model name='pcie-root-port'/>
            <target chassis='1' port='0x10'/>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x02' function='0x0' multifunction='on'/>
          </controller>
          <controller type='pci' index='2' model='pcie-root-port'>
            <model name='pcie-root-port'/>
            <target chassis='2' port='0x11'/>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x02' function='0x1'/>
          </controller>
          <controller type='pci' index='3' model='pcie-root-port'>
            <model name='pcie-root-port'/>
            <target chassis='3' port='0x12'/>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x02' function='0x2'/>
          </controller>
          <controller type='pci' index='4' model='pcie-root-port'>
            <model name='pcie-root-port'/>
            <target chassis='4' port='0x13'/>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x02' function='0x3'/>
          </controller>
          <controller type='pci' index='5' model='pcie-root-port'>
            <model name='pcie-root-port'/>
            <target chassis='5' port='0x14'/>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x02' function='0x4'/>
          </controller>
          <controller type='pci' index='6' model='pcie-root-port'>
            <model name='pcie-root-port'/>
            <target chassis='6' port='0x15'/>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x02' function='0x5'/>
          </controller>
          <controller type='pci' index='7' model='pcie-root-port'>
            <model name='pcie-root-port'/>
            <target chassis='7' port='0x16'/>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x02' function='0x6'/>
          </controller>
          <controller type='pci' index='8' model='pcie-root-port'>
            <model name='pcie-root-port'/>
            <target chassis='8' port='0x17'/>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x02' function='0x7'/>
          </controller>
          <controller type='sata' index='0'>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x1f' function='0x2'/>
          </controller>
          <controller type='virtio-serial' index='0'>
            <address type='pci' domain='0x0000' bus='0x03' slot='0x00' function='0x0'/>
          </controller>
          <interface type='bridge'>
            <mac address='${esc mac}'/>
            <source bridge='${esc lanBridge}'/>
            <model type='virtio'/>
            <address type='pci' domain='0x0000' bus='0x01' slot='0x00' function='0x0'/>
          </interface>
          <serial type='pty'>
            <target type='isa-serial' port='0'>
              <model name='isa-serial'/>
            </target>
          </serial>
          <console type='pty'>
            <target type='serial' port='0'/>
          </console>
          <channel type='spicevmc'>
            <target type='virtio' name='com.redhat.spice.0'/>
            <address type='virtio-serial' controller='0' bus='0' port='1'/>
          </channel>
          <channel type='unix'>
            <target type='virtio' name='org.qemu.guest_agent.0'/>
            <address type='virtio-serial' controller='0' bus='0' port='2'/>
          </channel>
          <input type='tablet' bus='usb'>
            <address type='usb' bus='0' port='1'/>
          </input>
          <input type='mouse' bus='ps2'/>
          <input type='keyboard' bus='ps2'/>
          <input type='keyboard' bus='usb'>
            <address type='usb' bus='0' port='4'/>
          </input>
          <tpm model='tpm-crb'>
            <backend type='emulator' version='2.0'/>
          </tpm>
          <graphics type='spice' port='${toString spicePort}' autoport='no' listen='127.0.0.1'>
            <listen type='address' address='127.0.0.1'/>
            <image compression='off'/>
          </graphics>
          <sound model='ich9'>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x1b' function='0x0'/>
          </sound>
          <audio id='1' type='spice'/>
          <video>
            <model type='qxl' ram='65536' vram='65536' vgamem='16384' heads='1' primary='yes'/>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x01' function='0x0'/>
          </video>
          ${lib.optionalString (vfFunction != null) ''
            <hostdev mode='subsystem' type='pci' managed='yes'>
              <driver name='vfio'/>
              <source>
                <address domain='${esc gpu.pciDomain}' bus='${esc gpu.pciBus}' slot='${esc gpu.pciSlot}' function='${esc vfFunction}'/>
              </source>
              <address type='pci' domain='0x0000' bus='0x05' slot='0x00' function='0x0'/>
            </hostdev>
          ''}
          <watchdog model='itco' action='reset'/>
          <memballoon model='virtio'>
            <address type='pci' domain='0x0000' bus='0x04' slot='0x00' function='0x0'/>
          </memballoon>
        </devices>
        ${lib.optionalString (kvmfr != null) ''
          <qemu:commandline>
            <qemu:arg value='-device'/>
            <qemu:arg value='{&apos;driver&apos;:&apos;ivshmem-plain&apos;,&apos;id&apos;:&apos;shmem0&apos;,&apos;memdev&apos;:&apos;looking-glass&apos;}'/>
            <qemu:arg value='-object'/>
            <qemu:arg value='{&apos;qom-type&apos;:&apos;memory-backend-file&apos;,&apos;id&apos;:&apos;looking-glass&apos;,&apos;mem-path&apos;:&apos;${esc kvmfr.device}&apos;,&apos;size&apos;:${
              toString (kvmfr.sizeMb * 1024 * 1024)
            },&apos;share&apos;:true}'/>
          </qemu:commandline>
        ''}
      </domain>
    '';
in
mkFlakeModule { } {
  inherit mkDomainVFIOTemplateXml;
}
