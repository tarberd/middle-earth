{
  mkFlakeModule,
  self,
  flake,
  ...
}:
mkFlakeModule
  {
    private = [
      ./intel-arc-pro
      ./lib
      ./looking-glass
      ./onehost
      ./shifting
      ./uup-converter
      ./virtio-win
      ./winget-cli
    ];
  }
  {
    x86_64-linux = {
      dns-tf = flake.dns.terraformConfiguration;
      gameservers-tf = flake.gameservers.terraformConfiguration;
      intel-arc-pro-driver = self.intel-arc-pro;
      looking-glass-b8 = self.looking-glass;
      onehost = self.onehost;
      onehost-manifest = flake.middle-earth.hosts.gandalf.virtualization.onehost.manifest;
      shifting = self.shifting;
      uup-converter = self.uup-converter;
      virtio-win = self.virtio-win;
      winget-cli = self.winget-cli;
    };
  }
