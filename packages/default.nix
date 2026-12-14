{
  mkFlakeModule,
  self,
  flake,
  ...
}:
mkFlakeModule {
  private = [
    ./onehost
    ./virtio-win
  ];
} {
  x86_64-linux = {
    gameservers-tf = flake.gameservers.terraformConfiguration;
    default = flake.gameservers.terraformConfiguration;
    onehost = self.onehost;
    onehost-manifest = flake.middle-earth.hosts.gandalf.virtualization.onehost.manifest;
    virtio-win = self.virtio-win;
  };
}
