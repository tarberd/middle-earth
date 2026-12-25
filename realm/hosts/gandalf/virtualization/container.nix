{
  mkFlakeModule,
  flake,
  ...
}:
mkFlakeModule.withNixosModule { } (
  {
    lib,
    pkgs,
    ...
  }:
  let
    lanBridge = flake.realm.network.subnets.lan.bridge;
    storage = flake.realm.storage;
    gameserversState = storage.stateDir "gameservers";
    gameserversArchive = storage.archiveDir "gameservers";
    gameserverInstances = builtins.sort builtins.lessThan flake.realm.gameservers.instanceNames;

    mkGameserverService =
      name:
      let
        startRunner = pkgs.writeShellApplication {
          name = "start-gameserver-${name}";
          runtimeInputs = [ pkgs.incus ];
          text = ''
            STATE="$(incus list --format=csv --columns=s "^${name}$")"
            if [ -z "$STATE" ]; then
              echo "[ERROR] Incus container '${name}' is not provisioned. Run 'nix run .#gameservers-apply' first." >&2
              exit 1
            fi
            if [ "$STATE" != "RUNNING" ]; then
              incus start "${name}"
            fi
          '';
        };
        stopRunner = pkgs.writeShellApplication {
          name = "stop-gameserver-${name}";
          runtimeInputs = [ pkgs.incus ];
          text = ''
            STATE="$(incus list --format=csv --columns=s "^${name}$" || true)"
            if [ "$STATE" = "RUNNING" ]; then
              incus stop "${name}"
            fi
          '';
        };
      in
      lib.nameValuePair "gameserver-${name}" {
        description = "Incus gameserver container ${name}";
        after = [
          "incus.service"
          "data-state-setup.service"
        ];
        requires = [ "incus.service" ];
        wants = [ "data-state-setup.service" ];
        wantedBy = [
          "multi-user.target"
          "data-state.mount"
        ];
        unitConfig = {
          RequiresMountsFor = [ storage.state ];
          ConditionPathIsMountPoint = storage.state;
        };
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          ExecStart = "${startRunner}/bin/start-gameserver-${name}";
          ExecStop = "${stopRunner}/bin/stop-gameserver-${name}";
        };
      };
  in
  {
    middle-earth.storage.stateTmpfiles = [
      "d ${gameserversState} 0775 tarberd users -"
      "d ${gameserversState}/saves 0775 tarberd users -"
    ]
    ++ map (name: "v ${gameserversState}/saves/${name} 0775 tarberd users -") gameserverInstances;

    middle-earth.storage.archiveTmpfiles = [
      "d ${gameserversArchive} 0755 tarberd users -"
      "d ${gameserversArchive}/images 0755 tarberd users -"
    ];

    systemd.services = {
      incus = {
        after = [
          "data-state-setup.service"
          "data-archive-setup.service"
        ];
        wants = [
          "data-state-setup.service"
          "data-archive-setup.service"
        ];
      };
    }
    // builtins.listToAttrs (map mkGameserverService gameserverInstances);

    virtualisation.incus = {
      enable = true;

      ui.enable = true;

      preseed = {
        config = {
          "core.https_address" = "127.0.0.1:8443";
        };

        storage_pools = [
          {
            name = "default";
            driver = "btrfs";
            config = {
              source = "/var/lib/incus/storage-pools/default";
            };
          }
          {
            name = "servers";
            driver = "btrfs";
            config = {
              source = "/var/lib/incus/storage-pools/servers";
            };
          }
        ];

        profiles = [
          {
            name = "default";
            devices = {
              eth0 = {
                name = "eth0";
                nictype = "bridged";
                parent = lanBridge;
                type = "nic";
              };
              root = {
                path = "/";
                pool = "default";
                type = "disk";
              };
            };
          }
        ];
      };
    };

    middle-earth.roles.virtualization = [ "incus-admin" ];

    environment.systemPackages = with pkgs; [
      incus
      opentofu
    ];
  }
)
