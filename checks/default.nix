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
    onehost = flake.packages.x86_64-linux.onehost;
    shifting = flake.packages.x86_64-linux.shifting;
    gameservers-tf = flake.packages.x86_64-linux.gameservers-tf;
  };
}
