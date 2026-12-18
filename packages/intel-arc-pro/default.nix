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

  id = "intel-arc-pro-driver";
  version = "32.0.101.9261";
  exeName = "gfx_win_101.9261.exe";

  driverExe = pkgs.fetchurl {
    name = exeName;
    url = "https://downloadmirror.intel.com/934965/${exeName}";
    sha256 = "192wmjfqkcwi3p7br9k9dhbhp13iqsrc435a28d4gr8j6mbc0nci";
  };

  nupkg = mkChocoPackage {
    inherit id version;
    title = "Intel Arc & Arc Pro Graphics Driver (${version} WHQL)";
    authors = "Intel Corporation";
    description = "Official Intel Windows DCH graphics driver ${version} (WHQL) supporting Intel Arc Pro B70 (Battlemage G31) SR-IOV virtual functions.";
    extraTools = { };
    sidecarFiles = {
      "${exeName}" = driverExe;
    };
    installScript = ''
      $ErrorActionPreference = 'Stop'
      $cidataVol = Get-Volume | Where-Object { $_.DriveLetter -and $_.FileSystemLabel -eq 'cidata' } | Select-Object -First 1
      if (-not $cidataVol) {
        throw "Could not locate mounted 'cidata' volume containing ${exeName}"
      }

      $installer = Join-Path "$($cidataVol.DriveLetter):\packages\${id}-${version}" '${exeName}'
      if (-not (Test-Path -LiteralPath $installer)) {
        throw "Intel graphics installer not found at $installer"
      }

      Write-Host "Running Intel Arc Pro driver installer (${version}) from $installer..."
      $proc = Start-Process -FilePath $installer `
        -ArgumentList '--silent', '--overwrite', '--noExtras', '--terminateProcesses' `
        -Wait -PassThru

      Write-Host "Intel graphics installer exited with code $($proc.ExitCode)"
      # 0 / 1000 = success; 14 / 1014 = Intel REBOOT_REQUIRED; 18 / 1018 = Intel SHUTDOWN_REQUIRED; 3010 = Windows ERROR_SUCCESS_REBOOT_REQUIRED
      # (Intel's .NET bootstrapper offsets Installer.exe exit codes by +1000)
      $validExitCodes = @(0, 14, 18, 1000, 1014, 1018, 3010)
      if ($validExitCodes -notcontains $proc.ExitCode) {
        throw "${exeName} exited with code $($proc.ExitCode) (see C:\ProgramData\Intel\GFXInstaller)"
      }
    '';
    uninstallScript = ''
      $ErrorActionPreference = 'Stop'
      $uninstallKeys = @(
        'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*',
        'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*'
      )
      $existing = Get-ItemProperty $uninstallKeys -ErrorAction SilentlyContinue |
        Where-Object { $_.DisplayName -like 'Intel*Graphics Driver*' -and $_.UninstallString }
      foreach ($entry in $existing) {
        $raw = $entry.UninstallString.Trim()
        if ($raw -match '^"([^"]+)"\s*(.*)$') {
          $exe = $Matches[1]
          $extra = $Matches[2]
        } else {
          $exe = $raw
          $extra = ""
        }
        if (Test-Path -LiteralPath $exe) {
          $argList = if ($extra) { "$extra --silent" } else { "--uninstall --silent" }
          Start-Process -FilePath $exe -ArgumentList $argList -Wait
        }
      }
    '';
  };
in
mkFlakeModule { } nupkg
