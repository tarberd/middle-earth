{
  mkFlakeModule,
  disko,
  flake,
  ...
}:
let
  storage = flake.realm.storage;
in
mkFlakeModule.withNixosModule { } (
  { ... }:
  {
    imports = [ disko.nixosModules.disko ];

    disko.devices = {
      disk = {
        main = {
          type = "disk";
          device = "/dev/disk/by-id/nvme-WDS100T1X0E-00AFY0_21164S800370";
          content = {
            type = "gpt";
            partitions = {
              ESP = {
                priority = 1;
                name = "ESP";
                start = "1M";
                end = "512M";
                type = "EF00";
                content = {
                  type = "filesystem";
                  extraArgs = [
                    "-n"
                    "BOOT"
                  ];
                  format = "vfat";
                  mountpoint = "/boot";
                  mountOptions = [ "umask=0077" ];
                };
              };
              root = {
                size = "100%";
                name = "root";
                content = {
                  type = "btrfs";
                  extraArgs = [
                    "-f"
                    "-L nixos"
                    "-O block-group-tree"
                  ];
                  mountpoint = "/btrfs-root-partition";
                  subvolumes = {
                    "@" = {
                      mountpoint = "/";
                      mountOptions = [
                        "compress=zstd"
                        "discard=async"
                      ];
                    };
                    "@home" = {
                      mountpoint = "/home";
                      mountOptions = [
                        "compress=zstd"
                        "discard=async"
                      ];
                    };
                    "@nix" = {
                      mountpoint = "/nix";
                      mountOptions = [
                        "compress=zstd"
                        "noatime"
                      ];
                    };
                    "@snapshots" = {
                      mountpoint = "/snapshots";
                      mountOptions = [
                        "compress=zstd"
                        "discard=async"
                      ];
                    };
                  };
                };
              };
            };
          };
        };

        data = {
          type = "disk";
          device = "/dev/disk/by-id/nvme-Samsung_SSD_980_PRO_2TB_S6B0NL0W121717P";
          content = {
            type = "gpt";
            partitions = {
              data = {
                size = "100%";
                name = "data";
                content = {
                  type = "btrfs";
                  extraArgs = [
                    "-f"
                    "-L data"
                    "-O block-group-tree"
                  ];
                  subvolumes = {
                    "@state" = {
                      mountpoint = storage.state;
                      mountOptions = [
                        "compress=zstd"
                        "discard=async"
                        "nofail"
                      ];
                    };
                    "@archive" = {
                      mountpoint = storage.archive;
                      mountOptions = [
                        "compress=zstd"
                        "noatime"
                        "discard=async"
                        "nofail"
                      ];
                    };
                    "@snapshots" = {
                      mountpoint = storage.snapshots;
                      mountOptions = [
                        "compress=zstd"
                        "discard=async"
                        "nofail"
                      ];
                    };
                  };
                };
              };
            };
          };
        };
      };
    };

    zramSwap.enable = true;

    systemd.tmpfiles.rules = [
      "d ${storage.root} 0755 root root -"
      "d ${storage.state} 0755 root root -"
      "d ${storage.archive} 0755 root root -"
      "d ${storage.media} 0755 tarberd users -"
      "d ${storage.snapshots} 0700 root root -"
      "v ${storage.stateDir "tofu"} 0775 tarberd users -"
      "d ${storage.stateDir "tofu"}/dns 0775 tarberd users -"
      "d ${storage.stateDir "tofu"}/gameservers 0775 tarberd users -"
    ];
  }
)
