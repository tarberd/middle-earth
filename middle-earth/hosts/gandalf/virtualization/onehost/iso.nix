{
  mkFlakeModule,
  flake,
  nixpkgs,
  ...
}:
let
  system = "x86_64-linux";
  pkgs = nixpkgs.legacyPackages.${system};
  windows = flake.middle-earth.hosts.gandalf.virtualization.images.windows;

  cloudbaseInitMsi = pkgs.fetchurl {
    url = "https://www.cloudbase.it/downloads/CloudbaseInitSetup_1_1_6_x64.msi";
    name = "CloudbaseInitSetup_1_1_6_x64.msi";
    sha256 = "06isjc93n59ch3nwzyivngg4si2wbjkyc4kxssw6sycxq98vr0gg";
  };

  # Build a byte-for-byte deterministic ISO 9660 + Joliet + Rock Ridge image so
  # nixpkgs/xorriso bumps never alter <content_hash> when payload files are unchanged.
  mkDeterministicIso =
    {
      name,
      volumeLabel,
      populateScript,
    }:
    pkgs.runCommand name
      {
        nativeBuildInputs = [
          pkgs.findutils
          pkgs.xorriso
        ];
      }
      ''
        mkdir -p root
        ${populateScript}
        find root -exec touch -h -d @315532800 {} +
        TZ=UTC SOURCE_DATE_EPOCH=315532800 xorriso -as mkisofs \
          -o "$out" \
          -V "${volumeLabel}" \
          -p "ONEHOST" \
          -A "ONEHOST" \
          -J -r \
          --modification-date=1980010100000000 \
          root
      '';

  mkOemdrv =
    {
      flavor,
      edition,
      language,
    }:
    let
      autounattend = windows.mkAutounattendXml {
        inherit edition language;
        computerName = "WIN11-VM";
      };
      sysprep = windows.mkSysprepXml {
        inherit language;
      };
    in
    mkDeterministicIso {
      name = "oemdrv-${flavor}.iso";
      volumeLabel = "OEMDRV";
      populateScript = ''
        cp "${autounattend}" root/autounattend.xml
        cp "${sysprep}" root/sysprep.xml
        cp "${windows.provisionPs1}" root/provision.ps1
        cp "${windows.errorHandlerCmd}" root/ErrorHandler.cmd
        cp "${cloudbaseInitMsi}" root/CloudbaseInitSetup_1_1_6_x64.msi
        cp "${windows.cloudbaseInitConf}" root/cloudbase-init.conf
      '';
    };
in
mkFlakeModule { } {
  inherit
    mkDeterministicIso
    mkOemdrv
    ;
}
