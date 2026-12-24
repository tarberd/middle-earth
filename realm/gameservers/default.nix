{
  mkFlakeModule,
  self,
  super,
  flake,
  terranix,
  nixpkgs,
  ...
}:
let
  system = "x86_64-linux";
  pkgs = nixpkgs.legacyPackages.${system};
  lib = pkgs.lib;

  tofuWithPlugins = pkgs.opentofu.withPlugins (p: [
    p.lxc_incus
  ]);

  terraformConfiguration = terranix.lib.terranixConfiguration {
    inherit system;
    modules = [ self.config ];
  };

  storage = flake.realm.storage;
  saveDirs = map (name: "${storage.stateDir "gameservers"}/saves/${name}") (
    builtins.attrNames self.instances
  );

  apps = super.mkTofuApps {
    namePrefix = "gameservers";
    stateSubdir = "gameservers";
    inherit tofuWithPlugins terraformConfiguration;
    extraRuntimeInputs = [ ];
    preInitScript = "";
    preApplyScript = ''
      mkdir -p ${lib.escapeShellArgs saveDirs}
    '';
  };
in
mkFlakeModule
  {
    private = [
      ./config.nix
      ./instances.nix
      ./palworld.nix
    ];
  }
  (
    {
      inherit terraformConfiguration tofuWithPlugins;
      instanceNames = builtins.attrNames self.instances;
      buildPalworldImage = self.palworld.buildApp;
    }
    // apps
  )
