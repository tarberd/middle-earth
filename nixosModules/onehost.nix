{
  mkFlakeModule,
  flake,
  ...
}:
mkFlakeModule.withNixosModule { } (
  {
    config,
    lib,
    pkgs,
    ...
  }:
  let
    defaultPackage = flake.packages.${pkgs.stdenv.hostPlatform.system}.onehost;
    onehostCfg = config.services.onehost;
    cfg = onehostCfg.backup;

    extraFlags =
      lib.optional cfg.crashConsistent "--crash-consistent"
      ++ lib.optional (!cfg.compress) "--no-compress";

    extraFlagsStr = lib.escapeShellArgs extraFlags;

    backupRunner = pkgs.writeShellApplication {
      name = "onehost-backup-instance";
      runtimeInputs = [
        cfg.package
        pkgs.coreutils
        pkgs.findutils
        pkgs.jq
      ];
      text = ''
        if [ "$#" -ne 1 ]; then
          echo "Usage: onehost-backup-instance <instance>" >&2
          exit 2
        fi
        INSTANCE="$1"
        MANIFEST=${lib.escapeShellArg (toString cfg.manifest)}
        ${
          if cfg.targetDir == null then
            ''
              BACKUP_ROOT="$(jq -er '.storage.depot_backup_dir // empty' "$MANIFEST")"
              if [ -z "$BACKUP_ROOT" ]; then
                echo "[ERROR] Missing storage.depot_backup_dir in manifest: $MANIFEST" >&2
                exit 1
              fi
            ''
          else
            ''
              BACKUP_ROOT=${lib.escapeShellArg (toString cfg.targetDir)}
            ''
        }
        ${lib.optionalString (cfg.keepLast != null) ''
          prune_old_backups() {
            local INSTANCE_DIR="$1"
            local KEEP="$2"
            [ -d "$INSTANCE_DIR" ] || return 0

            local BACKUPS=()
            mapfile -t BACKUPS < <(
              find "$INSTANCE_DIR" -mindepth 2 -maxdepth 2 -type f -name manifest.json -printf '%h\n' \
                | LC_ALL=C sort -r
            )

            local TOTAL="''${#BACKUPS[@]}"
            if [ "$TOTAL" -le "$KEEP" ]; then
              return 0
            fi

            local IDX
            for ((IDX = KEEP; IDX < TOTAL; IDX++)); do
              echo "--> Pruning old backup: ''${BACKUPS[$IDX]}"
              rm -rf -- "''${BACKUPS[$IDX]}"
            done
          }
        ''}

        echo "==> Backing up onehost instance: $INSTANCE"
        ${
          if cfg.targetDir == null then
            ''
              onehost backup "$INSTANCE" --manifest "$MANIFEST" ${extraFlagsStr}
            ''
          else
            ''
              TARGET_DIR="$BACKUP_ROOT/$INSTANCE/$(date -u +%Y-%m-%dT%H-%M-%SZ)"
              onehost backup "$INSTANCE" --manifest "$MANIFEST" --target-dir "$TARGET_DIR" ${extraFlagsStr}
            ''
        }
        ${lib.optionalString (cfg.keepLast != null) ''
          prune_old_backups "$BACKUP_ROOT/$INSTANCE" ${toString cfg.keepLast}
        ''}
      '';
    };

    sortedInstances = builtins.sort builtins.lessThan cfg.instances;

    mkInstanceService =
      idx: instanceName:
      let
        prevService =
          lib.optional (idx > 0)
            "onehost-backup-${builtins.elemAt sortedInstances (idx - 1)}.service";
      in
      lib.nameValuePair "onehost-backup-${instanceName}" {
        description = "Scheduled thin backup for onehost instance ${instanceName}";
        after = [ "libvirtd.service" ] ++ prevService;
        wants = [ "libvirtd.service" ];
        serviceConfig = {
          Type = "oneshot";
          User = "root";
          ExecStart = "${backupRunner}/bin/onehost-backup-instance ${lib.escapeShellArg instanceName}";
        };
      };

    mkInstanceTimer =
      instanceName:
      lib.nameValuePair "onehost-backup-${instanceName}" {
        description = "Scheduled backup timer for onehost instance ${instanceName}";
        wantedBy = [ "timers.target" ];
        timerConfig = {
          OnCalendar = cfg.onCalendar;
          Persistent = cfg.persistent;
        };
      };
  in
  {
    options.services.onehost = {
      enable = lib.mkEnableOption "onehost host runtime lockfile setup";

      backup = {
        enable = lib.mkEnableOption "scheduled thin backup service for onehost-managed VMs";

        package = lib.mkOption {
          type = lib.types.package;
          default = defaultPackage;
          description = "The onehost package used to perform VM backups.";
        };

        manifest = lib.mkOption {
          type = lib.types.path;
          description = "Path to the onehost.json declarative manifest.";
        };

        instances = lib.mkOption {
          type = lib.types.listOf lib.types.str;
          default = [ ];
          description = "Declared instance names to generate independent per-VM backup services and timers for.";
        };

        onCalendar = lib.mkOption {
          type = lib.types.str;
          default = "01:00";
          description = "systemd OnCalendar schedule expression for automated backups.";
        };

        persistent = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = "Whether missed backup runs should trigger immediately on next boot.";
        };

        crashConsistent = lib.mkOption {
          type = lib.types.bool;
          default = false;
          description = "Skip guest VSS quiescing and force crash-consistent snapshots.";
        };

        compress = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = "Enable zlib compression on exported thin backup archives.";
        };

        keepLast = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = 3;
          description = "Number of most recent local backup directories to retain per instance (null disables local pruning). Older backups are pruned only after a new backup succeeds.";
        };

        targetDir = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional base directory override for backup artifacts; defaults to depot_backup_dir from the manifest.";
        };
      };
    };

    config = lib.mkMerge [
      (lib.mkIf (onehostCfg.enable || cfg.enable) {
        systemd.tmpfiles.rules = [
          "d /run/lock/onehost 2775 root libvirtd -"
          "f /run/lock/onehost/onehost.lock 0660 root libvirtd -"
        ];
      })

      (lib.mkIf cfg.enable {
        assertions = [
          {
            assertion = cfg.instances != [ ];
            message = "services.onehost.backup.instances must be non-empty when scheduled backups are enabled";
          }
        ];

        systemd.services = builtins.listToAttrs (lib.imap0 mkInstanceService sortedInstances);
        systemd.timers = builtins.listToAttrs (map mkInstanceTimer sortedInstances);
      })
    ];
  }
)
