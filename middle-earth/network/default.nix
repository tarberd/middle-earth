{
  mkFlakeModule,
  ...
}:
let
  domains = {
    root = "tarberd.me";
    shire = "shire.tarberd.me";
  };

  prefixes = {
    publicV6 = "2a0f:9400:738f::/48";
    ulaV6 = "fdef:3e6f:5416::/48";
    tunnelV4 = "10.100.0.0/16";
  };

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
    wgClients = {
      bridge = null;
      cidr4 = "10.100.3.0/24";
      prefixLen4 = 24;
      gateway4 = "10.100.3.1";
      cidr6 = "2a0f:9400:738f:3::/64";
      prefixLen6 = 64;
      gateway6 = "2a0f:9400:738f:3::1";
      mtu = 1420;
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

  hosts = {
    shire = {
      subnet = "lan";
      ipv4 = "10.101.10.1";
      ipv6 = "fdef:3e6f:5416:10::1";
      mac = null;
      fqdn = domains.shire;
      aliases = [ ];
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
      aliases = [ "palworld.${domains.root}" ];
      dhcpStatic = false;
    };
    factorio-trutas = {
      subnet = "dmz";
      ipv4 = "10.100.2.101";
      ipv6 = "2a0f:9400:738f:2::101";
      mac = null;
      fqdn = "factorio-trutas.${domains.shire}";
      aliases = [ "factorio.${domains.root}" ];
      dhcpStatic = false;
    };
  };

  wireguard = {
    listenPort = 51820;
    endpoint = "[${sauronWan.ipv6}]:51820";
    sauron = {
      publicKey = "avUBAFdY8UIrBI2+FewyfKUH9n5v/fevKBLpOTLmuAU=";
      ipv4 = "10.100.1.1";
      ipv6 = "2a0f:9400:738f:1::1";
    };
    # Active WireGuard peer on sauron for the home site ("gandalf" pre-cutover, "shire" post-cutover)
    activeHomePeer = "gandalf";
    homePeers = {
      gandalf = {
        publicKey = "VNpR6K59HlEE9CRAiDxTkbFyZ0e5HCG8a+x7uyAdTmg=";
        ipv4 = "10.100.1.2";
        ipv6 = "2a0f:9400:738f:1::2";
        allowedIPs = [
          "10.100.1.2/32"
          "2a0f:9400:738f:1::2/128"
          subnets.dmz.cidr4
          subnets.dmz.cidr6
        ];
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
in
mkFlakeModule { } {
  inherit
    domains
    prefixes
    sauronWan
    subnets
    hosts
    wireguard
    portForwards
    shireNics
    ;
}
