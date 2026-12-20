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
    lanBridge = flake.middle-earth.network.subnets.lan.bridge;
  in
  {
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
