{
  mkFlakeModule,
  super,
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
    storage = flake.realm.storage;

    mkResticBackup =
      {
        name,
        repoSubpath,
        srcDir,
        timerConfig,
        pruneOpts,
      }:
      let
        snapDir = storage.resticSnapshotDir name;
      in
      {
        repository = "rclone:gdrive:backups/gandalf/state/${repoSubpath}";
        rcloneConfigFile = config.artifacts.store.rclone-backup.files.config.path;
        passwordFile = config.artifacts.store.restic-backup.files.password.path;
        paths = [ snapDir ];
        inherit timerConfig pruneOpts;
        exclude = [
          "*.tmp"
          ".*.tmp"
        ];
        initialize = true;
        extraOptions = [
          "rclone.program=${pkgs.rclone}/bin/rclone"
        ];
        extraBackupArgs = [ "--ignore-inode" ];
        backupPrepareCommand = ''
          ${pkgs.coreutils}/bin/install -m 0600 "${config.artifacts.store.rclone-backup.files.config.path}" "/run/restic-backups-${name}/rclone.conf"
          if [ -e "${snapDir}" ]; then
            ${pkgs.btrfs-progs}/bin/btrfs subvolume delete "${snapDir}"
          fi
          ${pkgs.btrfs-progs}/bin/btrfs subvolume snapshot -r "${srcDir}" "${snapDir}"
        '';
        backupCleanupCommand = ''
          if [ -e "${snapDir}" ]; then
            ${pkgs.btrfs-progs}/bin/btrfs subvolume delete "${snapDir}"
          fi
        '';
      };

    onehostPkg = flake.packages.${pkgs.stdenv.hostPlatform.system}.onehost;
    onehostManifest = super.virtualization.onehost.manifest;
    onehostKeepLast = 2;
    onehostInstances = builtins.sort builtins.lessThan (
      builtins.attrNames super.virtualization.instances
    );
    gameserverInstances = builtins.sort builtins.lessThan flake.realm.gameservers.instanceNames;

    onehostBackupRunner = pkgs.writeShellApplication {
      name = "onehost-backup-instance";
      runtimeInputs = [
        onehostPkg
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
        MANIFEST=${lib.escapeShellArg (toString onehostManifest)}
        BACKUP_ROOT="$(jq -er '.storage.depot_backup_dir // empty' "$MANIFEST")"
        if [ -z "$BACKUP_ROOT" ]; then
          echo "[ERROR] Missing storage.depot_backup_dir in manifest: $MANIFEST" >&2
          exit 1
        fi

        echo "==> Backing up onehost instance: $INSTANCE"
        onehost backup "$INSTANCE" --manifest "$MANIFEST"

        INSTANCE_DIR="$BACKUP_ROOT/$INSTANCE"
        if [ -d "$INSTANCE_DIR" ]; then
          BACKUPS=()
          mapfile -t BACKUPS < <(
            find "$INSTANCE_DIR" -mindepth 2 -maxdepth 2 -type f -name manifest.json -printf '%h\n' \
              | LC_ALL=C sort -r
          )
          TOTAL="''${#BACKUPS[@]}"
          for ((IDX = ${toString onehostKeepLast}; IDX < TOTAL; IDX++)); do
            echo "--> Pruning old backup: ''${BACKUPS[$IDX]}"
            rm -rf -- "''${BACKUPS[$IDX]}"
          done
        fi
      '';
    };

    archiveSyncRunner = pkgs.writeShellApplication {
      name = "rclone-archive-sync";
      runtimeInputs = [
        pkgs.coreutils
        pkgs.gnugrep
        pkgs.rclone
      ];
      text = ''
        CONF="''${RUNTIME_DIRECTORY}/rclone.conf"
        install -m 0600 /dev/null "$CONF"
        {
          cat "${config.artifacts.store.rclone-backup.files.config.path}"
          printf '\n'
          cat "${config.artifacts.store.rclone-archive-crypt.files.config.path}"
        } > "$CONF"

        TODAY="$(date -u +%F)"
        echo "==> Syncing ${storage.archive} to gdrive-archive-crypt:current (trash: $TODAY)..."
        rclone --config "$CONF" sync "${storage.archive}" gdrive-archive-crypt:current \
          --backup-dir "gdrive-archive-crypt:trash/$TODAY" \
          --fast-list \
          --transfers 2 \
          --tpslimit 2 \
          --drive-chunk-size 64M

        if rclone --config "$CONF" lsf gdrive-archive-crypt: --dirs-only | grep -qx 'trash/'; then
          echo "==> Pruning archive trash older than 30 days..."
          rclone --config "$CONF" delete gdrive-archive-crypt:trash \
            --min-age 30d \
            --rmdirs \
            --tpslimit 2
        fi
      '';
    };
  in
  {
    artifacts.store.rclone-backup = {
      prompts = {
        client_id.description = "Google Drive OAuth Client ID";
        client_secret.description = "Google Drive OAuth Client Secret";
        token.description = "Google Drive OAuth Token JSON";
      };
      generator = pkgs.writeShellScript "gen-rclone-config" ''
        export PATH="${pkgs.coreutils}/bin:$PATH"

        CLIENT_ID="$(tr -d '\r\n ' < "$prompts/client_id")"
        CLIENT_SECRET="$(tr -d '\r\n ' < "$prompts/client_secret")"

        printf '[gdrive]\ntype = drive\nscope = drive\nclient_id = %s\nclient_secret = %s\ntoken = ' \
          "$CLIENT_ID" "$CLIENT_SECRET" > "$out/config"
        cat "$prompts/token" >> "$out/config"
        printf '\n' >> "$out/config"
      '';
      files.config = {
        owner = "root";
        group = "root";
        mode = "0600";
      };
    };

    artifacts.store.restic-backup = {
      prompts.password.description = "Enter Restic repository password (or press Enter to auto-generate random 32-char password)";
      generator = pkgs.writeShellScript "gen-restic-password" ''
        PASS="$(tr -d '\r\n' < "$prompts/password")"
        if [ -n "$PASS" ]; then
          echo "$PASS" > "$out/password"
        else
          ${pkgs.pwgen}/bin/pwgen -s 32 1 > "$out/password"
        fi
      '';
      files.password = {
        owner = "root";
        group = "root";
        mode = "0400";
      };
    };

    artifacts.store.rclone-archive-crypt = {
      prompts = {
        password.description = "Enter rclone crypt password for ${storage.archive} (or press Enter to auto-generate 32-char secret)";
        salt.description = "Enter rclone crypt salt for ${storage.archive} (or press Enter to auto-generate 32-char secret)";
      };
      generator = pkgs.writeShellScript "gen-rclone-archive-crypt" ''
        export PATH="${
          lib.makeBinPath [
            pkgs.coreutils
            pkgs.pwgen
            pkgs.rclone
          ]
        }:$PATH"

        PASS="$(tr -d '\r\n' < "$prompts/password")"
        if [ -z "$PASS" ]; then
          PASS="$(pwgen -s 32 1)"
        fi

        SALT="$(tr -d '\r\n' < "$prompts/salt")"
        if [ -z "$SALT" ]; then
          SALT="$(pwgen -s 32 1)"
        fi

        OBSCURED_PASS="$(printf '%s' "$PASS" | RCLONE_CONFIG=/dev/null rclone obscure -)"
        OBSCURED_SALT="$(printf '%s' "$SALT" | RCLONE_CONFIG=/dev/null rclone obscure -)"

        printf '[gdrive-archive-crypt]\ntype = crypt\nremote = gdrive:backups/gandalf/archive\nfilename_encryption = standard\ndirectory_name_encryption = true\npassword = %s\npassword2 = %s\n' \
          "$OBSCURED_PASS" "$OBSCURED_SALT" > "$out/config"
      '';
      files.config = {
        owner = "root";
        group = "root";
        mode = "0400";
      };
    };

    services.restic.backups =
      builtins.listToAttrs (
        map (
          name:
          lib.nameValuePair "onehost-${name}" (mkResticBackup {
            name = "onehost-${name}";
            repoSubpath = "onehost/${name}";
            srcDir = "${storage.stateDir "onehost"}/backup/${name}";
            timerConfig = null;
            pruneOpts = [
              "--keep-daily 3"
              "--keep-weekly 3"
              "--keep-monthly 2"
            ];
          })
        ) onehostInstances
        ++ map (
          name:
          lib.nameValuePair "gameservers-${name}" (mkResticBackup {
            name = "gameservers-${name}";
            repoSubpath = "gameservers/${name}";
            srcDir = "${storage.stateDir "gameservers"}/saves/${name}";
            timerConfig = {
              OnCalendar = "00/6:45";
              Persistent = true;
            };
            pruneOpts = [
              "--keep-hourly 8"
              "--keep-daily 14"
              "--keep-weekly 8"
              "--keep-monthly 12"
            ];
          })
        ) gameserverInstances
      )
      // {
        onehost-store = mkResticBackup {
          name = "onehost-store";
          repoSubpath = "onehost/store";
          srcDir = "${storage.stateDir "onehost"}/store";
          timerConfig = {
            OnCalendar = "02:30";
            Persistent = true;
          };
          pruneOpts = [
            "--keep-daily 7"
            "--keep-weekly 4"
            "--keep-monthly 6"
          ];
        };

        samba = mkResticBackup {
          name = "samba";
          repoSubpath = "samba";
          srcDir = storage.stateDir "samba";
          timerConfig = {
            OnCalendar = "03:00";
            Persistent = true;
          };
          pruneOpts = [
            "--keep-daily 7"
            "--keep-weekly 4"
            "--keep-monthly 12"
          ];
        };

        tofu = mkResticBackup {
          name = "tofu";
          repoSubpath = "tofu";
          srcDir = storage.stateDir "tofu";
          timerConfig = {
            OnCalendar = "03:30";
            Persistent = true;
          };
          pruneOpts = [
            "--keep-daily 7"
            "--keep-weekly 4"
            "--keep-monthly 12"
          ];
        };
      };

    systemd.services =
      let
        mkSnapshotResticUnit =
          {
            name,
            extraAfter,
          }:
          {
            after = [ "data-state-setup.service" ] ++ extraAfter;
            wants = [ "data-state-setup.service" ];
            environment.RCLONE_CONFIG = lib.mkForce "/run/restic-backups-${name}/rclone.conf";
            path = [
              pkgs.rclone
              pkgs.btrfs-progs
            ];
            unitConfig = {
              RequiresMountsFor = [
                storage.state
                storage.snapshots
              ];
              ConditionPathIsMountPoint = [
                storage.state
                storage.snapshots
              ];
            };
          };

        onehostBackupUnits = map (name: "onehost-backup-${name}.service") onehostInstances;
        onehostResticUnits = map (name: "restic-backups-onehost-${name}.service") onehostInstances;
      in
      builtins.listToAttrs (
        lib.imap0 (
          idx: name:
          let
            prevService =
              lib.optional (idx > 0)
                "onehost-backup-${builtins.elemAt onehostInstances (idx - 1)}.service";
          in
          lib.nameValuePair "onehost-backup-${name}" {
            description = "Scheduled thin backup for onehost instance ${name}";
            after = [
              "libvirtd.service"
              "data-state-setup.service"
            ]
            ++ prevService;
            wants = [
              "libvirtd.service"
              "data-state-setup.service"
            ];
            onSuccess = [ "restic-backups-onehost-${name}.service" ];
            unitConfig = {
              RequiresMountsFor = [ storage.state ];
              ConditionPathIsMountPoint = storage.state;
            };
            serviceConfig = {
              Type = "oneshot";
              User = "root";
              ExecStart = "${onehostBackupRunner}/bin/onehost-backup-instance ${lib.escapeShellArg name}";
            };
          }
        ) onehostInstances
        ++ lib.imap0 (
          idx: name:
          let
            prevRestic =
              lib.optional (idx > 0)
                "restic-backups-onehost-${builtins.elemAt onehostInstances (idx - 1)}.service";
          in
          lib.nameValuePair "restic-backups-onehost-${name}" (mkSnapshotResticUnit {
            name = "onehost-${name}";
            extraAfter = prevRestic;
          })
        ) onehostInstances
        ++ lib.imap0 (
          idx: name:
          let
            prevRestic =
              lib.optional (idx > 0)
                "restic-backups-gameservers-${builtins.elemAt gameserverInstances (idx - 1)}.service";
          in
          lib.nameValuePair "restic-backups-gameservers-${name}" (mkSnapshotResticUnit {
            name = "gameservers-${name}";
            extraAfter = prevRestic;
          })
        ) gameserverInstances
      )
      // {
        restic-backups-onehost-store = mkSnapshotResticUnit {
          name = "onehost-store";
          extraAfter = onehostBackupUnits ++ onehostResticUnits;
        };
        restic-backups-samba = mkSnapshotResticUnit {
          name = "samba";
          extraAfter = [ ];
        };
        restic-backups-tofu = mkSnapshotResticUnit {
          name = "tofu";
          extraAfter = [ ];
        };

        rclone-archive-sync = {
          description = "Encrypted rclone sync of ${storage.archive} to Google Drive with 30-day trash";
          after = [ "data-archive-setup.service" ];
          wants = [ "data-archive-setup.service" ];
          unitConfig = {
            RequiresMountsFor = [ storage.archive ];
            ConditionPathIsMountPoint = storage.archive;
          };
          serviceConfig = {
            Type = "oneshot";
            User = "root";
            RuntimeDirectory = "rclone-archive-sync";
            RuntimeDirectoryMode = "0700";
            ExecStart = "${archiveSyncRunner}/bin/rclone-archive-sync";
          };
        };
      };

    systemd.timers =
      builtins.listToAttrs (
        map (
          name:
          lib.nameValuePair "onehost-backup-${name}" {
            description = "Scheduled backup timer for onehost instance ${name}";
            wantedBy = [ "timers.target" ];
            timerConfig = {
              OnCalendar = "01:00";
              Persistent = true;
            };
          }
        ) onehostInstances
      )
      // {
        rclone-archive-sync = {
          description = "Daily encrypted off-site sync timer for ${storage.archive}";
          wantedBy = [ "timers.target" ];
          timerConfig = {
            OnCalendar = "04:00";
            Persistent = true;
          };
        };
      };
  }
)
