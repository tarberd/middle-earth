{
  mkFlakeModule,
  disko,
  ...
}:
mkFlakeModule { } (
  {
    device,
    imageSize,
  }:
  {
    lib,
    ...
  }:
  {
    imports = [ disko.nixosModules.disko ];

    disko.devices = {
      disk.disk1 = {
        device = lib.mkDefault device;
        type = "disk";
        inherit imageSize;
        content = {
          type = "gpt";
          partitions = {
            boot = {
              name = "boot";
              size = "1M";
              type = "EF02";
            };
            esp = {
              name = "ESP";
              size = "500M";
              type = "EF00";
              content = {
                type = "filesystem";
                format = "vfat";
                mountpoint = "/boot";
              };
            };
            root = {
              name = "root";
              size = "100%";
              content = {
                type = "btrfs";
                extraArgs = [
                  "-f"
                  "-O block-group-tree"
                ];
                subvolumes = {
                  "@root" = {
                    mountpoint = "/";
                    mountOptions = [ "compress=zstd" ];
                  };
                  "@nix" = {
                    mountpoint = "/nix";
                    mountOptions = [
                      "compress=zstd"
                      "noatime"
                    ];
                  };
                  "@home" = {
                    mountpoint = "/home";
                    mountOptions = [ "compress=zstd" ];
                  };
                  "@snapshots" = {
                    mountpoint = "/snapshots";
                    mountOptions = [ "compress=zstd" ];
                  };
                };
                mountpoint = "/partition-root";
              };
            };
          };
        };
      };
    };

    zramSwap.enable = true;
  }
)
