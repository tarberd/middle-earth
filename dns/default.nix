{
  mkFlakeModule,
  self,
  terranix,
  nixpkgs,
  ...
}:
let
  system = "x86_64-linux";
  pkgs = nixpkgs.legacyPackages.${system};

  tofuWithPlugins = pkgs.opentofu.withPlugins (p: [
    p.cloudflare_cloudflare
  ]);

  terraformConfiguration = terranix.lib.terranixConfiguration {
    inherit system;
    modules = [ self.config ];
  };

  tokenPath = "/run/artifacts/cloudflare-dns/api_token";

  makeRunner =
    name: op:
    pkgs.writeShellApplication {
      inherit name;
      runtimeInputs = [
        tofuWithPlugins
        pkgs.coreutils
      ];
      text = ''
        if [ -z "''${CLOUDFLARE_API_TOKEN:-}" ]; then
          if [ -r "${tokenPath}" ]; then
            CLOUDFLARE_API_TOKEN="$(tr -d '[:space:]' < "${tokenPath}")"
            export CLOUDFLARE_API_TOKEN
          else
            echo "Cloudflare API token not found at ${tokenPath} (and CLOUDFLARE_API_TOKEN is unset)." >&2
            echo "Run 'nix run .#artifacts' to encrypt the token and deploy gandalf first." >&2
            exit 1
          fi
        fi

        STATE_DIR="''${TOFU_STATE_DIR:-''${XDG_STATE_HOME:-$HOME/.local/state}/middle-earth/dns}"
        mkdir -p "$STATE_DIR"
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
    ];
  }
  {
    inherit terraformConfiguration tofuWithPlugins;
    plan = makeRunner "dns-plan" "plan";
    apply = makeRunner "dns-apply" "apply";
    destroy = makeRunner "dns-destroy" "destroy";
  }
