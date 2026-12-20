#ps1_sysnative
$ErrorActionPreference = 'Continue'

# 1. Wait for NLA, mark network profile(s) Private, and enable Network Discovery (WS-Discovery)
for ($i = 0; $i -lt 30; $i++) {
    $profiles = Get-NetConnectionProfile -ErrorAction SilentlyContinue
    if ($profiles) {
        $profiles | Set-NetConnectionProfile -NetworkCategory Private
        break
    }
    Start-Sleep -Seconds 1
}
# Language-independent firewall groups for Network Discovery + File & Printer Sharing (en-us and ja-jp)
foreach ($fwGroup in @('@FirewallAPI.dll,-32752', '@FirewallAPI.dll,-28502')) {
    Get-NetFirewallRule -Group $fwGroup -ErrorAction SilentlyContinue |
        Where-Object { $_.Profile -match 'Private|Any' } |
        Enable-NetFirewallRule -ErrorAction SilentlyContinue
}
foreach ($svcName in @('fdPHost', 'FDResPub', 'SSDPSRV', 'upnphost')) {
    Set-Service -Name $svcName -StartupType Automatic -ErrorAction SilentlyContinue
    Start-Service -Name $svcName -ErrorAction SilentlyContinue
}
Set-SmbClientConfiguration -KeepConn 65535 -Force -ErrorAction SilentlyContinue

# 2. Reconcile declarative local (.nupkg on cidata) and community Chocolatey packages
$cidataVol = Get-Volume | Where-Object { $_.DriveLetter -and $_.FileSystemLabel -eq 'cidata' } | Select-Object -First 1
$chocoExe = 'C:\ProgramData\chocolatey\bin\choco.exe'
$hasPackages = $false
$localPkgs = @()
$chocoPkgs = @()
if ($cidataVol) {
    $pkgDir = "$($cidataVol.DriveLetter):\packages"
    $localJson = Join-Path $pkgDir 'local-packages.json'
    $chocoJson = Join-Path $pkgDir 'choco-packages.json'
    if (Test-Path $localJson) {
        $parsed = Get-Content -Raw $localJson | ConvertFrom-Json
        if ($parsed) { $localPkgs = @($parsed) }
    }
    if (Test-Path $chocoJson) {
        $parsed = Get-Content -Raw $chocoJson | ConvertFrom-Json
        if ($parsed) { $chocoPkgs = @($parsed) }
    }
    $hasPackages = ($localPkgs.Count -gt 0) -or ($chocoPkgs.Count -gt 0)
}

if ($hasPackages -and -not (Test-Path $chocoExe)) {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor 3072
    Set-ExecutionPolicy Bypass -Scope Process -Force
    Invoke-Expression ((New-Object System.Net.WebClient).DownloadString('https://community.chocolatey.org/install.ps1'))
}

if (Test-Path $chocoExe) {
    foreach ($pkg in $localPkgs) {
        $chocoArgs = @('upgrade', $pkg.id, '--version', $pkg.version, "--source=$pkgDir", '--allow-downgrade', '--no-progress', '-y')
        if ($pkg.version -match '-') { $chocoArgs += '--pre' }
        & $chocoExe @chocoArgs
    }
    foreach ($pkg in $chocoPkgs) {
        $chocoArgs = @('upgrade', $pkg.id, '--no-progress', '-y')
        if ($pkg.version) {
            $chocoArgs += @('--version', $pkg.version, '--allow-downgrade')
            if ($pkg.version -match '-') { $chocoArgs += '--pre' }
        }
        & $chocoExe @chocoArgs
    }
}
@extraUserData@
# 3. Register startup task and eject cidata CD-ROM once cloudbase-init finishes
if ($cidataVol) {
    $srcEject = "$($cidataVol.DriveLetter):\eject-cidata.ps1"
    if (Test-Path -LiteralPath $srcEject) {
        $onehostDir = 'C:\ProgramData\onehost'
        $dstEject = Join-Path $onehostDir 'eject-cidata.ps1'
        New-Item -ItemType Directory -Path $onehostDir -Force | Out-Null
        Copy-Item -LiteralPath $srcEject -Destination $dstEject -Force

        $taskAction = New-ScheduledTaskAction -Execute "$PSHOME\powershell.exe" -Argument "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$dstEject`""
        $taskTrigger = New-ScheduledTaskTrigger -AtStartup
        $taskPrincipal = New-ScheduledTaskPrincipal -UserId 'S-1-5-18' -LogonType ServiceAccount -RunLevel Highest
        $taskSettings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Hours 1)
        Register-ScheduledTask -TaskName 'Onehost-EjectCidata' -Action $taskAction -Trigger $taskTrigger -Principal $taskPrincipal -Settings $taskSettings -Force | Out-Null

        Start-Process -FilePath "$PSHOME\powershell.exe" -WindowStyle Hidden -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $dstEject
    }
}
