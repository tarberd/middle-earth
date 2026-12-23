{
  mkFlakeModule,
  self,
  ...
}:
mkFlakeModule
  {
    public = [
      ./virtio-win.nix
    ];
    private = [
      ./mkChocoPackage.nix
      ./mkRegistryUninstallPs1.nix
      ./intel-arc-pro.nix
      ./looking-glass-idd.nix
      ./winget-cli.nix
    ];
  }
  {
    localPackages = {
      intel-arc-pro-driver = self.intel-arc-pro;
      looking-glass-idd = self.looking-glass-idd;
      winget-cli = self.winget-cli;
    };
  }
