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

  nixSources = lib.fileset.toSource {
    root = ./..;
    fileset = lib.fileset.fileFilter (file: file.hasExt "nix") ./..;
  };
in
mkFlakeModule { } {
  x86_64-linux = {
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
    dotman = flake.packages.x86_64-linux.dotman;
    onehost = flake.packages.x86_64-linux.onehost;
    shifting = flake.packages.x86_64-linux.shifting;
    dns-tf =
      pkgs.runCommand "check-dns-tf"
        {
          nativeBuildInputs = [ flake.realm.dns.tofuWithPlugins ];
        }
        ''
          cp "${flake.packages.x86_64-linux.dns-tf}" config.tf.json
          HOME="$TMPDIR" tofu init -backend=false
          HOME="$TMPDIR" tofu validate
          touch "$out"
        '';
    gameservers-tf =
      pkgs.runCommand "check-gameservers-tf"
        {
          nativeBuildInputs = [ flake.realm.gameservers.tofuWithPlugins ];
        }
        ''
          cp "${flake.packages.x86_64-linux.gameservers-tf}" config.tf.json
          HOME="$TMPDIR" tofu init -backend=false
          HOME="$TMPDIR" tofu validate
          touch "$out"
        '';
  };
}
