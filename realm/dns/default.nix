{
  mkFlakeModule,
  self,
  super,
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

  apps = super.mkTofuApps {
    namePrefix = "dns";
    stateSubdir = "dns";
    inherit tofuWithPlugins terraformConfiguration;
    extraRuntimeInputs = [ pkgs.coreutils ];
    preInitScript = ''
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
    '';
    preApplyScript = "";
  };
in
mkFlakeModule
  {
    private = [
      ./config.nix
    ];
  }
  (
    {
      inherit terraformConfiguration tofuWithPlugins;
    }
    // apps
  )
