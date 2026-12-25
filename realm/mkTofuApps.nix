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
          if [ -n "''${TOFU_STATE_DIR:-}" ]; then
            STATE_DIR="$TOFU_STATE_DIR"
            mkdir -p "$STATE_DIR"
          else
            if ! mountpoint -q "${storage.state}"; then
              echo "[ERROR] ${storage.state} is not mounted; refusing to read or write OpenTofu state on rootfs." >&2
              exit 1
            fi
            if [ ! -d "$TOFU_ROOT" ]; then
              echo "[ERROR] $TOFU_ROOT does not exist. Run 'nixos-rebuild switch' first so it is provisioned as a Btrfs subvolume." >&2
              exit 1
            fi
            STATE_DIR="$TOFU_ROOT/${stateSubdir}"
            LEGACY_STATE="''${XDG_STATE_HOME:-$HOME/.local/state}/middle-earth/${stateSubdir}/terraform.tfstate"
            if [ ! -f "$STATE_DIR/terraform.tfstate" ] && [ -f "$LEGACY_STATE" ]; then
              echo "[ERROR] Legacy OpenTofu state found at $LEGACY_STATE but $STATE_DIR/terraform.tfstate is missing." >&2
              echo "Migrate your state files into $STATE_DIR before running ${namePrefix}-${op}." >&2
              exit 1
            fi
            mkdir -p "$STATE_DIR"
          fi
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
