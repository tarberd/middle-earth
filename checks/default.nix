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
  onehostPkg = flake.packages.${system}.onehost;

  nixSources = lib.fileset.toSource {
    root = ./..;
    fileset = lib.fileset.fileFilter (file: file.hasExt "nix") ./..;
  };

  mkTofuValidateCheck =
    {
      name,
      tofu,
      config,
    }:
    pkgs.runCommand "check-${name}"
      {
        nativeBuildInputs = [ tofu ];
      }
      ''
        cp "${config}" config.tf.json
        HOME="$TMPDIR" tofu init -backend=false
        HOME="$TMPDIR" tofu validate
        touch "$out"
      '';

  appPrograms = lib.mapAttrsToList (_name: app: app.program) flake.apps.${system};

  nixosChecks = lib.mapAttrs' (
    name: nixosCfg: lib.nameValuePair "nixos-${name}" nixosCfg.config.system.build.toplevel
  ) flake.nixosConfigurations;
in
mkFlakeModule { } {
  ${system} = {
    formatting =
      pkgs.runCommand "check-nixfmt"
        {
          nativeBuildInputs = [
            pkgs.findutils
            pkgs.nixfmt
          ];
        }
        ''
          find "${nixSources}" -name '*.nix' -exec nixfmt --check {} +
          touch "$out"
        '';
    dotman = flake.packages.${system}.dotman;
    onehost = onehostPkg;
    onehost-fmt =
      pkgs.runCommand "check-onehost-fmt"
        {
          nativeBuildInputs = [
            pkgs.cargo
            pkgs.rustfmt
          ];
        }
        ''
          cp -r "${onehostPkg.src}" src
          chmod -R u+w src
          cargo fmt --manifest-path src/Cargo.toml --all -- --check
          touch "$out"
        '';
    onehost-clippy = pkgs.stdenv.mkDerivation {
      name = "check-onehost-clippy";
      src = onehostPkg.src;
      cargoDeps = onehostPkg.cargoDeps;
      nativeBuildInputs = [
        pkgs.cargo
        pkgs.clippy
        pkgs.rustc
        pkgs.rustPlatform.cargoSetupHook
      ];
      buildPhase = ''
        runHook preBuild
        cargo clippy --offline --frozen --workspace --all-targets -- -D warnings
        runHook postBuild
      '';
      installPhase = ''
        touch "$out"
      '';
    };
    onehost-manifest =
      pkgs.runCommand "check-onehost-manifest"
        {
          nativeBuildInputs = [ onehostPkg ];
        }
        ''
          onehost validate --manifest "${flake.packages.${system}.onehost-manifest}"
          touch "$out"
        '';
    shifting = flake.packages.${system}.shifting;
    dns-tf = mkTofuValidateCheck {
      name = "dns-tf";
      tofu = flake.realm.dns.tofuWithPlugins;
      config = flake.packages.${system}.dns-tf;
    };
    gameservers-tf = mkTofuValidateCheck {
      name = "gameservers-tf";
      tofu = flake.realm.gameservers.tofuWithPlugins;
      config = flake.packages.${system}.gameservers-tf;
    };
    apps = pkgs.runCommand "check-apps" { } ''
      for prog in ${lib.escapeShellArgs appPrograms}; do
        test -x "$prog"
      done
      touch "$out"
    '';
  }
  // nixosChecks;
}
