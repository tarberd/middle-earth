{
  mkFlakeModule,
  nixpkgs,
  super,
  ...
}:
let
  system = "x86_64-linux";
  pkgs = nixpkgs.legacyPackages.${system};
  mkChocoPackage = super.lib.mkChocoPackage;

  id = "winget-cli";
  version = "1.30.320";

  msixBundle = pkgs.fetchurl {
    name = "Microsoft.DesktopAppInstaller_8wekyb3d8bbwe.msixbundle";
    url = "https://github.com/microsoft/winget-cli/releases/download/v${version}/Microsoft.DesktopAppInstaller_8wekyb3d8bbwe.msixbundle";
    sha256 = "0g3sc8pgldsn287fnp9ig8kixh5rn7fhk9qjayb1hyvn9qd1drdj";
  };

  depsZip = pkgs.fetchurl {
    name = "DesktopAppInstaller_Dependencies-${version}.zip";
    url = "https://github.com/microsoft/winget-cli/releases/download/v${version}/DesktopAppInstaller_Dependencies.zip";
    sha256 = "1800nl9w2asawp8kfd7kqvjws9pphr7pja97yb14w86jhix1l81h";
  };

  licenseXml = pkgs.fetchurl {
    name = "License-${version}.xml";
    url = "https://github.com/microsoft/winget-cli/releases/download/v${version}/e53e159d00e04f729cc2180cffd1c02e_License1.xml";
    sha256 = "11gl07nv9j47zrhdckhhm2riafkw2h370fh1wvij9ps7xhc53cdw";
  };

  extractDep =
    outName: innerPath:
    pkgs.runCommand outName
      {
        nativeBuildInputs = [ pkgs.unzip ];
      }
      ''
        unzip -p "${depsZip}" "${innerPath}" > "$out"
      '';

  vcLibs = extractDep "Microsoft.VCLibs.140.00_x64.appx" "x64/Microsoft.VCLibs.140.00_14.0.33519.0_x64.appx";
  vcLibsUwp = extractDep "Microsoft.VCLibs.140.00.UWPDesktop_x64.appx" "x64/Microsoft.VCLibs.140.00.UWPDesktop_14.0.33728.0_x64.appx";
  winAppRuntime = extractDep "Microsoft.WindowsAppRuntime.1.8_x64.appx" "x64/Microsoft.WindowsAppRuntime.1.8_8000.616.304.0_x64.appx";

  nupkg = mkChocoPackage {
    inherit id version;
    title = "Windows Package Manager (WinGet ${version})";
    authors = "Microsoft Corporation";
    description = "Offline Session-0-safe Windows Package Manager (winget) ${version} with bundled x64 MSIX dependencies.";
    extraTools = { };
    sidecarFiles = {
      "Microsoft.DesktopAppInstaller_8wekyb3d8bbwe.msixbundle" = msixBundle;
      "License.xml" = licenseXml;
      "Microsoft.VCLibs.140.00_x64.appx" = vcLibs;
      "Microsoft.VCLibs.140.00.UWPDesktop_x64.appx" = vcLibsUwp;
      "Microsoft.WindowsAppRuntime.1.8_x64.appx" = winAppRuntime;
    };
    installScript = ''
      $ErrorActionPreference = 'Stop'
      $cidataVol = Get-Volume | Where-Object { $_.DriveLetter -and $_.FileSystemLabel -eq 'cidata' } | Select-Object -First 1
      if (-not $cidataVol) {
        throw "Could not locate mounted 'cidata' volume containing winget-cli payloads"
      }

      $payloadDir = "$($cidataVol.DriveLetter):\packages\${id}-${version}"
      $bundle = Join-Path $payloadDir 'Microsoft.DesktopAppInstaller_8wekyb3d8bbwe.msixbundle'
      $license = Join-Path $payloadDir 'License.xml'
      $deps = @(
        (Join-Path $payloadDir 'Microsoft.VCLibs.140.00_x64.appx'),
        (Join-Path $payloadDir 'Microsoft.VCLibs.140.00.UWPDesktop_x64.appx'),
        (Join-Path $payloadDir 'Microsoft.WindowsAppRuntime.1.8_x64.appx')
      )

      foreach ($file in @($bundle, $license) + $deps) {
        if (-not (Test-Path -LiteralPath $file)) {
          throw "Required winget-cli payload not found at $file"
        }
      }

      # Remove any previously provisioned DesktopAppInstaller so upgrades and downgrades are deterministic
      Get-AppxProvisionedPackage -Online |
        Where-Object { $_.DisplayName -eq 'Microsoft.DesktopAppInstaller' } |
        ForEach-Object {
          Remove-AppxProvisionedPackage -Online -AllUsers -PackageName $_.PackageName | Out-Null
        }

      Write-Host "Provisioning Microsoft.DesktopAppInstaller (winget ${version}) and x64 dependencies..."
      Add-AppxProvisionedPackage -Online `
        -PackagePath $bundle `
        -DependencyPackagePath $deps `
        -LicensePath $license | Out-Null
    '';
    uninstallScript = ''
      $ErrorActionPreference = 'Stop'
      Get-AppxProvisionedPackage -Online |
        Where-Object { $_.DisplayName -eq 'Microsoft.DesktopAppInstaller' } |
        ForEach-Object {
          Remove-AppxProvisionedPackage -Online -AllUsers -PackageName $_.PackageName | Out-Null
        }
    '';
  };
in
mkFlakeModule { } nupkg
