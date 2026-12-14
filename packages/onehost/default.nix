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
  uupConverter = flake.packages.${system}.uup-converter;
  onehostPkg = pkgs.rustPlatform.buildRustPackage {
    pname = "onehost";
    version = "0.1.0";
    # Only what cargo needs, so that editing this file does not rebuild the package
    src = lib.fileset.toSource {
      root = ./.;
      fileset = lib.fileset.unions [
        ./Cargo.toml
        ./Cargo.lock
        ./clippy.toml
        ./src
        ./tests
        ./test-support
      ];
    };
    cargoLock.lockFile = ./Cargo.lock;
    nativeBuildInputs = [ pkgs.makeWrapper ];
    nativeCheckInputs = [
      pkgs.qemu-utils
      pkgs.libvirt
    ];
    postInstall = ''
      wrapProgram $out/bin/onehost \
        --prefix PATH : ${
          lib.makeBinPath [
            pkgs.libvirt
            pkgs.qemu_kvm
            pkgs.swtpm
            pkgs.aria2
            pkgs.curl
            pkgs.cabextract
            pkgs.cdrtools
            pkgs.p7zip
            pkgs.wimlib
            uupConverter
          ]
        }
    '';
    passthru.nixosModule = import ./module.nix { defaultPackage = onehostPkg; };
  };
in
mkFlakeModule { } onehostPkg
