{
  mkFlakeModule,
  flake,
  nixpkgs,
  nixos-artifacts-agenix,
  ...
}:
let
  pkgs = nixpkgs.legacyPackages.x86_64-linux;
  net = flake.middle-earth.network;
  onehostApps = flake.middle-earth.hosts.gandalf.virtualization.onehost.apps;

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
      mode,
      libvirtDomain,
      defaultOutput,
    }:
    pkgs.writeShellApplication {
      inherit name;
      runtimeInputs = [
        pkgs.age
        pkgs.coreutils
        pkgs.gnugrep
        pkgs.libvirt
        pkgs.nix
        pkgs.openssh
        pkgs.qemu_kvm
        pkgs.systemd
        pkgs.util-linux
        pkgs.zstd
      ];
      text = ''
        set -euo pipefail

        IDENTITY=""
        OUTPUT_PATH="${defaultOutput}"
        RAW_OUTPUT=""
        IMAGE_DIR=""
        PRIVILEGED=0

        while [ "$#" -gt 0 ]; do
          case "$1" in
            --identity)
              IDENTITY="$2"
              shift 2
              ;;
            --output)
              OUTPUT_PATH="$2"
              shift 2
              ;;
            --raw-output)
              RAW_OUTPUT="$2"
              shift 2
              ;;
            --_image-dir)
              IMAGE_DIR="$2"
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

        cleanup() {
          set +e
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
          echo "==> Wrote ready-to-flash raw image to $RAW_OUTPUT"
          exit 0
        fi

        mkdir -p "$(dirname "$OUTPUT_PATH")"
        ${
          if mode == "libvirt-qcow2" then
            ''
              echo "==> Converting raw image to QCOW2..."
              qemu-img convert -f raw -O qcow2 "$WORKDIR/disk1.raw" "''${OUTPUT_PATH}.tmp"

              if [ "$OUTPUT_PATH" = "${defaultOutput}" ]; then
                if virsh -c qemu:///system domstate "${libvirtDomain}" 2>/dev/null | grep -qx running; then
                  echo "==> Stopping running domain ${libvirtDomain} for atomic disk swap..."
                  virsh -c qemu:///system destroy "${libvirtDomain}"
                fi
                mv "''${OUTPUT_PATH}.tmp" "$OUTPUT_PATH"
                echo "==> Starting ${libvirtDomain}..."
                if systemctl list-unit-files "${libvirtDomain}-vm.service" >/dev/null 2>&1; then
                  systemctl restart "${libvirtDomain}-vm.service"
                else
                  virsh -c qemu:///system start "${libvirtDomain}"
                fi
              else
                mv "''${OUTPUT_PATH}.tmp" "$OUTPUT_PATH"
              fi
              echo "==> Provisioned ${flakeAttr} at $OUTPUT_PATH"
            ''
          else if mode == "raw-zst" then
            ''
              echo "==> Compressing raw image with zstd..."
              zstd -T0 -6 "$WORKDIR/disk1.raw" -o "''${OUTPUT_PATH}.tmp"
              mv "''${OUTPUT_PATH}.tmp" "$OUTPUT_PATH"
              echo "==> Wrote ready-to-flash image to $OUTPUT_PATH"
              echo "    Flash in rescue mode: zstdcat $OUTPUT_PATH | ssh root@<rescue-ip> 'dd of=/dev/sda bs=4M status=progress conv=fsync'"
            ''
          else
            throw "Unsupported mode '${mode}' in mkDiskoProvisionApp"
        }
      '';
    };

  provisionShire = mkDiskoProvisionApp {
    name = "provision-shire";
    flakeAttr = "shire";
    hostKeyAgeFile = ../secrets/host-keys/shire/ssh_host_ed25519_key.age;
    mode = "libvirt-qcow2";
    libvirtDomain = "shire";
    defaultOutput = "/var/lib/libvirt/images/shire.qcow2";
  };

  provisionSauron = mkDiskoProvisionApp {
    name = "provision-sauron";
    flakeAttr = "sauron";
    hostKeyAgeFile = ../secrets/host-keys/sauron/ssh_host_ed25519_key.age;
    mode = "raw-zst";
    libvirtDomain = null;
    defaultOutput = "./sauron.raw.zst";
  };
in
mkFlakeModule { } {
  x86_64-linux = {
    artifacts = {
      type = "app";
      program = "${nixos-artifacts-agenix.packages.x86_64-linux.default}/bin/artifacts";
    };
    deploy-sauron = {
      type = "app";
      program = "${deploySauron}/bin/deploy-sauron";
    };
    deploy-shire = {
      type = "app";
      program = "${deployShire}/bin/deploy-shire";
    };
    provision-shire = {
      type = "app";
      program = "${provisionShire}/bin/provision-shire";
    };
    provision-sauron = {
      type = "app";
      program = "${provisionSauron}/bin/provision-sauron";
    };
    plan = {
      type = "app";
      program = "${flake.gameservers.plan}/bin/plan";
    };
    apply = {
      type = "app";
      program = "${flake.gameservers.apply}/bin/apply";
    };
    destroy = {
      type = "app";
      program = "${flake.gameservers.destroy}/bin/destroy";
    };
    build-palworld-image = {
      type = "app";
      program = "${flake.gameservers.buildPalworldImage}/bin/build-palworld-image";
    };
    onehost = {
      type = "app";
      program = "${flake.packages.x86_64-linux.onehost}/bin/onehost";
    };
    onehost-plan = {
      type = "app";
      program = "${onehostApps.plan}/bin/onehost-plan";
    };
    onehost-apply = {
      type = "app";
      program = "${onehostApps.apply}/bin/onehost-apply";
    };
    onehost-destroy = {
      type = "app";
      program = "${onehostApps.destroy}/bin/onehost-destroy";
    };
    onehost-backup = {
      type = "app";
      program = "${onehostApps.backup}/bin/onehost-backup";
    };
    onehost-restore = {
      type = "app";
      program = "${onehostApps.restore}/bin/onehost-restore";
    };
    onehost-status = {
      type = "app";
      program = "${onehostApps.status}/bin/onehost-status";
    };
    onehost-build-image = {
      type = "app";
      program = "${onehostApps.buildImage}/bin/onehost-build-image";
    };
    default = {
      type = "app";
      program = "${flake.gameservers.apply}/bin/apply";
    };
  };
}
