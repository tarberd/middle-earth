{
  mkFlakeModule,
  flake,
  super,
  ...
}:
mkFlakeModule.withNixosModule { } (
  {
    modulesPath,
    lib,
    pkgs,
    config,
    ...
  }:
  let
    net = flake.middle-earth.network;
    activePeer = net.wireguard.homePeers.${net.wireguard.activeHomePeer};
  in
  {
    imports = [
      (modulesPath + "/installer/scan/not-detected.nix")
      (modulesPath + "/profiles/qemu-guest.nix")
      flake.firewalld.firewalld-policies
      super.disko-config
    ];

    system.stateVersion = "26.05";

    boot.kernelParams = [
      "net.ifnames=0"
    ];

    boot.kernel.sysctl = {
      "net.ipv6.conf.all.forwarding" = 1;
      "net.ipv4.conf.all.forwarding" = 1;
    };

    boot.loader.grub = {
      efiSupport = true;
      efiInstallAsRemovable = true;
    };

    networking = {
      hostName = "sauron";
      useDHCP = false;
      interfaces = {
        eth0 = {
          ipv4.addresses = [
            {
              address = net.sauronWan.ipv4;
              prefixLength = net.sauronWan.prefixLen4;
            }
          ];
          ipv6.addresses = [
            {
              address = net.sauronWan.ipv6;
              prefixLength = net.sauronWan.prefixLen6;
            }
          ];
        };
      };
      wg-quick.interfaces = {
        wg0 = {
          address = [
            "${net.wireguard.sauron.ipv4}/${toString net.subnets.wg.prefixLen4}"
            "${net.wireguard.sauron.ipv6}/${toString net.subnets.wg.prefixLen6}"
          ];
          listenPort = net.wireguard.listenPort;
          privateKeyFile = config.artifacts.store.wireguard.files.private_key.path;
          peers = [
            {
              inherit (activePeer) publicKey allowedIPs;
            }
          ];
        };
      };
      defaultGateway = {
        address = net.sauronWan.gateway4;
        interface = "eth0";
      };
      defaultGateway6 = {
        address = net.sauronWan.gateway6;
        interface = "eth0";
      };
      nameservers = net.sauronWan.nameservers;
      firewall.enable = false;
      nftables.enable = true;
      nftables.flushRuleset = false;
    };

    services.openssh.enable = true;

    artifacts.default.backend = "agenix";
    artifacts.config.agenix = {
      flakeStoreDir = ../../../secrets;
      publicHostKey = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILiN7Z1VJC3Um+mtU3k61bdKyJKZYCi7HPkmivD4DZa3";
      publicUserKeys = [
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB6a46GEO27tNA42ehDQkZClA4oNWypBDiOyc86OkNWO bernardo.mferrari@gmail.com"
      ];
    };

    artifacts.store.wireguard = {
      prompts.private_key.description = "Enter WireGuard private key for Sauron (or press Enter to generate new)";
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
        group = "root";
        mode = "0400";
      };
    };

    services.firewalld = {
      enable = true;

      zones = {
        public = {
          interfaces = [ "eth0" ];
          services = [
            "wireguard"
            "ssh"
          ];
          protocols = [
            "icmp"
            "ipv6-icmp"
          ];
          masquerade = true;
          forwardPorts = map (fwd: {
            inherit (fwd) port protocol;
            to-port = fwd.toPort;
            to-addr = fwd.toAddr;
          }) net.portForwards;
        };
        trusted = {
          interfaces = [ "wg0" ];
        };
      };

      services.palworld = {
        short = "Palworld Game Server";
        ports = [
          {
            port = 8211;
            protocol = "udp";
          }
        ];
      };

      policies = {
        vpn-inbound = {
          target = "CONTINUE";
          ingressZones = [ "public" ];
          egressZones = [ "trusted" ];
          protocols = [
            "icmp"
            "ipv6-icmp"
          ];
          services = [
            "palworld"
            "factorio"
          ];
        };
        vpn-outbound = {
          target = "ACCEPT";
          ingressZones = [ "trusted" ];
          egressZones = [ "public" ];
        };
      };
    };

    nix.settings.experimental-features = [
      "nix-command"
      "flakes"
    ];

    middle-earth.roles = {
      admin = [ "wheel" ];
    };
    security.sudo.wheelNeedsPassword = false;

    users.users.root = {
      openssh.authorizedKeys.keys = [
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB6a46GEO27tNA42ehDQkZClA4oNWypBDiOyc86OkNWO bernardo.mferrari@gmail.com"
      ];
    };

    programs.zsh.enable = true;
    environment.systemPackages = map lib.lowPrio [
      pkgs.neovim
      pkgs.curl
      pkgs.gitMinimal
      pkgs.wireguard-tools
    ];
  }
)
