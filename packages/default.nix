{
  mkFlakeModule,
  self,
  flake,
  ...
}:
mkFlakeModule {
  private = [
    ./onehost
    ./uup-converter
    ./virtio-win
  ];
} {
  x86_64-linux = {
    gameservers-tf = flake.gameservers.terraformConfiguration;
    default = flake.gameservers.terraformConfiguration;
    onehost = self.onehost;
    onehost-manifest = flake.middle-earth.hosts.gandalf.virtualization.onehost.manifest;
    uup-converter = self.uup-converter;
    virtio-win = self.virtio-win;
  };
}
