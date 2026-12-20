{
  mkFlakeModule,
  disko,
  ...
}:
let
  adminSshKey = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB6a46GEO27tNA42ehDQkZClA4oNWypBDiOyc86OkNWO bernardo.mferrari@gmail.com";

  mkBtrfsDisko =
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
    };

  mkWireguardKeyArtifact =
    {
      pkgs,
      hostLabel,
    }:
    {
      prompts.private_key.description = "Enter WireGuard private key for ${hostLabel} (or press Enter to generate new)";
      generator = pkgs.writeShellScript "gen-wg-key" ''
        KEY="$(tr -d '[:space:]' < "$prompts/private_key")"
        if [ -n "$KEY" ]; then
          echo "$KEY" > "$out/private_key"
        else
          ${pkgs.wireguard-tools}/bin/wg genkey > "$out/private_key"
        fi
      '';
      files.private_key = {
        owner = "root";
        group = "systemd-network";
        mode = "0440";
      };
    };

  mkPasswordArtifact =
    {
      pkgs,
      username,
    }:
    {
      prompts.password.description = "Password for user ${username}";
      generator = pkgs.writeShellScript "gen-${username}-hash" ''
        ${pkgs.mkpasswd}/bin/mkpasswd -m sha-512 -s < "$prompts/password" > "$out/hashed_password"
      '';
      files.hashed_password = {
        owner = "root";
        group = "root";
        mode = "0400";
      };
    };
in
mkFlakeModule { } {
  inherit
    adminSshKey
    mkBtrfsDisko
    mkWireguardKeyArtifact
    mkPasswordArtifact
    ;
}
