{
  mkFlakeModule,
  flake,
  nixpkgs,
  nixos-artifacts-agenix,
  ...
}:
let
  pkgs = nixpkgs.legacyPackages.x86_64-linux;
  lib = pkgs.lib;
  net = flake.realm.network;
  onehostApps = flake.realm.hosts.gandalf.virtualization.onehost.apps;

  mkDeployApp =
    {
      name,
      flakeAttr,
      targetHost,
    }:
    pkgs.writeShellApplication {
      inherit name;
      runtimeInputs = [
        pkgs.nixos-rebuild
        pkgs.openssh
      ];
      text = ''
        exec nixos-rebuild switch \
          --flake ".#${flakeAttr}" \
          --target-host "${targetHost}" \
          --use-substitutes \
          "$@"
      '';
    };

  deploySauron = mkDeployApp {
    name = "deploy-sauron";
    flakeAttr = "sauron";
    targetHost = "root@${net.sauronWan.ipv4}";
  };

  deployShire = mkDeployApp {
    name = "deploy-shire";
    flakeAttr = "shire";
    targetHost = "root@${net.hosts.shire.ipv4}";
  };

  mkDiskoProvisionApp =
    {
      name,
      flakeAttr,
      hostKeyAgeFile,
      defaultOutput,
      extraRuntimeInputs,
      finalizeScript,
    }:
    pkgs.writeShellApplication {
      inherit name;
      runtimeInputs = [
        pkgs.age
        pkgs.coreutils
        pkgs.gnugrep
        pkgs.nix
        pkgs.openssh
        pkgs.systemd
        pkgs.util-linux
      ]
      ++ extraRuntimeInputs;
      text = ''
        set -euo pipefail

        IDENTITY=""
        OUTPUT_PATH="${defaultOutput}"
        RAW_OUTPUT=""
        IMAGE_DIR=""
        PRIVILEGED=0

        while [ "$#" -gt 0 ]; do
          case "$1" in
            --identity|--output|--raw-output|--_image-dir)
              if [ "$#" -lt 2 ]; then
                echo "Missing value for argument: $1" >&2
                exit 1
              fi
              case "$1" in
                --identity) IDENTITY="$2" ;;
                --output) OUTPUT_PATH="$2" ;;
                --raw-output) RAW_OUTPUT="$2" ;;
                --_image-dir) IMAGE_DIR="$2" ;;
              esac
              shift 2
              ;;
            --_privileged)
              PRIVILEGED=1
              shift
              ;;
            -h|--help)
              echo "Usage: ${name} [--identity <ssh-private-key>] [--output <path>] [--raw-output <path>]"
              exit 0
              ;;
            *)
              echo "Unknown argument: $1" >&2
              exit 1
              ;;
          esac
        done

        if [ "$PRIVILEGED" -eq 0 ]; then
          if [ -z "$IDENTITY" ]; then
            IDENTITY="$HOME/.ssh/id_ed25519"
          fi
          if [ ! -f "$IDENTITY" ]; then
            echo "SSH identity not found: $IDENTITY (pass --identity <path>)" >&2
            exit 1
          fi

          echo "==> Building diskoImages for ${flakeAttr}..."
          IMAGE_DIR="$(nix build --no-link --print-out-paths ".#nixosConfigurations.${flakeAttr}.config.system.build.diskoImages")"

          ARGS=(--_privileged --_image-dir "$IMAGE_DIR" --identity "$IDENTITY" --output "$OUTPUT_PATH")
          if [ -n "$RAW_OUTPUT" ]; then
            ARGS+=(--raw-output "$RAW_OUTPUT")
          fi
          exec sudo "$0" "''${ARGS[@]}"
        fi

        WORKDIR="$(mktemp -d)"
        chmod 700 "$WORKDIR"
        LOOP_DEV=""
        MOUNTED=0
        TMP_OUTPUT=""

        cleanup() {
          set +e
          if [ -n "$TMP_OUTPUT" ]; then
            rm -f "$TMP_OUTPUT"
          fi
          if [ "$MOUNTED" -eq 1 ]; then
            umount "$WORKDIR/mnt"
          fi
          if [ -n "$LOOP_DEV" ]; then
            losetup -d "$LOOP_DEV"
          fi
          rm -rf "$WORKDIR"
        }
        trap cleanup EXIT

        echo "==> Decrypting host SSH key for ${flakeAttr}..."
        age -d -i "$IDENTITY" "${hostKeyAgeFile}" > "$WORKDIR/ssh_host_ed25519_key"
        chmod 600 "$WORKDIR/ssh_host_ed25519_key"
        ssh-keygen -y -f "$WORKDIR/ssh_host_ed25519_key" > "$WORKDIR/ssh_host_ed25519_key.pub"
        chmod 644 "$WORKDIR/ssh_host_ed25519_key.pub"

        echo "==> Injecting SSH host key into @root..."
        cp "$IMAGE_DIR/disk1.raw" "$WORKDIR/disk1.raw"
        chmod 644 "$WORKDIR/disk1.raw"

        LOOP_DEV="$(losetup --find --show --partscan "$WORKDIR/disk1.raw")"
        udevadm settle
        for _ in 1 2 3 4 5; do
          [ -b "''${LOOP_DEV}p3" ] && break
          sleep 0.5
        done
        if [ ! -b "''${LOOP_DEV}p3" ]; then
          echo "Root partition ''${LOOP_DEV}p3 did not appear" >&2
          exit 1
        fi

        mkdir -p "$WORKDIR/mnt"
        mount -o subvol=@root "''${LOOP_DEV}p3" "$WORKDIR/mnt"
        MOUNTED=1

        install -d -m 0755 "$WORKDIR/mnt/etc/ssh"
        install -m 0600 -o root -g root "$WORKDIR/ssh_host_ed25519_key" "$WORKDIR/mnt/etc/ssh/ssh_host_ed25519_key"
        install -m 0644 -o root -g root "$WORKDIR/ssh_host_ed25519_key.pub" "$WORKDIR/mnt/etc/ssh/ssh_host_ed25519_key.pub"

        sync
        umount "$WORKDIR/mnt"
        MOUNTED=0
        losetup -d "$LOOP_DEV"
        LOOP_DEV=""

        if [ -n "$RAW_OUTPUT" ]; then
          mkdir -p "$(dirname "$RAW_OUTPUT")"
          mv "$WORKDIR/disk1.raw" "$RAW_OUTPUT"
          if [ -n "''${SUDO_UID:-}" ] && [ -n "''${SUDO_GID:-}" ]; then
            chown "$SUDO_UID:$SUDO_GID" "$RAW_OUTPUT"
          fi
          echo "==> Wrote ready-to-flash raw image to $RAW_OUTPUT"
          exit 0
        fi

        mkdir -p "$(dirname "$OUTPUT_PATH")"
        ${finalizeScript}
      '';
    };

  mkLibvirtQcow2ProvisionApp =
    {
      name,
      flakeAttr,
      hostKeyAgeFile,
      libvirtDomain,
      defaultOutput,
    }:
    mkDiskoProvisionApp {
      inherit
        name
        flakeAttr
        hostKeyAgeFile
        defaultOutput
        ;
      extraRuntimeInputs = [
        pkgs.libvirt
        pkgs.qemu_kvm
      ];
      finalizeScript = ''
        echo "==> Converting raw image to QCOW2..."
        TMP_OUTPUT="''${OUTPUT_PATH}.tmp"
        qemu-img convert -f raw -O qcow2 "$WORKDIR/disk1.raw" "$TMP_OUTPUT"

        if [ "$OUTPUT_PATH" = "${defaultOutput}" ]; then
          if virsh -c qemu:///system domstate "${libvirtDomain}" 2>/dev/null | grep -qx running; then
            echo "==> Stopping running domain ${libvirtDomain} for atomic disk swap..."
            virsh -c qemu:///system destroy "${libvirtDomain}"
          fi
          mv "$TMP_OUTPUT" "$OUTPUT_PATH"
          TMP_OUTPUT=""
          echo "==> Starting ${libvirtDomain}..."
          if systemctl cat "${libvirtDomain}-vm.service" >/dev/null 2>&1; then
            systemctl restart "${libvirtDomain}-vm.service"
          else
            virsh -c qemu:///system start "${libvirtDomain}"
          fi
        else
          mv "$TMP_OUTPUT" "$OUTPUT_PATH"
          TMP_OUTPUT=""
          if [ -n "''${SUDO_UID:-}" ] && [ -n "''${SUDO_GID:-}" ]; then
            chown "$SUDO_UID:$SUDO_GID" "$OUTPUT_PATH"
          fi
        fi
        echo "==> Provisioned ${flakeAttr} at $OUTPUT_PATH"
      '';
    };

  mkRawZstProvisionApp =
    {
      name,
      flakeAttr,
      hostKeyAgeFile,
      defaultOutput,
    }:
    mkDiskoProvisionApp {
      inherit
        name
        flakeAttr
        hostKeyAgeFile
        defaultOutput
        ;
      extraRuntimeInputs = [ pkgs.zstd ];
      finalizeScript = ''
        echo "==> Compressing raw image with zstd..."
        TMP_OUTPUT="''${OUTPUT_PATH}.tmp"
        zstd -T0 -6 "$WORKDIR/disk1.raw" -o "$TMP_OUTPUT"
        mv "$TMP_OUTPUT" "$OUTPUT_PATH"
        TMP_OUTPUT=""
        if [ -n "''${SUDO_UID:-}" ] && [ -n "''${SUDO_GID:-}" ]; then
          chown "$SUDO_UID:$SUDO_GID" "$OUTPUT_PATH"
        fi
        echo "==> Wrote ready-to-flash image to $OUTPUT_PATH"
        echo "    Flash in rescue mode: zstdcat $OUTPUT_PATH | ssh root@<rescue-ip> 'dd of=/dev/sda bs=4M status=progress conv=fsync'"
      '';
    };

  provisionShire = mkLibvirtQcow2ProvisionApp {
    name = "provision-shire";
    flakeAttr = "shire";
    hostKeyAgeFile = ../secrets/host-keys/shire/ssh_host_ed25519_key.age;
    libvirtDomain = "shire";
    defaultOutput = "/var/lib/libvirt/images/shire.qcow2";
  };

  provisionSauron = mkRawZstProvisionApp {
    name = "provision-sauron";
    flakeAttr = "sauron";
    hostKeyAgeFile = ../secrets/host-keys/sauron/ssh_host_ed25519_key.age;
    defaultOutput = "./sauron.raw.zst";
  };
  mkApp =
    {
      program,
      description,
    }:
    {
      type = "app";
      inherit program;
      meta.description = description;
    };
in
mkFlakeModule { } {
  x86_64-linux = {
    artifacts = mkApp {
      program = "${nixos-artifacts-agenix.packages.x86_64-linux.default}/bin/artifacts";
      description = "Manage agenix-encrypted host and service artifacts";
    };
    deploy-sauron = mkApp {
      program = "${deploySauron}/bin/deploy-sauron";
      description = "Deploy NixOS configuration to sauron";
    };
    deploy-shire = mkApp {
      program = "${deployShire}/bin/deploy-shire";
      description = "Deploy NixOS configuration to shire";
    };
    provision-shire = mkApp {
      program = "${provisionShire}/bin/provision-shire";
      description = "Build and provision shire disko QCOW2 image with host SSH key";
    };
    provision-sauron = mkApp {
      program = "${provisionSauron}/bin/provision-sauron";
      description = "Build and compress sauron disko raw image with host SSH key";
    };
    dns-plan = mkApp {
      program = "${flake.realm.dns.plan}/bin/dns-plan";
      description = "Preview OpenTofu Cloudflare DNS changes for tarberd.me";
    };
    dns-apply = mkApp {
      program = "${flake.realm.dns.apply}/bin/dns-apply";
      description = "Apply OpenTofu Cloudflare DNS records for tarberd.me";
    };
    dns-destroy = mkApp {
      program = "${flake.realm.dns.destroy}/bin/dns-destroy";
      description = "Destroy OpenTofu-managed Cloudflare DNS records for tarberd.me";
    };
    gameservers-plan = mkApp {
      program = "${flake.realm.gameservers.plan}/bin/gameservers-plan";
      description = "Preview OpenTofu changes for Incus game server instances";
    };
    gameservers-apply = mkApp {
      program = "${flake.realm.gameservers.apply}/bin/gameservers-apply";
      description = "Apply OpenTofu configuration for Incus game server instances";
    };
    gameservers-destroy = mkApp {
      program = "${flake.realm.gameservers.destroy}/bin/gameservers-destroy";
      description = "Destroy OpenTofu-managed Incus game server instances";
    };
    build-palworld-image = mkApp {
      program = "${flake.realm.gameservers.buildPalworldImage}/bin/build-palworld-image";
      description = "Build, publish, and archive the Palworld Incus container image";
    };
    onehost = mkApp {
      program = "${flake.packages.x86_64-linux.onehost}/bin/onehost";
      description = "Run the onehost Windows KVM lifecycle CLI";
    };
    onehost-plan = mkApp {
      program = "${onehostApps.plan}/bin/onehost-plan";
      description = "Plan onehost Windows VM reconciliation on gandalf";
    };
    onehost-apply = mkApp {
      program = "${onehostApps.apply}/bin/onehost-apply";
      description = "Apply onehost Windows VM reconciliation on gandalf";
    };
    onehost-destroy = mkApp {
      program = "${onehostApps.destroy}/bin/onehost-destroy";
      description = "Destroy onehost-managed Windows VMs on gandalf";
    };
    onehost-backup = mkApp {
      program = "${onehostApps.backup}/bin/onehost-backup";
      description = "Run thin backups for onehost-managed Windows VMs";
    };
    onehost-restore = mkApp {
      program = "${onehostApps.restore}/bin/onehost-restore";
      description = "Restore a onehost-managed Windows VM from backup";
    };
    onehost-status = mkApp {
      program = "${onehostApps.status}/bin/onehost-status";
      description = "Show status of onehost-managed Windows VMs";
    };
    onehost-build-image = mkApp {
      program = "${onehostApps.buildImage}/bin/onehost-build-image";
      description = "Build a onehost Windows base image";
    };
  };
}
