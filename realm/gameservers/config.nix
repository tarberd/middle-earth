{
  mkFlakeModule,
  super,
  flake,
  ...
}:
mkFlakeModule { } (
  {
    lib,
    ...
  }:
  let
    instances = super.instances;
    net = flake.realm.network;
    storage = flake.realm.storage;
  in
  {
    terraform.required_providers.incus = {
      source = "lxc/incus";
      version = ">= 0.1.0";
    };

    provider.incus = { };

    resource.incus_instance = lib.mapAttrs (
      name: cfg:
      let
        subnet = net.subnets.${cfg.subnet};
      in
      {
        inherit name;
        inherit (cfg) image;
        running = true;

        config = {
          # Host systemd gameserver-<hostname>.service owns boot/shutdown orchestration (ADR-0023).
          "boot.autostart" = "false";
          "user.network-config" = ''
            version: 2
            ethernets:
              eth0:
                mtu: ${toString subnet.mtu}
                addresses:
                  - ${cfg.ip4}/${toString subnet.prefixLen4}
                  - ${cfg.ip6}/${toString subnet.prefixLen6}
                routes:
                  - to: default
                    via: ${subnet.gateway4}
                  - to: "::/0"
                    via: "${subnet.gateway6}"
                nameservers:
                  addresses:
            ${lib.concatMapStringsSep "\n" (ns: "        - ${ns}") net.upstreamDns}
          '';
        }
        // (lib.optionalAttrs (cfg.cpu != null) { "limits.cpu" = toString cfg.cpu; })
        // (lib.optionalAttrs (cfg.memory != null) { "limits.memory" = cfg.memory; })
        // cfg.extraConfig;

        device = [
          {
            name = "root";
            type = "disk";
            properties = {
              path = "/";
              pool = cfg.storagePool;
            };
          }
          {
            name = "eth0";
            type = "nic";
            properties = {
              nictype = "bridged";
              parent = subnet.bridge;
            };
          }
          {
            name = "saves";
            type = "disk";
            properties = {
              source = "${storage.stateDir "gameservers"}/saves/${name}";
              path = cfg.savesPath;
              shift = "true";
            };
          }
        ]
        ++ cfg.extraDevices;
      }
    ) instances;
  }
)
