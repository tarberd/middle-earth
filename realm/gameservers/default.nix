{
  mkFlakeModule,
  self,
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

  makeRunner =
    name: op:
    pkgs.writeShellApplication {
      inherit name;
      runtimeInputs = [ tofuWithPlugins ];
      text = ''
        STATE_DIR="''${TOFU_STATE_DIR:-''${XDG_STATE_HOME:-$HOME/.local/state}/middle-earth/gameservers}"
        mkdir -p "$STATE_DIR"
        ${lib.optionalString (op == "apply") ''
          mkdir -p ${lib.escapeShellArgs saveDirs}
        ''}
        ln -sf "${terraformConfiguration}" "$STATE_DIR/config.tf.json"
        cd "$STATE_DIR"
        tofu init
        tofu ${op} "$@"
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
  {
    inherit terraformConfiguration tofuWithPlugins;
    plan = makeRunner "gameservers-plan" "plan";
    apply = makeRunner "gameservers-apply" "apply";
    destroy = makeRunner "gameservers-destroy" "destroy";
    buildPalworldImage = self.palworld.buildApp;
  }
