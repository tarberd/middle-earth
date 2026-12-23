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
    dmz = net.subnets.dmz;
  in
  {
    terraform.required_providers.incus = {
      source = "lxc/incus";
      version = ">= 0.1.0";
    };

    provider.incus = { };

    resource.incus_instance = lib.mapAttrs (name: cfg: {
      inherit name;
      inherit (cfg) image;
      running = true;

      config = {
        "boot.autostart" = toString cfg.autostart;
        "user.network-config" = ''
          version: 2
          ethernets:
            eth0:
              mtu: ${toString dmz.mtu}
              addresses:
                - ${cfg.ip4}/${toString dmz.prefixLen4}
                - ${cfg.ip6}/${toString dmz.prefixLen6}
              routes:
                - to: default
                  via: ${dmz.gateway4}
                - to: "::/0"
                  via: "${dmz.gateway6}"
              nameservers:
                addresses:
          ${lib.concatMapStringsSep "\n" (ns: "        - ${ns}") net.sauronWan.nameservers}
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
            parent = cfg.parentBridge;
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
    }) instances;
  }
)
