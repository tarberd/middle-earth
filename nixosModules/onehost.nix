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
      name = "onehost-backup-service";
      runtimeInputs = [
        cfg.package
        pkgs.coreutils
        pkgs.findutils
        pkgs.jq
      ];
      text = ''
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
        ${
          if cfg.instances == [ ] then
            ''
              mapfile -t INSTANCES < <(jq -r '.instances | keys[]' "$MANIFEST")
            ''
          else
            ''
              INSTANCES=(${lib.escapeShellArgs cfg.instances})
            ''
        }

        if [ "''${#INSTANCES[@]}" -eq 0 ]; then
          echo "No onehost instances declared to back up."
          exit 0
        fi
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

        STATUS=0
        for INSTANCE in "''${INSTANCES[@]}"; do
          echo "==> Backing up onehost instance: $INSTANCE"
          ${
            if cfg.targetDir == null then
              ''
                if onehost backup "$INSTANCE" --manifest "$MANIFEST" ${extraFlagsStr}; then
                  ${lib.optionalString (cfg.keepLast != null) ''
                    prune_old_backups "$BACKUP_ROOT/$INSTANCE" ${toString cfg.keepLast}
                  ''}
                else
                  echo "[ERROR] Backup failed for instance: $INSTANCE" >&2
                  STATUS=1
                fi
              ''
            else
              ''
                TARGET_DIR="$BACKUP_ROOT/$INSTANCE/$(date -u +%Y-%m-%dT%H-%M-%SZ)"
                if onehost backup "$INSTANCE" --manifest "$MANIFEST" --target-dir "$TARGET_DIR" ${extraFlagsStr}; then
                  ${lib.optionalString (cfg.keepLast != null) ''
                    prune_old_backups "$BACKUP_ROOT/$INSTANCE" ${toString cfg.keepLast}
                  ''}
                else
                  echo "[ERROR] Backup failed for instance: $INSTANCE" >&2
                  STATUS=1
                fi
              ''
          }
        done

        exit "$STATUS"
      '';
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
          description = "Instance names to back up. When empty, backs up every instance declared in the manifest.";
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
        systemd.services.onehost-backup = {
          description = "Scheduled thin backup for onehost-managed Libvirt VMs";
          after = [ "libvirtd.service" ];
          wants = [ "libvirtd.service" ];
          serviceConfig = {
            Type = "oneshot";
            User = "root";
            ExecStart = "${backupRunner}/bin/onehost-backup-service";
          };
        };

        systemd.timers.onehost-backup = {
          description = "Scheduled backup timer for onehost-managed Libvirt VMs";
          wantedBy = [ "timers.target" ];
          timerConfig = {
            OnCalendar = cfg.onCalendar;
            Persistent = cfg.persistent;
          };
        };
      })
    ];
  }
)
