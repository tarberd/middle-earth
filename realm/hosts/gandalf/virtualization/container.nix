{
  mkFlakeModule,
  flake,
  ...
}:
mkFlakeModule.withNixosModule { } (
  {
    pkgs,
    ...
  }:
  let
    lanBridge = flake.realm.network.subnets.lan.bridge;
    storage = flake.realm.storage;
    gameserversState = storage.stateDir "gameservers";
    gameserversArchive = storage.archiveDir "gameservers";
    gameserverInstances = builtins.sort builtins.lessThan flake.realm.gameservers.instanceNames;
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

    systemd.services.incus.after = [
      "data-state-setup.service"
      "data-archive-setup.service"
    ];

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
