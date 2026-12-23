{
  mkFlakeModule,
  super,
  nixpkgs,
  ...
}:
let
  system = "x86_64-linux";
  pkgs = nixpkgs.legacyPackages.${system};

  upstreamVersion = "B8-rc1";
  chocoVersion = "0.8.0-rc1";

  src = pkgs.fetchurl {
    name = "looking-glass-${upstreamVersion}.tar.gz";
    url = "https://looking-glass.io/artifact/${upstreamVersion}/source";
    hash = "sha256-iCCnfBpo+CO+DBnbzdscOj5qCKOIkl2oFwNmW355+XE=";
  };

  iddZip = pkgs.fetchurl {
    name = "looking-glass-idd-${upstreamVersion}.zip";
    url = "https://looking-glass.io/artifact/${upstreamVersion}/idd";
    hash = "sha256-Zd0sPYc7KjzXrfEdDg+DreGPeWhxGrv7haQI1RTdtQ8=";
  };

  mkChocoPackage = super.mkChocoPackage;

  iddSetupExe =
    pkgs.runCommand "looking-glass-idd-setup-${upstreamVersion}.exe"
      {
        nativeBuildInputs = [ pkgs.unzip ];
      }
      ''
        unzip -p "${iddZip}" looking-glass-idd-setup.exe > "$out"
      '';

  # Extract lgidd.cat so chocolateyInstall.ps1 can validate its Authenticode chain and
  # trust the leaf publisher certificate in LocalMachine\TrustedPublisher before silent install
  # (otherwise SetupCopyOEMInfW fails in Session 0 with 0xe0000242).
  iddCatalog =
    pkgs.runCommand "lgidd-${upstreamVersion}.cat"
      {
        nativeBuildInputs = [ pkgs.p7zip ];
      }
      ''
        7z e -y "${iddSetupExe}" lgidd.cat >/dev/null
        cp lgidd.cat "$out"
      '';

  uninstallLookingGlassPs1 = super.mkRegistryUninstallPs1 {
    displayNamePattern = "Looking Glass*";
    extraArgs = "/S";
    fallbackArgs = "/S";
  };

  iddNupkg = mkChocoPackage {
    id = "looking-glass-idd";
    version = chocoVersion;
    title = "Looking Glass Indirect Display Driver (${upstreamVersion})";
    authors = "gnif";
    description = "Looking Glass ${upstreamVersion} Indirect Display Driver (IDD) with bundled IVSHMEM driver.";
    extraTools = {
      "looking-glass-idd-setup.exe" = iddSetupExe;
      "lgidd.cat" = iddCatalog;
    };
    sidecarFiles = { };
    installScript = ''
      $ErrorActionPreference = 'Stop'
      $toolsDir = Split-Path -Parent $MyInvocation.MyCommand.Definition
      $installer = Join-Path $toolsDir 'looking-glass-idd-setup.exe'
      $catalog = Join-Path $toolsDir 'lgidd.cat'

      # Trust the validated driver catalog publisher so non-interactive Session 0 driver staging succeeds
      $sig = Get-AuthenticodeSignature -FilePath $catalog
      if ($sig.Status -ne 'Valid' -or -not $sig.SignerCertificate) {
        throw "lgidd.cat Authenticode signature validation failed (status: $($sig.Status))"
      }
      $store = New-Object System.Security.Cryptography.X509Certificates.X509Store('TrustedPublisher', 'LocalMachine')
      $store.Open('ReadWrite')
      $store.Add($sig.SignerCertificate)
      $store.Close()

      # Cleanly uninstall any existing Looking Glass IDD / legacy host before installing
      # so upgrades and version rollbacks/downgrades always succeed deterministically.
      ${uninstallLookingGlassPs1}

      $proc = Start-Process -FilePath $installer -ArgumentList '/S', '/ivshmem' -Wait -PassThru
      # 0 = success, 12 = LGIDD_EXIT_RESTART_REQUIRED
      if ($proc.ExitCode -ne 0 -and $proc.ExitCode -ne 12) {
        throw "looking-glass-idd-setup.exe exited with code $($proc.ExitCode)"
      }
    '';
    uninstallScript = ''
      $ErrorActionPreference = 'Stop'
      ${uninstallLookingGlassPs1}
    '';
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
    passthru = (old.passthru or { }) // {
      inherit iddNupkg;
    };
  });
in
mkFlakeModule { } client
