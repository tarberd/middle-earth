{
  mkFlakeModule,
  nixpkgs,
  ...
}:
let
  system = "x86_64-linux";
  pkgs = nixpkgs.legacyPackages.${system};
  lib = pkgs.lib;
  pyPkgs = pkgs.python3Packages;
in
mkFlakeModule { } (
  pyPkgs.buildPythonApplication {
    pname = "dotman";
    version = "0.1.0";
    pyproject = true;
    src = lib.fileset.toSource {
      root = ./.;
      fileset = lib.fileset.unions [
        ./pyproject.toml
        ./dotman
        ./tests
      ];
    };
    build-system = [ pyPkgs.poetry-core ];
    pythonRelaxDeps = [ "typer" ];
    dependencies = [
      pyPkgs.typer
      pyPkgs.toml
    ];
    nativeCheckInputs = [ pyPkgs.pytestCheckHook ];
    meta.mainProgram = "dotman";
  }
)
