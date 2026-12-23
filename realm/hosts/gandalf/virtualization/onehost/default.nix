{
  mkFlakeModule,
  self,
  super,
  flake,
  nixpkgs,
  ...
}:
let
  system = "x86_64-linux";
  pkgs = nixpkgs.legacyPackages.${system};
  lib = pkgs.lib;

  instances = super.instances;
  storage = flake.realm.storage;
  onehostState = storage.stateDir "onehost";
  onehostArchive = storage.archiveDir "onehost";
  onehostPkg = flake.packages.x86_64-linux.onehost;
  virtioWinIso = flake.packages.x86_64-linux.virtio-win;

  # Derive OEMDRV flavor builds directly from the declared instance images.
  oemdrvFlavors = builtins.listToAttrs (
    map (
      cfg:
      lib.nameValuePair cfg.image.flavor (
        self.iso.mkOemdrv {
          inherit (cfg.image) flavor edition language;
        }
      )
    ) (builtins.attrValues instances)
  );

  templateXmls = lib.mapAttrs (
    name: cfg:
    let
      seedIso = self.seed.mkSeedIso {
        inherit name;
        inherit (cfg) uuid;
        inherit (cfg.cloudInit)
          hostname
          localPackages
          chocoPackages
          userData
          networkConfig
          ;
      };
    in
    self.domain-xml.mkDomainVFIOTemplateXml {
      inherit name seedIso;
      inherit (cfg)
        uuid
        mac
        kvmfr
        spicePort
        vfFunction
        memory
        cpus
        cpuThreadsPerCore
        vcpuPins
        emulatorCpuset
        ;
    }
  ) instances;

  manifest = {
    "$schema" = "https://middle-earth.internal/schemas/onehost.v1.json";
    version = "1.0";
    storage = {
      depot_store_dir = "${onehostState}/store";
      depot_iso_dir = "${onehostArchive}/iso";
      depot_backup_dir = "${onehostState}/backup";
      nvram_dir = "/var/lib/libvirt/qemu/nvram";
      nvram_template = "/run/libvirt/nix-ovmf/edk2-i386-vars.fd";
      ovmf_code = "/run/libvirt/nix-ovmf/edk2-x86_64-secure-code.fd";
    };
    # Stage 1 ISO revisions (versioned independently from Stage 2 instance image revisions)
    isos = [
      {
        uup_id = "bab760b5-2105-4bd9-ab02-ea89b4f03f2e";
        edition = "professional";
        language = "en-us";
        revision = 1;
      }
      {
        uup_id = "bab760b5-2105-4bd9-ab02-ea89b4f03f2e";
        edition = "professional";
        language = "ja-jp";
        revision = 1;
      }
    ];
    flavors = lib.mapAttrs (_name: oemdrv: {
      oemdrv_path = "${oemdrv}";
      extra_isos = {
        virtio = "${virtioWinIso}";
      };
    }) oemdrvFlavors;
    instances = lib.mapAttrs (name: cfg: {
      uuid = cfg.uuid;
      template_xml = "${templateXmls.${name}}";
      image = cfg.image;
      pool = cfg.pool;
    }) instances;
  };

  manifestJson = pkgs.writeText "onehost.json" (builtins.toJSON manifest);

  makeOnehostApp =
    name: cmd:
    pkgs.writeShellApplication {
      inherit name;
      runtimeInputs = [
        onehostPkg
        pkgs.libvirt
        pkgs.qemu_kvm
      ];
      text = ''
        if [ "$(id -u)" -ne 0 ]; then
          exec sudo "$0" "$@"
        fi
        exec ${onehostPkg}/bin/onehost ${cmd} --manifest "${manifestJson}" "$@"
      '';
    };

  backupApp = pkgs.writeShellApplication {
    name = "onehost-backup";
    runtimeInputs = [
      onehostPkg
      pkgs.libvirt
      pkgs.qemu_kvm
    ];
    text = ''
      if [ "$(id -u)" -ne 0 ]; then
        exec sudo "$0" "$@"
      fi

      if [ "$#" -eq 0 ] || [ "$1" = "all" ] || [[ "$1" == -* ]]; then
        EXTRA_ARGS=("$@")
        if [ "$#" -gt 0 ] && [ "$1" = "all" ]; then
          EXTRA_ARGS=("''${@:2}")
        fi
        STATUS=0
        ${lib.concatStringsSep "\n" (
          map (instanceName: ''
            echo "==> Backing up instance ${instanceName}..."
            if ! ${onehostPkg}/bin/onehost backup "${instanceName}" --manifest "${manifestJson}" "''${EXTRA_ARGS[@]}"; then
              echo "[ERROR] Backup failed for instance: ${instanceName}" >&2
              STATUS=1
            fi
          '') (builtins.attrNames instances)
        )}
        exit "$STATUS"
      else
        exec ${onehostPkg}/bin/onehost backup "$@" --manifest "${manifestJson}"
      fi
    '';
  };
in
mkFlakeModule
  {
    private = [
      ./iso.nix
      ./seed.nix
      ./domain-xml.nix
    ];
  }
  {
    manifest = manifestJson;
    apps = {
      plan = makeOnehostApp "onehost-plan" "plan";
      apply = makeOnehostApp "onehost-apply" "apply";
      destroy = makeOnehostApp "onehost-destroy" "destroy";
      backup = backupApp;
      restore = makeOnehostApp "onehost-restore" "restore";
      status = makeOnehostApp "onehost-status" "status";
      buildImage = makeOnehostApp "onehost-build-image" "image build";
    };
  }
