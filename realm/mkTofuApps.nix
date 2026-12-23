{
  mkFlakeModule,
  flake,
  nixpkgs,
  ...
}:
let
  system = "x86_64-linux";
  pkgs = nixpkgs.legacyPackages.${system};
  lib = pkgs.lib;
  storage = flake.realm.storage;
in
mkFlakeModule { } (
  {
    namePrefix,
    stateSubdir,
    tofuWithPlugins,
    terraformConfiguration,
    extraRuntimeInputs,
    preInitScript,
    preApplyScript,
  }:
  let
    makeRunner =
      op:
      pkgs.writeShellApplication {
        name = "${namePrefix}-${op}";
        runtimeInputs = [ tofuWithPlugins ] ++ extraRuntimeInputs;
        text = ''
          ${preInitScript}
          STATE_DIR="''${TOFU_STATE_DIR:-${storage.stateDir "tofu"}/${stateSubdir}}"
          mkdir -p "$STATE_DIR"
          ${lib.optionalString (op == "apply") preApplyScript}
          ln -sf "${terraformConfiguration}" "$STATE_DIR/config.tf.json"
          cd "$STATE_DIR"
          rm -f .terraform.lock.hcl
          tofu init
          tofu ${op} "$@"
        '';
      };
  in
  {
    plan = makeRunner "plan";
    apply = makeRunner "apply";
    destroy = makeRunner "destroy";
  }
)
