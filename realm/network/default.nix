{
  mkFlakeModule,
  ...
}:
let
  domains = rec {
    root = "tarberd.me";
    shire = "shire.${root}";
  };

  prefixes = {
    # Statically routed by sauron's VPS provider to sauron (see hosts/sauron/configuration.nix)
    publicV6 = "2a0f:9400:738f::/48";
    ulaV6 = "fdef:3e6f:5416::/48";
    tunnelV4 = "10.100.0.0/16";
  };

  # VPS WAN interface details for sauron; provider statically routes prefixes.publicV6 here.
  sauronWan = {
    ipv4 = "206.83.40.77";
    prefixLen4 = 24;
    gateway4 = "206.83.40.1";
    ipv6 = "2a0f:9400:fa0:44::1";
    prefixLen6 = 44;
    gateway6 = "2a0f:9400:fa0::1";
    nameservers = [
      "8.8.8.8"
      "8.8.4.4"
      "2001:4860:4860::8888"
      "2606:4700:4700::8844"
    ];
  };

  subnets = {
    wg = {
      bridge = null;
      cidr4 = "10.100.1.0/24";
      prefixLen4 = 24;
      gateway4 = "10.100.1.1";
      cidr6 = "2a0f:9400:738f:1::/64";
      prefixLen6 = 64;
      gateway6 = "2a0f:9400:738f:1::1";
      mtu = 1420;
    };
    dmz = {
      bridge = "br-dmz";
      cidr4 = "10.100.2.0/24";
      prefixLen4 = 24;
      gateway4 = "10.100.2.1";
      cidr6 = "2a0f:9400:738f:2::/64";
      prefixLen6 = 64;
      gateway6 = "2a0f:9400:738f:2::1";
      mtu = 1420;
    };
    # Road-warrior VPN subnet terminated directly on shire (E2E encrypted through sauron;
    # kept inside shire's private RFC1918/ULA space so sauron never routes private clients).
    wgClients = {
      bridge = null;
      cidr4 = "10.101.30.0/24";
      prefixLen4 = 24;
      gateway4 = "10.101.30.1";
      cidr6 = "fdef:3e6f:5416:30::/64";
      prefixLen6 = 64;
      gateway6 = "fdef:3e6f:5416:30::1";
      mtu = 1340;
    };
    lan = {
      bridge = "br-lan";
      cidr4 = "10.101.10.0/24";
      prefixLen4 = 24;
      gateway4 = "10.101.10.1";
      cidr6 = "fdef:3e6f:5416:10::/64";
      prefixLen6 = 64;
      gateway6 = "fdef:3e6f:5416:10::1";
      mtu = 1500;
    };
  };

  wanBridge = "br-wan";

  lanDhcp = {
    range4 = "10.101.10.100,10.101.10.250,255.255.255.0,24h";
    range6 = "fdef:3e6f:5416:10::100,fdef:3e6f:5416:10::fff,64,24h";
  };

  hosts = {
    shire = {
      subnet = "lan";
      ipv4 = "10.101.10.1";
      ipv6 = "fdef:3e6f:5416:10::1";
      mac = null;
      fqdn = domains.shire;
      aliases = [ "vpn.${domains.shire}" ];
      dhcpStatic = false;
    };
    gandalf = {
      subnet = "lan";
      ipv4 = "10.101.10.10";
      ipv6 = "fdef:3e6f:5416:10::10";
      mac = null;
      fqdn = "gandalf.${domains.shire}";
      aliases = [ "nas.${domains.shire}" ];
      dhcpStatic = false;
    };
    gollum = {
      subnet = "lan";
      ipv4 = "10.101.10.20";
      ipv6 = "fdef:3e6f:5416:10::20";
      mac = "52:54:00:11:00:01";
      fqdn = "gollum.${domains.shire}";
      aliases = [ ];
      dhcpStatic = true;
    };
    beruthiel = {
      subnet = "lan";
      ipv4 = "10.101.10.21";
      ipv6 = "fdef:3e6f:5416:10::21";
      mac = "52:54:00:11:00:02";
      fqdn = "beruthiel.${domains.shire}";
      aliases = [ ];
      dhcpStatic = true;
    };
    printer = {
      subnet = "lan";
      ipv4 = "10.101.10.30";
      ipv6 = "fdef:3e6f:5416:10::30";
      mac = "64:c6:d2:5c:a9:be";
      fqdn = "printer.${domains.shire}";
      aliases = [ "epson.${domains.shire}" ];
      dhcpStatic = true;
    };
    palworld-arnh = {
      subnet = "dmz";
      ipv4 = "10.100.2.100";
      ipv6 = "2a0f:9400:738f:2::100";
      mac = null;
      fqdn = "palworld-arnh.${domains.shire}";
      aliases = [ "palworld-arnh.${domains.root}" ];
      dhcpStatic = false;
    };
    factorio-trutas = {
      subnet = "dmz";
      ipv4 = "10.100.2.101";
      ipv6 = "2a0f:9400:738f:2::101";
      mac = null;
      fqdn = "factorio-trutas.${domains.shire}";
      aliases = [ "factorio-trutas.${domains.root}" ];
      dhcpStatic = false;
    };
  };

  wireguard = {
    listenPort = 51820;
    sauron = {
      publicKey = "avUBAFdY8UIrBI2+FewyfKUH9n5v/fevKBLpOTLmuAU=";
      ipv4 = "10.100.1.1";
      ipv6 = "2a0f:9400:738f:1::1";
    };
    shire = {
      publicKey = "Hl8w5Ed6oyDvBg8k+VqnNiCDbjdxf4aa+qNy0CEcHBc=";
      ipv4 = "10.100.1.2";
      ipv6 = "2a0f:9400:738f:1::2";
      allowedIPs = [
        "10.100.1.2/32"
        "2a0f:9400:738f:1::2/128"
        subnets.dmz.cidr4
        subnets.dmz.cidr6
      ];
    };
  };

  portForwards = [
    {
      service = "palworld";
      port = 8211;
      protocol = "udp";
      toPort = 8211;
      toAddr = hosts.palworld-arnh.ipv4;
    }
    {
      service = "factorio";
      port = 34197;
      protocol = "udp";
      toPort = 34197;
      toAddr = hosts.factorio-trutas.ipv4;
    }
  ];

  # Deterministic MAC addresses for shire's virtual NICs so systemd-networkd binds
  # wan0 / lan0 / dmz0 reliably independent of PCI slot enumeration.
  shireNics = {
    wan0 = "52:54:00:10:00:01";
    lan0 = "52:54:00:10:00:02";
    dmz0 = "52:54:00:10:00:03";
  };

  # Physical NIC MAC addresses on gandalf so systemd-networkd binds WAN/LAN bridges
  # deterministically independent of kernel driver probe order (atlantic vs igc).
  gandalfNics = {
    wan0 = "cc:28:aa:54:4b:fd";
    lan0 = "cc:28:aa:54:4b:fc";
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
in
mkFlakeModule { } {
  inherit
    domains
    prefixes
    sauronWan
    subnets
    wanBridge
    lanDhcp
    hosts
    wireguard
    portForwards
    shireNics
    gandalfNics
    mkWireguardKeyArtifact
    ;
}
