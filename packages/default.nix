{
  mkFlakeModule,
  self,
  flake,
  ...
}:
mkFlakeModule {
  private = [
    ./looking-glass
    ./onehost
    ./uup-converter
    ./virtio-win
  ];
} {
  x86_64-linux = {
    gameservers-tf = flake.gameservers.terraformConfiguration;
    default = flake.gameservers.terraformConfiguration;
    looking-glass-b8 = self.looking-glass;
    onehost = self.onehost;
    onehost-manifest = flake.middle-earth.hosts.gandalf.virtualization.onehost.manifest;
    uup-converter = self.uup-converter;
    virtio-win = self.virtio-win;
  };
}
