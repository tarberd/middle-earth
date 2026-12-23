{
  mkFlakeModule,
  self,
  flake,
  ...
}:
mkFlakeModule.withNixosModule { private = [ ./storage.nix ]; } (
  {
    modulesPath,
    lib,
    pkgs,
    config,
    ...
  }:
  let
    net = flake.realm.network;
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
      flake.realm.profiles.firewalld
      self.storage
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
      nameservers = net.upstreamDns;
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

    artifacts.config.agenix.publicHostKey = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILiN7Z1VJC3Um+mtU3k61bdKyJKZYCi7HPkmivD4DZa3";

    artifacts.store.wireguard = net.mkWireguardKeyArtifact {
      inherit pkgs;
      hostLabel = "Sauron";
    };

    services.firewalld = {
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

    environment.systemPackages = map lib.lowPrio [
      pkgs.neovim
      pkgs.curl
      pkgs.gitMinimal
      pkgs.wireguard-tools
    ];
  }
)
