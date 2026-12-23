{
  mkFlakeModule,
  flake,
  nixpkgs,
  ...
}:
let
  system = "x86_64-linux";
  pkgs = nixpkgs.legacyPackages.${system};
  windows = flake.realm.hosts.gandalf.virtualization.windows;

  cloudbaseInitMsiName = "CloudbaseInitSetup_1_1_6_x64.msi";

  cloudbaseInitMsi = pkgs.fetchurl {
    url = "https://www.cloudbase.it/downloads/${cloudbaseInitMsiName}";
    name = cloudbaseInitMsiName;
    hash = "sha256-74G8UcKdeW241n0S5qdcXERN3rM7+s/tgCwVOxKTOho=";
  };

  provisionPs1 = windows.mkProvisionPs1 {
    inherit cloudbaseInitMsiName;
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
        cp "${provisionPs1}" root/provision.ps1
        cp "${windows.errorHandlerCmd}" root/ErrorHandler.cmd
        cp "${cloudbaseInitMsi}" "root/${cloudbaseInitMsiName}"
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
