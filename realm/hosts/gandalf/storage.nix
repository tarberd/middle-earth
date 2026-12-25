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
  {
    config,
    lib,
    pkgs,
    ...
  }:
  let
    storageCfg = config.middle-earth.storage;
    stateTmpfilesConf = pkgs.writeText "data-state-tmpfiles.conf" (
      lib.concatStringsSep "\n" storageCfg.stateTmpfiles + "\n"
    );
    archiveTmpfilesConf = pkgs.writeText "data-archive-tmpfiles.conf" (
      lib.concatStringsSep "\n" storageCfg.archiveTmpfiles + "\n"
    );
  in
  {
    imports = [ disko.nixosModules.disko ];

    options.middle-earth.storage = {
      stateTmpfiles = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = "systemd-tmpfiles rules applied only while Service State storage is mounted.";
      };

      archiveTmpfiles = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = "systemd-tmpfiles rules applied only while Archive storage is mounted.";
      };
    };

    config = {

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
        "d ${storage.snapshots} 0700 root root -"
      ];

      middle-earth.storage.stateTmpfiles = [
        "v ${storage.stateDir "tofu"} 0775 tarberd users -"
        "d ${storage.stateDir "tofu"}/dns 0775 tarberd users -"
        "d ${storage.stateDir "tofu"}/gameservers 0775 tarberd users -"
      ];

      middle-earth.storage.archiveTmpfiles = [
        "d ${storage.media} 0755 tarberd users -"
      ];

      systemd.services = {
        data-state-setup = lib.mkIf (storageCfg.stateTmpfiles != [ ]) {
          description = "Provision Service State subvolumes and directories when mounted";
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
            ExecStart = "${pkgs.systemd}/bin/systemd-tmpfiles --create ${stateTmpfilesConf}";
          };
        };

        data-archive-setup = lib.mkIf (storageCfg.archiveTmpfiles != [ ]) {
          description = "Provision Archive directories when mounted";
          wantedBy = [
            "multi-user.target"
            "data-archive.mount"
          ];
          unitConfig = {
            RequiresMountsFor = [ storage.archive ];
            ConditionPathIsMountPoint = storage.archive;
          };
          serviceConfig = {
            Type = "oneshot";
            RemainAfterExit = true;
            ExecStart = "${pkgs.systemd}/bin/systemd-tmpfiles --create ${archiveTmpfilesConf}";
          };
        };
      };
    };
  }
)
