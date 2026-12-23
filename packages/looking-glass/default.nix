{
  mkFlakeModule,
  nixpkgs,
  ...
}:
let
  system = "x86_64-linux";
  pkgs = nixpkgs.legacyPackages.${system};

  upstreamVersion = "B8-rc1";

  src = pkgs.fetchurl {
    name = "looking-glass-${upstreamVersion}.tar.gz";
    url = "https://looking-glass.io/artifact/${upstreamVersion}/source";
    hash = "sha256-iCCnfBpo+CO+DBnbzdscOj5qCKOIkl2oFwNmW355+XE=";
  };

  client = pkgs.looking-glass-client.overrideAttrs (old: {
    version = upstreamVersion;
    inherit src;
    patches = [ ];
    buildInputs = (old.buildInputs or [ ]) ++ [
      pkgs.fuse3
      pkgs.libunwind
      pkgs.elfutils
    ];
    postUnpack = ''
      export sourceRoot="looking-glass-${upstreamVersion}/client"
    '';
    postInstall = "";
  });
in
mkFlakeModule { } client
