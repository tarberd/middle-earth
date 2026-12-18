{
  mkFlakeModule,
  nixpkgs,
  ...
}:
let
  system = "x86_64-linux";
  pkgs = nixpkgs.legacyPackages.${system};
  lib = pkgs.lib;

  upstreamVersion = "B8-rc1";
  chocoVersion = "0.8.0-rc1";

  src = pkgs.fetchurl {
    name = "looking-glass-${upstreamVersion}.tar.gz";
    url = "https://looking-glass.io/artifact/${upstreamVersion}/source";
    sha256 = "0wgrg5z5nrh32yl5v4l8lc46lgis3kdwvnqr1jz27y3839yaf848";
  };

  iddZip = pkgs.fetchurl {
    name = "looking-glass-idd-${upstreamVersion}.zip";
    url = "https://looking-glass.io/artifact/${upstreamVersion}/idd";
    sha256 = "03xmvlada254hpxvn6kid1wqzqddhc7hw7gimpbkqaivhwyjrpb5";
  };

  # Pure Nix builder producing an offline, hash-verified Chocolatey .nupkg archive.
  mkChocoPackage =
    {
      id,
      version,
      title ? id,
      authors ? "middle-earth",
      description ? title,
      installScript,
      uninstallScript ? "",
      extraTools ? { },
    }:
    let
      filename = "${id}.${version}.nupkg";
      nuspec = pkgs.writeText "${id}.nuspec" ''
        <?xml version="1.0" encoding="utf-8"?>
        <package xmlns="http://schemas.microsoft.com/packaging/2015/06/nuspec.xsd">
          <metadata>
            <id>${id}</id>
            <version>${version}</version>
            <title>${title}</title>
            <authors>${authors}</authors>
            <description>${description}</description>
          </metadata>
          <files>
            <file src="tools\**" target="tools" />
          </files>
        </package>
      '';
      installPs1 = pkgs.writeText "chocolateyInstall.ps1" installScript;
      uninstallPs1 = pkgs.writeText "chocolateyUninstall.ps1" uninstallScript;
    in
    pkgs.runCommand filename
      {
        nativeBuildInputs = [ pkgs.zip ];
        passthru = {
          inherit id version filename;
        };
      }
      ''
        mkdir -p pkg/tools
        cp "${nuspec}" "pkg/${id}.nuspec"
        cp "${installPs1}" "pkg/tools/chocolateyInstall.ps1"
        ${lib.optionalString (uninstallScript != "") ''
          cp "${uninstallPs1}" "pkg/tools/chocolateyUninstall.ps1"
        ''}
        ${lib.concatStringsSep "\n" (
          lib.mapAttrsToList (name: path: ''
            cp "${path}" "pkg/tools/${name}"
          '') extraTools
        )}
        (cd pkg && zip -q -r "$out" .)
      '';

  iddSetupExe = pkgs.runCommand "looking-glass-idd-setup-${upstreamVersion}.exe"
    {
      nativeBuildInputs = [ pkgs.unzip ];
    }
    ''
      unzip -p "${iddZip}" looking-glass-idd-setup.exe > "$out"
    '';

  # Extract lgidd.cat so chocolateyInstall.ps1 can validate its Authenticode chain and
  # trust the leaf publisher certificate in LocalMachine\TrustedPublisher before silent install
  # (otherwise SetupCopyOEMInfW fails in Session 0 with 0xe0000242).
  iddCatalog = pkgs.runCommand "lgidd-${upstreamVersion}.cat"
    {
      nativeBuildInputs = [ pkgs.p7zip ];
    }
    ''
      7z e -y "${iddSetupExe}" lgidd.cat >/dev/null
      cp lgidd.cat "$out"
    '';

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
      $uninstallKeys = @(
        'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*',
        'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*'
      )
      $existing = Get-ItemProperty $uninstallKeys -ErrorAction SilentlyContinue |
        Where-Object { $_.DisplayName -like 'Looking Glass*' -and $_.UninstallString }
      foreach ($entry in $existing) {
        $raw = $entry.UninstallString.Trim()
        if ($raw -match '^"([^"]+)"\s*(.*)$') {
          $exe = $Matches[1]
          $extra = $Matches[2]
        } else {
          $exe = $raw
          $extra = ""
        }
        if (Test-Path $exe) {
          $argList = if ($extra) { "$extra /S" } else { "/S" }
          Start-Process -FilePath $exe -ArgumentList $argList -Wait
        }
      }

      $proc = Start-Process -FilePath $installer -ArgumentList '/S', '/ivshmem' -Wait -PassThru
      # 0 = success, 12 = LGIDD_EXIT_RESTART_REQUIRED
      if ($proc.ExitCode -ne 0 -and $proc.ExitCode -ne 12) {
        throw "looking-glass-idd-setup.exe exited with code $($proc.ExitCode)"
      }
    '';
    uninstallScript = ''
      $ErrorActionPreference = 'Stop'
      $uninstallKeys = @(
        'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*',
        'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*'
      )
      $existing = Get-ItemProperty $uninstallKeys -ErrorAction SilentlyContinue |
        Where-Object { $_.DisplayName -like 'Looking Glass*' -and $_.UninstallString }
      foreach ($entry in $existing) {
        $raw = $entry.UninstallString.Trim()
        if ($raw -match '^"([^"]+)"\s*(.*)$') {
          $exe = $Matches[1]
          $extra = $Matches[2]
        } else {
          $exe = $raw
          $extra = ""
        }
        if (Test-Path $exe) {
          $argList = if ($extra) { "$extra /S" } else { "/S" }
          Start-Process -FilePath $exe -ArgumentList $argList -Wait
        }
      }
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
      inherit
        upstreamVersion
        chocoVersion
        iddNupkg
        iddSetupExe
        mkChocoPackage
        ;
    };
  });
in
mkFlakeModule { } client
