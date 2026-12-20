{
  mkFlakeModule,
  flake,
  ...
}:
mkFlakeModule { } (
  {
    lib,
    ...
  }:
  let
    net = flake.middle-earth.network;
    dmzHosts = lib.filterAttrs (_: host: host.subnet == "dmz") net.hosts;

    publicEndpoints = {
      vpn-shire = {
        name = "vpn.${net.domains.shire}";
        ipv4 = net.sauronWan.ipv4;
        ipv6 = net.wireguard.shire.ipv6;
      };
    }
    // lib.mapAttrs (hostName: host: {
      name = "${hostName}.${net.domains.root}";
      ipv4 = net.sauronWan.ipv4;
      ipv6 = host.ipv6;
    }) dmzHosts;

    mkRecord =
      {
        name,
        type,
        content,
      }:
      {
        zone_id = "\${data.cloudflare_zone.root.zone_id}";
        inherit name type content;
        ttl = 1;
        proxied = false;
      };

    dnsRecords = lib.concatMapAttrs (key: ep: {
      "${key}-a" = mkRecord {
        inherit (ep) name;
        type = "A";
        content = ep.ipv4;
      };
      "${key}-aaaa" = mkRecord {
        inherit (ep) name;
        type = "AAAA";
        content = ep.ipv6;
      };
    }) publicEndpoints;
  in
  {
    terraform.required_providers.cloudflare = {
      source = "cloudflare/cloudflare";
      version = ">= 5.0.0";
    };

    provider.cloudflare = { };

    data.cloudflare_zone.root = {
      filter = {
        name = net.domains.root;
      };
    };

    resource.cloudflare_dns_record = dnsRecords;
  }
)
