{
  mkFlakeModule,
  flake,
  ...
}:
mkFlakeModule.withNixosModule { } (
  {
    pkgs,
    config,
    ...
  }:
  let
    lanBridge = flake.realm.network.subnets.lan.bridge;
    storage = flake.realm.storage;
    sambaState = storage.stateDir "samba";
    tarberdShare = "${sambaState}/tarberd";
  in
  {
    middle-earth.storage.stateTmpfiles = [
      "v ${sambaState} 0755 root root -"
      "d ${tarberdShare} 0775 tarberd users -"
    ];

    artifacts.store.samba-tarberd = {
      prompts.password.description = "Enter Samba password for user tarberd (or press Enter to auto-generate)";
      generator = pkgs.writeShellScript "gen-samba-tarberd-password" ''
        PASS="$(tr -d '\r\n' < "$prompts/password")"
        if [ -n "$PASS" ]; then
          printf '%s\n' "$PASS" > "$out/password"
        else
          ${pkgs.pwgen}/bin/pwgen -s 24 1 > "$out/password"
        fi
      '';
      files.password = {
        owner = "root";
        group = "root";
        mode = "0400";
      };
    };

    services.samba = {
      enable = true;
      openFirewall = false; # Managed declaratively via firewalld in network.nix
      nmbd.enable = false; # NetBIOS disabled; modern SMB3 over TCP 445 only
      winbindd.enable = false; # Standalone server (no Active Directory domain)
      settings = {
        global = {
          "workgroup" = "WORKGROUP";
          "server string" = "gandalf";
          "netbios name" = "GANDALF";
          "security" = "user";
          "map to guest" = "never";
          "server min protocol" = "SMB3";
          "server smb encrypt" = "desired";
          "server multi channel support" = "no";
          "interfaces" = "lo ${lanBridge}";
          "bind interfaces only" = "yes";
          "disable netbios" = "yes";
          "smb ports" = "445";
          "load printers" = "no";
          "printing" = "bsd";
          "printcap name" = "/dev/null";
          "disable spoolss" = "yes";
        };
        tarberd = {
          "path" = tarberdShare;
          "browseable" = "yes";
          "read only" = "no";
          "guest ok" = "no";
          "valid users" = "tarberd";
          "force user" = "tarberd";
          "force group" = "users";
          "create mask" = "0664";
          "directory mask" = "0775";
          "acl allow execute always" = "yes";
          "vfs objects" = "btrfs";
        };
      };
    };

    services.samba-wsdd = {
      enable = true;
      openFirewall = false; # Managed declaratively via firewalld in network.nix
      workgroup = "WORKGROUP";
      hostname = "GANDALF";
      discovery = true;
      extraOptions = [
        "-i"
        lanBridge
      ];
    };

    systemd.services.samba-setup-users = {
      description = "Provision declarative Samba user password from artifacts store";
      after = [ "local-fs.target" ];
      before = [ "samba-smbd.service" ];
      requiredBy = [ "samba-smbd.service" ];
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
      };
      script = ''
        PASS_FILE="${config.artifacts.store.samba-tarberd.files.password.path}"
        if [ ! -r "$PASS_FILE" ]; then
          echo "[ERROR] Samba password file is missing or unreadable: $PASS_FILE" >&2
          exit 1
        fi
        ${pkgs.coreutils}/bin/mkdir -p /var/lib/samba/private
        PASS="$(${pkgs.coreutils}/bin/tr -d '\r\n' < "$PASS_FILE")"
        printf '%s\n%s\n' "$PASS" "$PASS" | ${pkgs.samba}/bin/smbpasswd -a -s tarberd
      '';
    };

    systemd.services.samba-smbd = {
      after = [ "data-state-setup.service" ];
      wants = [ "data-state-setup.service" ];
      unitConfig = {
        RequiresMountsFor = [ storage.state ];
        ConditionPathIsMountPoint = storage.state;
      };
    };
  }
)
