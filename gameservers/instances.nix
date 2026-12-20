{
  mkFlakeModule,
  flake,
  ...
}:
let
  net = flake.middle-earth.network;
in
mkFlakeModule { } {
  palworld-arnh = {
    image = "palworld/v1";
    ip4 = net.hosts.palworld-arnh.ipv4;
    ip6 = net.hosts.palworld-arnh.ipv6;
    cpu = 4;
    memory = "16GiB";
    autostart = true;
    storagePool = "servers";
    parentBridge = net.subnets.dmz.bridge;
    savesPath = "/data";
    extraConfig = { };
    extraDevices = [ ];
  };

  factorio-trutas = {
    image = "images:archlinux/cloud";
    ip4 = net.hosts.factorio-trutas.ipv4;
    ip6 = net.hosts.factorio-trutas.ipv6;
    cpu = 2;
    memory = "4GiB";
    autostart = true;
    storagePool = "servers";
    parentBridge = net.subnets.dmz.bridge;
    savesPath = "/data";
    extraConfig = { };
    extraDevices = [ ];
  };
}
