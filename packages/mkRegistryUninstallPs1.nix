{
  mkFlakeModule,
  ...
}:
# Generates a PowerShell snippet that uninstalls any existing Windows software
# whose registry DisplayName matches `displayNamePattern`.
mkFlakeModule { } (
  {
    displayNamePattern,
    extraArgs,
    fallbackArgs,
  }:
  ''
    $uninstallKeys = @(
      'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*',
      'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*'
    )
    $existing = Get-ItemProperty $uninstallKeys -ErrorAction SilentlyContinue |
      Where-Object { $_.DisplayName -like '${displayNamePattern}' -and $_.UninstallString }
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
        $argList = if ($extra) { "$extra ${extraArgs}" } else { "${fallbackArgs}" }
        Start-Process -FilePath $exe -ArgumentList $argList -Wait
      }
    }
  ''
)
