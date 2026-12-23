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
  firmware = super.hardware.firmware;
  storage = flake.realm.storage;
  onehostState = storage.stateDir "onehost";
  onehostArchive = storage.archiveDir "onehost";
  onehostPkg = flake.packages.x86_64-linux.onehost;
  virtioWinIso = self.packages.virtio-win;

  # Derive OEMDRV flavor builds directly from the declared instance images,
  # failing immediately if two instances reuse a flavor name with different specs.
  oemdrvFlavorSpecs = lib.foldl' (
    acc: cfg:
    let
      spec = {
        inherit (cfg.image) flavor edition language;
      };
    in
    if builtins.hasAttr spec.flavor acc then
      assert lib.assertMsg (acc.${spec.flavor} == spec)
        "Conflicting OEMDRV flavor '${spec.flavor}': instances declare incompatible edition/language specs";
      acc
    else
      acc // { ${spec.flavor} = spec; }
  ) { } (builtins.attrValues instances);

  flavorExtraIsos = {
    virtio = "${virtioWinIso}";
  };

  oemdrvFlavors = lib.mapAttrs (
    _name: spec:
    self.iso.mkOemdrv (
      spec
      // {
        extraIsoKeys = builtins.attrNames flavorExtraIsos;
      }
    )
  ) oemdrvFlavorSpecs;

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

  # Stage 1 ISO revisions (versioned independently from Stage 2 instance image revisions)
  declaredIsos = [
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

  isoKey = item: "${item.uup_id}/${item.edition}/${item.language}";
  declaredIsoKeys = map isoKey declaredIsos;
  missingInstanceIsoKeys = builtins.filter (key: !(builtins.elem key declaredIsoKeys)) (
    map (cfg: isoKey cfg.image) (builtins.attrValues instances)
  );

  manifest =
    assert lib.assertMsg (missingInstanceIsoKeys == [ ])
      "Instance(s) reference undeclared Stage 1 ISO release tuple(s): ${lib.concatStringsSep ", " missingInstanceIsoKeys}";
    {
      "$schema" = "https://middle-earth.internal/schemas/onehost.v1.json";
      version = "1.0";
      storage = {
        depot_store_dir = "${onehostState}/store";
        depot_iso_dir = "${onehostArchive}/iso";
        depot_backup_dir = "${onehostState}/backup";
        nvram_dir = firmware.nvramDir;
        nvram_template = firmware.nvramTemplate;
        ovmf_code = firmware.ovmfSecureCode;
      };
      isos = declaredIsos;
      flavors = lib.mapAttrs (_name: oemdrv: {
        oemdrv_path = "${oemdrv}";
        extra_isos = flavorExtraIsos;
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
      runtimeInputs = [ onehostPkg ];
      text = ''
        for arg in "$@"; do
          if [ "$arg" = "-h" ] || [ "$arg" = "--help" ]; then
            exec ${onehostPkg}/bin/onehost ${cmd} --help
          fi
        done
        if [ "$(id -u)" -ne 0 ]; then
          exec sudo "$0" "$@"
        fi
        exec ${onehostPkg}/bin/onehost ${cmd} --manifest "${manifestJson}" "$@"
      '';
    };

  backupApp = pkgs.writeShellApplication {
    name = "onehost-backup";
    runtimeInputs = [ onehostPkg ];
    text = ''
      for arg in "$@"; do
        if [ "$arg" = "-h" ] || [ "$arg" = "--help" ]; then
          exec ${onehostPkg}/bin/onehost backup --help
        fi
      done

      if [ "$(id -u)" -ne 0 ]; then
        exec sudo "$0" "$@"
      fi

      POSITIONAL=()
      EXTRA_ARGS=()
      EXPECT_VAL=0
      for arg in "$@"; do
        if [ "$EXPECT_VAL" -eq 1 ]; then
          EXTRA_ARGS+=("$arg")
          EXPECT_VAL=0
          continue
        fi
        case "$arg" in
          -t|--target-dir|-m|--manifest)
            EXTRA_ARGS+=("$arg")
            EXPECT_VAL=1
            ;;
          --target-dir=*|--manifest=*|-*)
            EXTRA_ARGS+=("$arg")
            ;;
          *)
            POSITIONAL+=("$arg")
            ;;
        esac
      done

      if [ "''${#POSITIONAL[@]}" -eq 0 ] || { [ "''${#POSITIONAL[@]}" -eq 1 ] && [ "''${POSITIONAL[0]}" = "all" ]; }; then
        for arg in "''${EXTRA_ARGS[@]}"; do
          case "$arg" in
            -t|--target-dir|--target-dir=*)
              echo "[ERROR] --target-dir cannot be used when backing up all instances; specify a single instance name." >&2
              exit 1
              ;;
          esac
        done
        STATUS=0
        ${lib.concatStringsSep "\n" (
          map (instanceName: ''
            echo "==> Backing up instance ${instanceName}..."
            if ! ${onehostPkg}/bin/onehost backup --manifest "${manifestJson}" "${instanceName}" "''${EXTRA_ARGS[@]}"; then
              echo "[ERROR] Backup failed for instance: ${instanceName}" >&2
              STATUS=1
            fi
          '') (builtins.attrNames instances)
        )}
        exit "$STATUS"
      else
        exec ${onehostPkg}/bin/onehost backup --manifest "${manifestJson}" "$@"
      fi
    '';
  };
in
mkFlakeModule
  {
    private = [
      ./iso.nix
      ./packages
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
