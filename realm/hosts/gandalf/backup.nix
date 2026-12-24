{
  mkFlakeModule,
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

    mkServiceResticBackup =
      {
        service,
        timerConfig,
        pruneOpts,
        snapshot,
      }:
      let
        srcDir = storage.stateDir service;
        snapDir = storage.resticSnapshotDir service;
      in
      {
        repository = "rclone:gdrive:backups/gandalf/state/${service}";
        rcloneConfigFile = config.artifacts.store.rclone-backup.files.config.path;
        passwordFile = config.artifacts.store.restic-backup.files.password.path;
        paths = [ (if snapshot then snapDir else srcDir) ];
        inherit timerConfig pruneOpts;
        exclude = [
          "*.tmp"
          ".*.tmp"
        ];
        initialize = true;
        extraOptions = [
          "rclone.program=${pkgs.rclone}/bin/rclone"
        ];
      }
      // lib.optionalAttrs snapshot {
        extraBackupArgs = [ "--ignore-inode" ];
        backupPrepareCommand = ''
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

    services.restic.backups = {
      onehost = mkServiceResticBackup {
        service = "onehost";
        snapshot = true;
        timerConfig = null;
        pruneOpts = [
          "--keep-daily 3"
          "--keep-weekly 3"
          "--keep-monthly 2"
        ];
      };

      gameservers = mkServiceResticBackup {
        service = "gameservers";
        snapshot = true;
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
      };

      samba = mkServiceResticBackup {
        service = "samba";
        snapshot = true;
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

      tofu = mkServiceResticBackup {
        service = "tofu";
        snapshot = true;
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
        onehostInstances = config.services.onehost.backup.instances;
        onehostBackupUnits = map (name: "onehost-backup-${name}.service") onehostInstances;
        mkSnapshotResticUnit = extraAfter: {
          after = [ "data-state-setup.service" ] ++ extraAfter;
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
      in
      builtins.listToAttrs (
        map (
          name:
          lib.nameValuePair "onehost-backup-${name}" {
            after = [ "data-state-setup.service" ];
            onSuccess = [ "restic-backups-onehost.service" ];
            unitConfig = {
              RequiresMountsFor = [ storage.state ];
              ConditionPathIsMountPoint = storage.state;
            };
          }
        ) onehostInstances
      )
      // {
        restic-backups-onehost = mkSnapshotResticUnit onehostBackupUnits;
        restic-backups-gameservers = mkSnapshotResticUnit [ ];
        restic-backups-samba = mkSnapshotResticUnit [ ];
        restic-backups-tofu = mkSnapshotResticUnit [ ];

        rclone-archive-sync = {
          description = "Encrypted rclone sync of ${storage.archive} to Google Drive with 30-day trash";
          after = [ "data-archive-setup.service" ];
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

    systemd.timers.rclone-archive-sync = {
      description = "Daily encrypted off-site sync timer for ${storage.archive}";
      wantedBy = [ "timers.target" ];
      timerConfig = {
        OnCalendar = "04:00";
        Persistent = true;
      };
    };
  }
)
