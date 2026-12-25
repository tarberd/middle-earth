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
        runtimeInputs = [
          tofuWithPlugins
          pkgs.util-linux
        ]
        ++ extraRuntimeInputs;
        text = ''
          ${preInitScript}
          TOFU_ROOT="${storage.stateDir "tofu"}"
          if ! mountpoint -q "${storage.state}"; then
            echo "[ERROR] ${storage.state} is not mounted; refusing to read or write OpenTofu state on rootfs." >&2
            exit 1
          fi
          if [ ! -d "$TOFU_ROOT" ]; then
            echo "[ERROR] $TOFU_ROOT does not exist. Run 'nixos-rebuild switch' first so it is provisioned as a Btrfs subvolume." >&2
            exit 1
          fi
          STATE_DIR="$TOFU_ROOT/${stateSubdir}"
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
