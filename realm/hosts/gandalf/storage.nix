{
  mkFlakeModule,
  disko,
  ...
}:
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
                    "-L stanley-data"
                    "-O block-group-tree"
                  ];
                  postCreateHook = ''
                    (
                      MNTPOINT="$(mktemp -d)"
                      mount "$device" "$MNTPOINT" -o subvol=@archive
                      trap 'umount "$MNTPOINT"; rmdir "$MNTPOINT"' EXIT
                      btrfs property set "$MNTPOINT" compression none
                    )
                  '';
                  subvolumes = {
                    "@state" = {
                      mountpoint = "/data/state";
                      mountOptions = [
                        "compress=zstd"
                        "discard=async"
                        "nofail"
                      ];
                    };
                    "@archive" = {
                      mountpoint = "/data/archive";
                      mountOptions = [
                        "compress=zstd"
                        "noatime"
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
      "d /data 0755 root root -"
      "d /data/state 0755 root root -"
      "d /data/state/gameservers 0775 tarberd users -"
      "d /data/state/gameservers/saves 0775 tarberd users -"
      "d /data/state/onehost 0755 tarberd users -"
      "d /data/state/onehost/backup 0755 tarberd users -"
      "d /data/state/onehost/store 0755 tarberd users -"
      "d /data/state/samba 0755 root root -"
      "d /data/archive 0755 root root -"
      "d /data/archive/gameservers 0755 tarberd users -"
      "d /data/archive/gameservers/images 0755 tarberd users -"
      "d /data/archive/media 0755 tarberd users -"
      "d /data/archive/onehost 0755 tarberd users -"
      "d /data/archive/onehost/iso 0755 tarberd users -"
    ];
  }
)
