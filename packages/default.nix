{
  mkFlakeModule,
  self,
  flake,
  ...
}:
mkFlakeModule
  {
    private = [
      ./dotman
      ./intel-arc-pro
      ./looking-glass
      ./mkChocoPackage.nix
      ./mkRegistryUninstallPs1.nix
      ./onehost
      ./shifting
      ./uup-converter
      ./virtio-win
      ./winget-cli
    ];
  }
  {
    x86_64-linux = {
      dns-tf = flake.realm.dns.terraformConfiguration;
      dotman = self.dotman;
      gameservers-tf = flake.realm.gameservers.terraformConfiguration;
      intel-arc-pro-driver = self.intel-arc-pro;
      looking-glass = self.looking-glass;
      onehost = self.onehost;
      onehost-manifest = flake.realm.hosts.gandalf.virtualization.onehost.manifest;
      shifting = self.shifting;
      uup-converter = self.uup-converter;
      virtio-win = self.virtio-win;
      winget-cli = self.winget-cli;
    };
  }
