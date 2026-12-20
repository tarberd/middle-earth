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
    lan = net.subnets.lan;
    dmz = net.subnets.dmz;
    wg = net.subnets.wg;
    shireWg = net.wireguard.homePeers.shire;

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
      flake.firewalld.firewalld-policies
      super.disko-config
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
      firewall.enable = false;
      nftables.enable = true;
      nftables.flushRuleset = false;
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

      netdevs."10-wg0" = {
        netdevConfig = {
          Name = "wg0";
          Kind = "wireguard";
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
      };
    };

    services.dnsmasq = {
      enable = true;
      resolveLocalQueries = false;
      settings = {
        interface = "lan0";
        bind-interfaces = true;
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
          "10.101.10.100,10.101.10.250,255.255.255.0,24h"
          "fdef:3e6f:5416:10::100,fdef:3e6f:5416:10::fff,64,24h"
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
      enable = true;

      settings = {
        DefaultZone = "wan";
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
          services = [ "ssh" ];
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
      publicHostKey = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHybsT8HqKFaU//G9KKEi3Ib0HDIWolscTmy2mJBHZeA";
      publicUserKeys = [
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIB6a46GEO27tNA42ehDQkZClA4oNWypBDiOyc86OkNWO bernardo.mferrari@gmail.com"
      ];
    };

    artifacts.store.wireguard = {
      prompts.private_key.description = "Enter WireGuard private key for Shire (or press Enter to generate new)";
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
      pkgs.tcpdump
      pkgs.dnsutils
    ];
  }
)
