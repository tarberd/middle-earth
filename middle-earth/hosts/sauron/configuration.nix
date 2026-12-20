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
    shirePeer = net.wireguard.shire;
    forwardedServices = lib.mapAttrs (name: forwards: {
      short = "${name} forwarded service";
      ports = map (fwd: {
        inherit (fwd) port protocol;
      }) forwards;
    }) (lib.groupBy (fwd: fwd.service) net.portForwards);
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
      nameservers = net.sauronWan.nameservers;
      firewall.enable = false;
      nftables.enable = true;
      nftables.flushRuleset = false;
    };

    systemd.network = {
      enable = true;

      netdevs."10-wg0" = {
        netdevConfig = {
          Name = "wg0";
          Kind = "wireguard";
          MTUBytes = net.subnets.wg.mtu;
        };
        wireguardConfig = {
          ListenPort = net.wireguard.listenPort;
          PrivateKeyFile = config.artifacts.store.wireguard.files.private_key.path;
        };
        wireguardPeers = [
          {
            PublicKey = shirePeer.publicKey;
            AllowedIPs = shirePeer.allowedIPs;
            RouteTable = "main";
          }
        ];
      };

      networks = {
        "10-eth0" = {
          matchConfig.Name = "eth0";
          address = [
            "${net.sauronWan.ipv4}/${toString net.sauronWan.prefixLen4}"
            "${net.sauronWan.ipv6}/${toString net.sauronWan.prefixLen6}"
          ];
          routes = [
            {
              Gateway = net.sauronWan.gateway4;
            }
            {
              Gateway = net.sauronWan.gateway6;
            }
            # VPS provider statically routes the entire /48 to sauron; blackhole unassigned
            # subnets so traffic to unused /64s does not loop back to the upstream gateway.
            {
              Destination = net.prefixes.publicV6;
              Type = "blackhole";
              Metric = 1024;
            }
          ];
          networkConfig = {
            IPv6AcceptRA = false;
            IPv4Forwarding = "yes";
            IPv6Forwarding = "yes";
          };
        };

        "10-wg0" = {
          matchConfig.Name = "wg0";
          address = [
            "${net.wireguard.sauron.ipv4}/${toString net.subnets.wg.prefixLen4}"
            "${net.wireguard.sauron.ipv6}/${toString net.subnets.wg.prefixLen6}"
          ];
          networkConfig = {
            IPv4Forwarding = "yes";
            IPv6Forwarding = "yes";
          };
        };
      };
    };

    services.openssh = {
      enable = true;
      settings = {
        PasswordAuthentication = false;
        KbdInteractiveAuthentication = false;
        PermitRootLogin = "prohibit-password";
      };
    };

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
        group = "systemd-network";
        mode = "0440";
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

      services = forwardedServices;

      policies = {
        vpn-inbound = {
          target = "CONTINUE";
          ingressZones = [ "public" ];
          egressZones = [ "trusted" ];
          protocols = [
            "icmp"
            "ipv6-icmp"
          ];
          services = builtins.attrNames forwardedServices;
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
