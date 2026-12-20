{
  mkFlakeModule,
  nixvirt,
  flake,
  ...
}:
mkFlakeModule.withNixosModule { } (
  {
    pkgs,
    lib,
    config,
    ...
  }:
  let
    intelGpuSriov = pkgs.writeShellApplication {
      name = "intel-gpu-sriov";
      runtimeInputs = [
        pkgs.coreutils
        pkgs.pciutils
        pkgs.gnugrep
      ];
      text = ''
        SYS_PATH="/sys/bus/pci/devices/0000:07:00.0/sriov_numvfs"
        CMD="''${1:-status}"

        case "$CMD" in
          status)
            CURRENT="$(cat "$SYS_PATH" 2>/dev/null || echo "0")"
            echo "Intel Arc Pro B70 SR-IOV Status:"
            echo "  sriov_numvfs: $CURRENT"
            if [ "$CURRENT" = "0" ]; then
              echo "  Mode: Host LLM Mode (100% VRAM allocated to host 'xe' driver)"
            else
              echo "  Mode: VM Accelerated Mode ($CURRENT VF(s) active)"
              lspci -nnk -d 8086: | grep -E "07:00" -A 2 || true
            fi
            ;;
          enable)
            CURRENT="$(cat "$SYS_PATH" 2>/dev/null || echo "0")"
            TARGET="''${2:-2}"
            if [ "$CURRENT" != "$TARGET" ]; then
              echo "Enabling $TARGET SR-IOV Virtual Function(s)..."
              if [ "$CURRENT" != "0" ]; then
                echo 0 > "$SYS_PATH"
                sleep 0.2
              fi
              echo "$TARGET" > "$SYS_PATH"
              sleep 0.5
            fi
            echo "SR-IOV active with $(cat "$SYS_PATH") VF(s)."
            ;;
          disable)
            CURRENT="$(cat "$SYS_PATH" 2>/dev/null || echo "0")"
            if [ "$CURRENT" != "0" ]; then
              echo "Disabling SR-IOV Virtual Functions to restore host VRAM..."
              echo 0 > "$SYS_PATH"
            fi
            echo "SR-IOV disabled (sriov_numvfs = 0)."
            ;;
          *)
            echo "Usage: intel-gpu-sriov [status|enable [num]|disable]"
            exit 1
            ;;
        esac
      '';
    };

    net = flake.middle-earth.network;
    instances = flake.middle-earth.hosts.gandalf.virtualization.instances;

    shireDomainXml = pkgs.writeText "shire-domain.xml" ''
      <domain type='kvm'>
        <name>shire</name>
        <uuid>7c2d645b-3b31-49d0-943e-7f0606b6b8e1</uuid>
        <memory unit='KiB'>1048576</memory>
        <currentMemory unit='KiB'>1048576</currentMemory>
        <vcpu placement='static'>2</vcpu>
        <os>
          <type arch='x86_64' machine='q35'>hvm</type>
          <loader readonly='yes' type='pflash' format='raw'>/run/libvirt/nix-ovmf/edk2-x86_64-code.fd</loader>
          <nvram template='/run/libvirt/nix-ovmf/edk2-i386-vars.fd' templateFormat='raw' format='raw'>/var/lib/libvirt/qemu/nvram/shire_VARS.fd</nvram>
          <boot dev='hd'/>
        </os>
        <features>
          <acpi/>
          <apic/>
        </features>
        <cpu mode='host-passthrough' check='none' migratable='on'/>
        <clock offset='utc'/>
        <on_poweroff>destroy</on_poweroff>
        <on_reboot>restart</on_reboot>
        <on_crash>restart</on_crash>
        <devices>
          <emulator>/run/libvirt/nix-emulators/qemu-system-x86_64</emulator>
          <disk type='file' device='disk'>
            <driver name='qemu' type='qcow2' discard='unmap'/>
            <source file='/var/lib/libvirt/images/shire.qcow2'/>
            <target dev='vda' bus='virtio'/>
          </disk>
          <interface type='bridge'>
            <mac address='${net.shireNics.wan0}'/>
            <source bridge='${net.wanBridge}'/>
            <model type='virtio'/>
          </interface>
          <interface type='bridge'>
            <mac address='${net.shireNics.lan0}'/>
            <source bridge='${net.subnets.lan.bridge}'/>
            <model type='virtio'/>
          </interface>
          <interface type='bridge'>
            <mac address='${net.shireNics.dmz0}'/>
            <source bridge='${net.subnets.dmz.bridge}'/>
            <model type='virtio'/>
          </interface>
          <serial type='pty'>
            <target port='0'/>
          </serial>
          <console type='pty'>
            <target type='serial' port='0'/>
          </console>
          <channel type='unix'>
            <target type='virtio' name='org.qemu.guest_agent.0'/>
          </channel>
          <rng model='virtio'>
            <backend model='random'>/dev/urandom</backend>
          </rng>
        </devices>
      </domain>
    '';

    lookingGlassClients = lib.mapAttrsToList (
      name: cfg:
      pkgs.writeShellScriptBin "looking-glass-${name}" ''
        exec ${flake.packages.x86_64-linux.looking-glass-b8}/bin/looking-glass-client -f ${cfg.kvmfrDev} -p ${toString cfg.spicePort} "$@"
      ''
    ) (lib.filterAttrs (_: cfg: cfg.kvmfrDev != null) instances);

  in
  {
    imports = [
      nixvirt.nixosModules.default
      flake.packages.x86_64-linux.onehost.nixosModule
    ];

    boot.extraModulePackages = [ config.boot.kernelPackages.kvmfr ];
    boot.initrd.kernelModules = [ "kvmfr" ];
    boot.kernelParams = [ "kvmfr.static_size_mb=128,128" ];
    boot.extraModprobeConfig = ''
      options kvm_amd nested=1
      options kvmfr static_size_mb=128,128
    '';

    middle-earth.roles.virtualization = [ "libvirtd" ];

    environment.systemPackages =
      with pkgs;
      [
        dnsmasq
        virt-manager
        looking-glass-client
        intelGpuSriov
      ]
      ++ lookingGlassClients;

    services.udev.packages = lib.singleton (
      pkgs.writeTextFile {
        name = "kvmfr";
        text = ''
          SUBSYSTEM=="kvmfr", GROUP="kvm", MODE="0660", TAG+="uaccess"
        '';
        destination = "/etc/udev/rules.d/70-kvmfr.rules";
      }
    );

    virtualisation.libvirt = {
      enable = true;
      connections."qemu:///system" = {
        networks = [ ];
        pools = [
          {
            definition = nixvirt.lib.pool.writeXML {
              name = "onehost";
              uuid = "8d1a7ca5-cd4a-4103-b488-c5f210552d33";
              type = "dir";
              target = {
                path = "/var/lib/onehost/images";
              };
            };
            active = true;
            restart = false;
          }
          {
            definition = nixvirt.lib.pool.writeXML {
              name = "data-legacy";
              uuid = "b7bf2334-cbef-4198-ad75-1d44bb4d658a";
              type = "dir";
              target = {
                path = "/data/kvm/libvirt/images";
              };
            };
            active = true;
            restart = false;
          }
        ];
      };
    };

    # Ensure host bridges exist before nixvirt runs, and avoid re-running on unchanged switches.
    # NixVirt manages only pools/networks (domains left null so it never undefines onehost VMs).
    systemd.services.nixvirt = {
      after = [ "systemd-networkd.service" ];
      serviceConfig.RemainAfterExit = true;
    };

    # Declaratively define, autostart, and boot the shire router VM without touching onehost domains
    systemd.services.shire-vm = {
      description = "Ensure shire router KVM domain is defined, autostarted, and running";
      after = [
        "libvirtd.service"
        "systemd-networkd.service"
        "nixvirt.service"
      ];
      requires = [ "libvirtd.service" ];
      wantedBy = [ "multi-user.target" ];
      path = [
        pkgs.libvirt
        pkgs.gnugrep
      ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
      };
      script = ''
        virsh -c qemu:///system define "${shireDomainXml}"
        virsh -c qemu:///system autostart shire
        if ! virsh -c qemu:///system domstate shire | grep -qx running; then
          virsh -c qemu:///system start shire
        fi
      '';
    };

    virtualisation.libvirtd = {
      enable = true;
      qemu = {
        package = pkgs.qemu_kvm;
        runAsRoot = true;
        swtpm.enable = true;
        verbatimConfig = ''
          namespaces = []
          group = "libvirtd"
          cgroup_device_acl = [
            "/dev/null", "/dev/full", "/dev/zero",
            "/dev/random", "/dev/urandom",
            "/dev/ptmx", "/dev/kvm", "/dev/kqemu",
            "/dev/rtc","/dev/hpet", "/dev/vfio/vfio",
            "/dev/kvmfr0",
            "/dev/kvmfr1"
          ]
        '';
      };
    };

    services.onehost.backup = {
      enable = true;
      manifest = flake.middle-earth.hosts.gandalf.virtualization.onehost.manifest;
    };
  }
)
