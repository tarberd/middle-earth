{
  mkFlakeModule,
  flake,
  ...
}:
mkFlakeModule.withNixosModule { } (
  { ... }:
  let
    net = flake.middle-earth.network;
    lan = net.subnets.lan;
    dmz = net.subnets.dmz;
    gandalf = net.hosts.gandalf;
  in
  {
    boot.kernel.sysctl = {
      # gandalf is a single-homed host + transparent L2 bridge switch; shire handles all L3 routing
      "net.ipv4.conf.all.forwarding" = 0;
      "net.ipv6.conf.all.forwarding" = 0;
      "net.bridge.bridge-nf-call-iptables" = 0;
      "net.bridge.bridge-nf-call-ip6tables" = 0;
      "net.bridge.bridge-nf-call-arptables" = 0;
    };

    networking = {
      hostName = "gandalf";
      domain = net.domains.shire;
      networkmanager = {
        enable = true;
        unmanaged = [
          "mac:${net.gandalfNics.wan0}"
          "mac:${net.gandalfNics.lan0}"
          "wan0"
          "lan0"
          net.wanBridge
          lan.bridge
          dmz.bridge
          "interface-name:incus*"
          "interface-name:vnet*"
          "interface-name:veth*"
        ];
      };

      firewall.enable = false;
      nftables = {
        enable = true;
        flushRuleset = false;
      };
    };

    # NetworkManager only manages optional emergency wlan0; do not block switch waiting for NM online
    systemd.services.NetworkManager-wait-online.enable = false;

    systemd.network = {
      enable = true;

      links = {
        "10-wan0" = {
          matchConfig.MACAddress = net.gandalfNics.wan0;
          linkConfig.Name = "wan0";
        };
        "10-lan0" = {
          matchConfig.MACAddress = net.gandalfNics.lan0;
          linkConfig.Name = "lan0";
        };
      };

      netdevs = {
        "10-br-wan" = {
          netdevConfig = {
            Name = net.wanBridge;
            Kind = "bridge";
          };
          bridgeConfig = {
            STP = false;
          };
        };
        "10-br-lan" = {
          netdevConfig = {
            Name = lan.bridge;
            Kind = "bridge";
          };
          bridgeConfig = {
            STP = false;
          };
        };
        "10-br-dmz" = {
          netdevConfig = {
            Name = dmz.bridge;
            Kind = "bridge";
            MTUBytes = dmz.mtu;
          };
          bridgeConfig = {
            STP = false;
          };
        };
      };

      networks = {
        # Untrusted house LAN cable -> shire wan0 (matched by MAC for live-switch & reboot safety)
        "20-wan0" = {
          matchConfig.MACAddress = net.gandalfNics.wan0;
          networkConfig = {
            Bridge = net.wanBridge;
            LinkLocalAddressing = "no";
          };
          linkConfig.RequiredForOnline = false;
        };
        "10-br-wan" = {
          matchConfig.Name = net.wanBridge;
          networkConfig = {
            LinkLocalAddressing = "no";
            ConfigureWithoutCarrier = true;
          };
          linkConfig.RequiredForOnline = false;
        };

        # Room L2 switch + WAP + VMs + single-homed gandalf host IP
        "20-lan0" = {
          matchConfig.MACAddress = net.gandalfNics.lan0;
          networkConfig = {
            Bridge = lan.bridge;
            LinkLocalAddressing = "no";
          };
          linkConfig.RequiredForOnline = false;
        };
        "10-br-lan" = {
          matchConfig.Name = lan.bridge;
          address = [
            "${gandalf.ipv4}/${toString lan.prefixLen4}"
            "${gandalf.ipv6}/${toString lan.prefixLen6}"
          ];
          gateway = [ lan.gateway4 ];
          dns = [
            lan.gateway4
            lan.gateway6
          ];
          domains = [ net.domains.shire ];
          routes = [
            {
              Destination = net.prefixes.ulaV6;
              Gateway = lan.gateway6;
            }
            {
              Destination = net.prefixes.publicV6;
              Gateway = lan.gateway6;
            }
          ];
          networkConfig = {
            IPv6AcceptRA = false;
            ConfigureWithoutCarrier = true;
          };
          linkConfig.RequiredForOnline = true;
        };

        # Public-facing DMZ containers (routed by shire via wg0 -> sauron; no IP on gandalf)
        "10-br-dmz" = {
          matchConfig.Name = dmz.bridge;
          networkConfig = {
            LinkLocalAddressing = "no";
            ConfigureWithoutCarrier = true;
          };
          linkConfig = {
            MTUBytes = dmz.mtu;
            RequiredForOnline = false;
          };
        };
      };
    };

    services.firewalld = {
      enable = true;

      settings = {
        # Default drop protects gandalf if emergency wlan0 is toggled onto the untrusted house Wi-Fi
        DefaultZone = "drop";
      };

      zones = {
        lan = {
          short = "lan";
          interfaces = [ lan.bridge ];
          services = [
            "mdns"
            "llmnr"
            "ssh"
            "samba"
            "ws-discovery-host"
          ];
          protocols = [
            "icmp"
            "ipv6-icmp"
          ];
        };
      };
    };
  }
)
