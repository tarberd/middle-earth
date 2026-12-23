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
    lan = net.subnets.lan;
    dmz = net.subnets.dmz;
    wg = net.subnets.wg;
    wgClients = net.subnets.wgClients;
    shireWg = net.wireguard.shire;
    clientWg = net.wireguard.clients;

    staticDhcpHosts = lib.mapAttrsToList (
      name: host: "${host.mac},${host.ipv4},[${host.ipv6}],${name},infinite"
    ) (lib.filterAttrs (_: host: host.dhcpStatic) net.hosts);

    hostRecords = lib.mapAttrsToList (
      _name: host:
      let
        allNames = lib.concatStringsSep "," ([ host.fqdn ] ++ host.aliases);
      in
      "${allNames},${host.ipv4},${host.ipv6}"
    ) net.hosts;
  in
  {
    imports = [
      (modulesPath + "/installer/scan/not-detected.nix")
      (modulesPath + "/profiles/qemu-guest.nix")
      flake.realm.profiles.firewalld
      self.storage
    ];

    system.stateVersion = "26.05";

    time.timeZone = "Europe/Amsterdam";

    boot.loader.grub = {
      efiSupport = true;
      efiInstallAsRemovable = true;
    };

    boot.kernel.sysctl = {
      "net.ipv4.conf.all.forwarding" = 1;
      "net.ipv6.conf.all.forwarding" = 1;
    };

    services.qemuGuest.enable = true;

    networking = {
      hostName = "shire";
      domain = net.domains.root;
      useDHCP = false;
      nameservers = [
        "127.0.0.1"
        "::1"
      ];
    };

    services.resolved.enable = false;

    systemd.network = {
      enable = true;

      links = {
        "10-wan0" = {
          matchConfig.MACAddress = net.shireNics.wan0;
          linkConfig.Name = "wan0";
        };
        "10-lan0" = {
          matchConfig.MACAddress = net.shireNics.lan0;
          linkConfig.Name = "lan0";
        };
        "10-dmz0" = {
          matchConfig.MACAddress = net.shireNics.dmz0;
          linkConfig.Name = "dmz0";
        };
      };

      netdevs = {
        "10-wg0" = {
          netdevConfig = {
            Name = "wg0";
            Kind = "wireguard";
            MTUBytes = wg.mtu;
          };
          wireguardConfig = {
            PrivateKeyFile = config.artifacts.store.wireguard.files.private_key.path;
          };
          wireguardPeers = [
            {
              PublicKey = net.wireguard.sauron.publicKey;
              Endpoint = "${net.sauronWan.ipv4}:${toString net.wireguard.listenPort}";
              AllowedIPs = [
                "0.0.0.0/0"
                "::/0"
              ];
              PersistentKeepalive = 25;
              RouteTable = "100";
            }
          ];
        };

        "10-wg1" = {
          netdevConfig = {
            Name = "wg1";
            Kind = "wireguard";
            MTUBytes = wgClients.mtu;
          };
          wireguardConfig = {
            ListenPort = clientWg.listenPort;
            PrivateKeyFile = config.artifacts.store.wireguard-clients.files.private_key.path;
          };
          wireguardPeers = lib.mapAttrsToList (_name: peer: {
            PublicKey = peer.publicKey;
            AllowedIPs = [
              "${peer.ipv4}/32"
              "${peer.ipv6}/128"
            ];
          }) clientWg.peers;
        };
      };

      networks = {
        "10-wan0" = {
          matchConfig.Name = "wan0";
          networkConfig = {
            DHCP = "ipv4";
            IPv6AcceptRA = false;
            LinkLocalAddressing = "no";
            IPv4Forwarding = "yes";
          };
          dhcpV4Config = {
            UseDNS = false;
            UseDomains = false;
          };
        };

        "10-lan0" = {
          matchConfig.Name = "lan0";
          address = [
            "${lan.gateway4}/${toString lan.prefixLen4}"
            "${lan.gateway6}/${toString lan.prefixLen6}"
          ];
          networkConfig = {
            IPv4Forwarding = "yes";
            IPv6Forwarding = "yes";
            IPv6SendRA = true;
            ConfigureWithoutCarrier = true;
          };
          ipv6SendRAConfig = {
            RouterLifetimeSec = 0;
            Managed = true;
            OtherInformation = true;
            DNS = [ lan.gateway6 ];
            Domains = [ net.domains.shire ];
          };
          ipv6Prefixes = [
            {
              Prefix = lan.cidr6;
              OnLink = true;
              AddressAutoconfiguration = true;
            }
          ];
          ipv6RoutePrefixes = [
            {
              Route = net.prefixes.ulaV6;
            }
            {
              Route = net.prefixes.publicV6;
            }
          ];
        };

        "10-dmz0" = {
          matchConfig.Name = "dmz0";
          address = [
            "${dmz.gateway4}/${toString dmz.prefixLen4}"
            "${dmz.gateway6}/${toString dmz.prefixLen6}"
          ];
          networkConfig = {
            IPv4Forwarding = "yes";
            IPv6Forwarding = "yes";
            IPv6SendRA = true;
            ConfigureWithoutCarrier = true;
          };
          linkConfig = {
            MTUBytes = dmz.mtu;
            RequiredForOnline = false;
          };
          ipv6Prefixes = [
            {
              Prefix = dmz.cidr6;
              OnLink = true;
              AddressAutoconfiguration = true;
            }
          ];
        };

        "10-wg0" = {
          matchConfig.Name = "wg0";
          address = [
            "${shireWg.ipv4}/${toString wg.prefixLen4}"
            "${shireWg.ipv6}/${toString wg.prefixLen6}"
          ];
          routingPolicyRules = [
            # Keep local DMZ & LAN traffic in main routing table
            {
              To = dmz.cidr4;
              Table = 254;
              Priority = 990;
            }
            {
              To = dmz.cidr6;
              Table = 254;
              Priority = 990;
            }
            {
              To = lan.cidr4;
              Table = 254;
              Priority = 990;
            }
            {
              To = wgClients.cidr4;
              Table = 254;
              Priority = 990;
            }
            {
              To = net.prefixes.ulaV6;
              Table = 254;
              Priority = 990;
            }
            # Route public-server subnets out through sauron via wg0 (table 100)
            {
              From = net.prefixes.tunnelV4;
              Table = 100;
              Priority = 999;
            }
            {
              From = net.prefixes.publicV6;
              Table = 100;
              Priority = 999;
            }
          ];
        };

        "10-wg1" = {
          matchConfig.Name = "wg1";
          address = [
            "${wgClients.gateway4}/${toString wgClients.prefixLen4}"
            "${wgClients.gateway6}/${toString wgClients.prefixLen6}"
          ];
          networkConfig = {
            IPv4Forwarding = "yes";
            IPv6Forwarding = "yes";
          };
        };
      };
    };

    services.dnsmasq = {
      enable = true;
      resolveLocalQueries = false;
      settings = {
        interface = [
          "lan0"
          "wg1"
        ];
        no-dhcp-interface = "wg1";
        bind-dynamic = true;
        domain-needed = true;
        bogus-priv = true;
        no-resolv = true;
        no-hosts = true;
        expand-hosts = true;
        domain = net.domains.shire;
        local = "/${net.domains.shire}/";
        server = [
          "1.1.1.1"
          "8.8.8.8"
        ];
        dhcp-authoritative = true;
        dhcp-range = [
          net.lanDhcp.range4
          net.lanDhcp.range6
        ];
        dhcp-option = [
          "option:router,${lan.gateway4}"
          "option:dns-server,${lan.gateway4}"
          "option:domain-search,${net.domains.shire}"
          "option6:dns-server,[${lan.gateway6}]"
          "option6:domain-search,${net.domains.shire}"
        ];
        dhcp-host = staticDhcpHosts;
        host-record = hostRecords;
      };
    };

    services.firewalld = {
      settings = {
        DefaultZone = "wan";
      };

      services.wg-clients = {
        short = "WireGuard road-warrior VPN";
        ports = [
          {
            port = clientWg.listenPort;
            protocol = "udp";
          }
        ];
      };

      zones = {
        wan = {
          short = "wan";
          interfaces = [ "wan0" ];
          masquerade = true;
        };
        lan = {
          short = "lan";
          interfaces = [ "lan0" ];
          services = [
            "dhcp"
            "dhcpv6"
            "dns"
            "ssh"
          ];
          protocols = [
            "icmp"
            "ipv6-icmp"
          ];
        };
        dmz = {
          short = "dmz";
          target = "DROP";
          interfaces = [ "dmz0" ];
          protocols = [
            "icmp"
            "ipv6-icmp"
          ];
        };
        wg = {
          short = "wg";
          target = "DROP";
          interfaces = [ "wg0" ];
          services = [
            "ssh"
            "wg-clients"
          ];
          protocols = [
            "icmp"
            "ipv6-icmp"
          ];
        };
        wg-clients = {
          short = "wg-clients";
          target = "DROP";
          interfaces = [ "wg1" ];
          services = [
            "dns"
            "ssh"
          ];
          protocols = [
            "icmp"
            "ipv6-icmp"
          ];
        };
      };

      policies = {
        lan-to-wan = {
          target = "ACCEPT";
          ingressZones = [ "lan" ];
          egressZones = [ "wan" ];
        };
        lan-to-dmz = {
          target = "ACCEPT";
          ingressZones = [ "lan" ];
          egressZones = [ "dmz" ];
        };
        lan-to-wg = {
          target = "ACCEPT";
          ingressZones = [ "lan" ];
          egressZones = [ "wg" ];
        };
        dmz-to-wg = {
          target = "ACCEPT";
          ingressZones = [ "dmz" ];
          egressZones = [ "wg" ];
        };
        wg-to-dmz = {
          target = "ACCEPT";
          ingressZones = [ "wg" ];
          egressZones = [ "dmz" ];
        };
        wg-clients-to-lan = {
          target = "ACCEPT";
          ingressZones = [ "wg-clients" ];
          egressZones = [ "lan" ];
        };
        wg-clients-to-dmz = {
          target = "ACCEPT";
          ingressZones = [ "wg-clients" ];
          egressZones = [ "dmz" ];
        };
        wg-clients-to-wan = {
          target = "ACCEPT";
          ingressZones = [ "wg-clients" ];
          egressZones = [ "wan" ];
        };
      };
    };

    artifacts.config.agenix.publicHostKey = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHybsT8HqKFaU//G9KKEi3Ib0HDIWolscTmy2mJBHZeA";

    artifacts.store = {
      wireguard = net.mkWireguardKeyArtifact {
        inherit pkgs;
        hostLabel = "Shire";
      };
      wireguard-clients = net.mkWireguardKeyArtifact {
        inherit pkgs;
        hostLabel = "Shire road-warrior VPN (wg1)";
      };
    };

    environment.systemPackages = map lib.lowPrio [
      pkgs.neovim
      pkgs.curl
      pkgs.gitMinimal
      pkgs.wireguard-tools
      pkgs.tcpdump
      pkgs.dnsutils
    ];
  }
)
