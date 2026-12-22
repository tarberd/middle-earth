{
  mkFlakeModule,
  flake,
  ...
}:
let
  net = flake.realm.network;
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
}
