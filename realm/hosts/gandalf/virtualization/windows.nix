{
  mkFlakeModule,
  nixpkgs,
  ...
}:
let
  system = "x86_64-linux";
  pkgs = nixpkgs.legacyPackages.${system};
  lib = pkgs.lib;

  normalizeLang =
    lang:
    let
      parts = lib.splitString "-" lang;
    in
    if builtins.length parts == 2 then
      "${lib.toLower (builtins.elemAt parts 0)}-${lib.toUpper (builtins.elemAt parts 1)}"
    else
      lang;

  mkAutounattendXml =
    {
      edition,
      language,
      computerName,
      virtioDriveLetter,
    }:
    let
      cleanEdition = lib.toLower edition;
      productKey =
        if cleanEdition == "professional" || cleanEdition == "pro" then
          "W269N-WFGWX-YVC9B-4J6C9-T83GX"
        else
          throw "Unsupported Windows edition: '${edition}'. Only 'professional' is currently supported.";
      langTag = normalizeLang language;
    in
    pkgs.writeText "autounattend-${cleanEdition}-${langTag}-${computerName}.xml" ''
      <?xml version="1.0" encoding="utf-8"?>
      <unattend xmlns="urn:schemas-microsoft-com:unattend" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
        <settings pass="windowsPE">
          <component name="Microsoft-Windows-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <DiskConfiguration>
              <Disk wcm:action="add">
                <DiskID>0</DiskID>
                <WillWipeDisk>true</WillWipeDisk>
                <CreatePartitions>
                  <CreatePartition wcm:action="add">
                    <Order>1</Order>
                    <Type>EFI</Type>
                    <Size>512</Size>
                  </CreatePartition>
                  <CreatePartition wcm:action="add">
                    <Order>2</Order>
                    <Type>MSR</Type>
                    <Size>16</Size>
                  </CreatePartition>
                  <CreatePartition wcm:action="add">
                    <Order>3</Order>
                    <Type>Primary</Type>
                    <Extend>true</Extend>
                  </CreatePartition>
                </CreatePartitions>
                <ModifyPartitions>
                  <ModifyPartition wcm:action="add">
                    <Order>1</Order>
                    <PartitionID>1</PartitionID>
                    <Format>FAT32</Format>
                    <Label>System</Label>
                  </ModifyPartition>
                  <ModifyPartition wcm:action="add">
                    <Order>2</Order>
                    <PartitionID>2</PartitionID>
                  </ModifyPartition>
                  <ModifyPartition wcm:action="add">
                    <Order>3</Order>
                    <PartitionID>3</PartitionID>
                    <Format>NTFS</Format>
                    <Label>Windows</Label>
                    <Letter>C</Letter>
                  </ModifyPartition>
                </ModifyPartitions>
              </Disk>
            </DiskConfiguration>
            <DynamicUpdate>
              <Enable>false</Enable>
              <WillShowUI>Never</WillShowUI>
            </DynamicUpdate>
            <ImageInstall>
              <OSImage>
                <InstallFrom>
                  <MetaData wcm:action="add">
                    <Key>/IMAGE/INDEX</Key>
                    <Value>1</Value>
                  </MetaData>
                </InstallFrom>
                <InstallTo>
                  <DiskID>0</DiskID>
                  <PartitionID>3</PartitionID>
                </InstallTo>
                <WillShowUI>OnError</WillShowUI>
              </OSImage>
            </ImageInstall>
            <UserData>
              <AcceptEula>true</AcceptEula>
              <ProductKey>
                <Key>${productKey}</Key>
                <WillShowUI>Never</WillShowUI>
              </ProductKey>
            </UserData>
            <RunSynchronous>
              <RunSynchronousCommand wcm:action="add">
                <Order>1</Order>
                <Path>reg add HKLM\SYSTEM\Setup\LabConfig /v BypassTPMCheck /t REG_DWORD /d 1 /f</Path>
              </RunSynchronousCommand>
              <RunSynchronousCommand wcm:action="add">
                <Order>2</Order>
                <Path>reg add HKLM\SYSTEM\Setup\LabConfig /v BypassSecureBootCheck /t REG_DWORD /d 1 /f</Path>
              </RunSynchronousCommand>
              <RunSynchronousCommand wcm:action="add">
                <Order>3</Order>
                <Path>reg add HKLM\SYSTEM\Setup\LabConfig /v BypassRAMCheck /t REG_DWORD /d 1 /f</Path>
              </RunSynchronousCommand>
              <RunSynchronousCommand wcm:action="add">
                <Order>4</Order>
                <Path>reg add HKLM\SYSTEM\Setup\LabConfig /v BypassStorageCheck /t REG_DWORD /d 1 /f</Path>
              </RunSynchronousCommand>
              <RunSynchronousCommand wcm:action="add">
                <Order>5</Order>
                <Path>reg add HKLM\SYSTEM\Setup\LabConfig /v BypassCPUCheck /t REG_DWORD /d 1 /f</Path>
              </RunSynchronousCommand>
              <RunSynchronousCommand wcm:action="add">
                <Order>6</Order>
                <Path>cmd /c (for %d in (C D E F G H) do (if exist %d:\viostor\w11\amd64\viostor.inf drvload %d:\viostor\w11\amd64\viostor.inf &amp; if exist %d:\vioscsi\w11\amd64\vioscsi.inf drvload %d:\vioscsi\w11\amd64\vioscsi.inf &amp; if exist %d:\NetKVM\w11\amd64\netkvm.inf drvload %d:\NetKVM\w11\amd64\netkvm.inf)) &amp; exit /b 0</Path>
              </RunSynchronousCommand>
              <RunSynchronousCommand wcm:action="add">
                <Order>7</Order>
                <Path>cmd /c reg add "HKLM\SYSTEM\CurrentControlSet\Enum\ACPI\PNP0501\1\Device Parameters" /v PortName /t REG_SZ /d COM1 /f &amp; pnputil /restart-device "ACPI\PNP0501\1" &amp; mode COM1: baud=115200 parity=n data=8 stop=1 &amp; echo ==^&gt; [WinPE] VirtIO drivers loaded; starting unattended Windows 11 Setup... &gt; COM1 &amp; exit /b 0</Path>
              </RunSynchronousCommand>
            </RunSynchronous>
          </component>
          <component name="Microsoft-Windows-International-Core-WinPE" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <SetupUILanguage>
              <UILanguage>${langTag}</UILanguage>
            </SetupUILanguage>
            <InputLocale>${langTag}</InputLocale>
            <SystemLocale>${langTag}</SystemLocale>
            <UILanguage>${langTag}</UILanguage>
            <UserLocale>${langTag}</UserLocale>
          </component>
        </settings>
        <settings pass="offlineServicing">
          <component name="Microsoft-Windows-PnpCustomizationsNonWinPE" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <DriverPaths>
              <PathAndCredentials wcm:action="add" wcm:keyValue="1">
                <Path>${virtioDriveLetter}:\viostor\w11\amd64</Path>
              </PathAndCredentials>
              <PathAndCredentials wcm:action="add" wcm:keyValue="2">
                <Path>${virtioDriveLetter}:\vioscsi\w11\amd64</Path>
              </PathAndCredentials>
              <PathAndCredentials wcm:action="add" wcm:keyValue="3">
                <Path>${virtioDriveLetter}:\NetKVM\w11\amd64</Path>
              </PathAndCredentials>
            </DriverPaths>
          </component>
        </settings>
        <settings pass="specialize">
          <component name="Microsoft-Windows-International-Core" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <InputLocale>${langTag}</InputLocale>
            <SystemLocale>${langTag}</SystemLocale>
            <UILanguage>${langTag}</UILanguage>
            <UserLocale>${langTag}</UserLocale>
          </component>
          <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <ComputerName>${computerName}</ComputerName>
            <TimeZone>W. Europe Standard Time</TimeZone>
          </component>
        </settings>
        <settings pass="oobeSystem">
          <component name="Microsoft-Windows-International-Core" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <InputLocale>${langTag}</InputLocale>
            <SystemLocale>${langTag}</SystemLocale>
            <UILanguage>${langTag}</UILanguage>
            <UserLocale>${langTag}</UserLocale>
          </component>
          <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <OOBE>
              <HideEULAPage>true</HideEULAPage>
              <HideLocalAccountScreen>true</HideLocalAccountScreen>
              <HideOEMRegistrationScreen>true</HideOEMRegistrationScreen>
              <HideOnlineAccountScreens>true</HideOnlineAccountScreens>
              <HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE>
              <NetworkLocation>Home</NetworkLocation>
              <ProtectYourPC>3</ProtectYourPC>
              <SkipUserOOBE>true</SkipUserOOBE>
              <SkipMachineOOBE>true</SkipMachineOOBE>
            </OOBE>
            <UserAccounts>
              <LocalAccounts>
                <LocalAccount wcm:action="add">
                  <Description>Administrator</Description>
                  <DisplayName>Admin</DisplayName>
                  <Group>Administrators</Group>
                  <Name>Admin</Name>
                  <Password>
                    <Value></Value>
                    <PlainText>true</PlainText>
                  </Password>
                </LocalAccount>
              </LocalAccounts>
            </UserAccounts>
            <AutoLogon>
              <Enabled>true</Enabled>
              <LogonCount>2</LogonCount>
              <Username>Admin</Username>
              <Password>
                <Value></Value>
                <PlainText>true</PlainText>
              </Password>
            </AutoLogon>
            <FirstLogonCommands>
              <SynchronousCommand wcm:action="add">
                <Order>1</Order>
                <CommandLine>powershell.exe -ExecutionPolicy Bypass -NoProfile -Command "Get-Volume | Where-Object { $_.DriveLetter } | ForEach-Object { $p = $_.DriveLetter + ':\provision.ps1'; if (Test-Path $p) { &amp; $p } }"</CommandLine>
                <Description>Run Golden Image Provisioning</Description>
              </SynchronousCommand>
            </FirstLogonCommands>
          </component>
        </settings>
      </unattend>
    '';

  mkSysprepXml =
    {
      language,
    }:
    let
      langTag = normalizeLang language;
    in
    pkgs.writeText "sysprep-${langTag}.xml" ''
      <?xml version="1.0" encoding="utf-8"?>
      <unattend xmlns="urn:schemas-microsoft-com:unattend" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State">
        <settings pass="specialize">
          <component name="Microsoft-Windows-International-Core" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <InputLocale>${langTag}</InputLocale>
            <SystemLocale>${langTag}</SystemLocale>
            <UILanguage>${langTag}</UILanguage>
            <UserLocale>${langTag}</UserLocale>
          </component>
          <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <TimeZone>W. Europe Standard Time</TimeZone>
          </component>
        </settings>
        <settings pass="oobeSystem">
          <component name="Microsoft-Windows-International-Core" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <InputLocale>${langTag}</InputLocale>
            <SystemLocale>${langTag}</SystemLocale>
            <UILanguage>${langTag}</UILanguage>
            <UserLocale>${langTag}</UserLocale>
          </component>
          <component name="Microsoft-Windows-Shell-Setup" processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS">
            <OOBE>
              <HideEULAPage>true</HideEULAPage>
              <HideLocalAccountScreen>true</HideLocalAccountScreen>
              <HideOEMRegistrationScreen>true</HideOEMRegistrationScreen>
              <HideOnlineAccountScreens>true</HideOnlineAccountScreens>
              <HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE>
              <NetworkLocation>Home</NetworkLocation>
              <ProtectYourPC>3</ProtectYourPC>
              <SkipUserOOBE>true</SkipUserOOBE>
              <SkipMachineOOBE>true</SkipMachineOOBE>
            </OOBE>
            <AutoLogon>
              <Enabled>true</Enabled>
              <LogonCount>1</LogonCount>
              <Username>Admin</Username>
              <Password>
                <Value></Value>
                <PlainText>true</PlainText>
              </Password>
            </AutoLogon>
          </component>
        </settings>
      </unattend>
    '';

  cloudbaseInitConf = pkgs.writeText "cloudbase-init.conf" ''
    [DEFAULT]
    username=Admin
    groups=Administrators
    inject_user_password=false
    first_logon_behaviour=no
    bsdtar_path=C:\Program Files\Cloudbase Solutions\Cloudbase-Init\bin\bsdtar.exe
    mtools_path=C:\Program Files\Cloudbase Solutions\Cloudbase-Init\bin\
    verbose=true
    debug=true
    logdir=C:\Program Files\Cloudbase Solutions\Cloudbase-Init\log\
    logfile=cloudbase-init.log
    default_log_levels=comtypes=INFO,suds=INFO,iso8601=WARN,requests=WARN
    logging_serial_port_settings=COM1,115200,N,8
    mtu_use_dhcp_config=true
    ntp_use_dhcp_config=true
    local_scripts_path=C:\Program Files\Cloudbase Solutions\Cloudbase-Init\LocalScripts\
    metadata_services=cloudbaseinit.metadata.services.nocloudservice.NoCloudConfigDriveService
    plugins=cloudbaseinit.plugins.common.sethostname.SetHostNamePlugin,cloudbaseinit.plugins.common.networkconfig.NetworkConfigPlugin,cloudbaseinit.plugins.common.userdata.UserDataPlugin,cloudbaseinit.plugins.common.localscripts.LocalScriptsPlugin
    allow_reboot=true
    stop_service_on_exit=false
    check_latest_version=false

    [config_drive]
    types=iso
    locations=cdrom
  '';

  mkProvisionPs1 =
    {
      cloudbaseInitMsiName,
    }:
    pkgs.writeText "provision.ps1" ''
      $ErrorActionPreference = "Continue"

      $script:ComPort = $null
      try {
          $script:ComPort = New-Object System.IO.Ports.SerialPort "COM1", 115200, "None", 8, "One"
          $script:ComPort.Open()
      } catch {}

      function Log($msg) {
          Write-Host $msg
          try {
              if ($script:ComPort -and $script:ComPort.IsOpen) {
                  $script:ComPort.WriteLine($msg)
              } else {
                  cmd /c "echo $msg > COM1" 2>$null
              }
          } catch {}
      }

      function Close-ComPort {
          try {
              if ($script:ComPort -and $script:ComPort.IsOpen) {
                  $script:ComPort.Close()
              }
          } catch {}
      }

      function Log-WindowsVersion {
          try {
              $cv = Get-ItemProperty "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion"
              Log "--> Windows Version: $($cv.ProductName) $($cv.DisplayVersion) (Build $($cv.CurrentBuild).$($cv.UBR))"
          } catch {}
      }

      function Fail-Build($msg) {
          Log "[ERROR] $msg"
          Log "ONEHOST_BUILD_FAILED: $msg"
          Close-ComPort
          Start-Sleep -Seconds 2
          Start-Process -FilePath "$env:SystemRoot\System32\shutdown.exe" -ArgumentList "/s", "/t", "0", "/f" -Wait
          exit 1
      }

      Log-WindowsVersion

      Log "==> [1/4] Installing VirtIO Guest Tools..."
      $virtioVol = Get-Volume | Where-Object { $_.DriveLetter -and (Test-Path ($_.DriveLetter + ':\virtio-win-guest-tools.exe')) } | Select-Object -First 1
      if (-not $virtioVol) {
          Fail-Build "Could not locate virtio-win-guest-tools.exe on any mounted volume."
      }
      Log "--> Found VirtIO media on $($virtioVol.DriveLetter):, launching installer..."
      $virtioProc = Start-Process -FilePath ($virtioVol.DriveLetter + ':\virtio-win-guest-tools.exe') -ArgumentList "/install", "/passive", "/norestart" -Wait -PassThru
      if (@(0, 3010) -notcontains $virtioProc.ExitCode) {
          Fail-Build "virtio-win-guest-tools.exe exited with code $($virtioProc.ExitCode)."
      }
      Log "--> VirtIO Guest Tools installation complete (exit $($virtioProc.ExitCode))."

      $scriptVol = Get-Volume | Where-Object { $_.DriveLetter -and (Test-Path ($_.DriveLetter + ':\provision.ps1')) } | Select-Object -First 1
      if (-not $scriptVol) {
          Fail-Build "Could not locate OEMDRV volume containing provision.ps1."
      }

      Log "==> [2/4] Installing and configuring Cloudbase-Init..."
      $cbMsi = $scriptVol.DriveLetter + ':\${cloudbaseInitMsiName}'
      if (-not (Test-Path -LiteralPath $cbMsi)) {
          Fail-Build "Cloudbase-Init MSI not found at $cbMsi."
      }
      Log "--> Installing $cbMsi..."
      $msiProc = Start-Process -FilePath "msiexec.exe" -ArgumentList "/i", "`"$cbMsi`"", "/qn", "/norestart", "USERNAME=Admin", "USERGROUPS=Administrators", "RUN_SERVICE_AS_LOCAL_SYSTEM=1", "SERIALPORTNAME=COM1" -Wait -PassThru
      if (@(0, 3010) -notcontains $msiProc.ExitCode) {
          Fail-Build "Cloudbase-Init MSI exited with code $($msiProc.ExitCode)."
      }
      Log "--> Cloudbase-Init MSI exited with code $($msiProc.ExitCode)."
      Stop-Service -Name cloudbase-init -Force -ErrorAction SilentlyContinue
      $cbConfDir = "C:\Program Files\Cloudbase Solutions\Cloudbase-Init\conf"
      New-Item -ItemType Directory -Path $cbConfDir -Force | Out-Null
      $srcConf = $scriptVol.DriveLetter + ':\cloudbase-init.conf'
      if (-not (Test-Path -LiteralPath $srcConf)) {
          Fail-Build "cloudbase-init.conf not found at $srcConf."
      }
      Copy-Item -Path $srcConf -Destination (Join-Path $cbConfDir "cloudbase-init.conf") -Force
      # Keep service Manual during Sysprep specialize/OOBE so it never races with Windows Setup;
      # SetupComplete.cmd enables and starts it once OOBE finishes.
      Set-Service -Name cloudbase-init -StartupType Manual -ErrorAction SilentlyContinue
      $setupScriptsDir = "$env:SystemRoot\Setup\Scripts"
      New-Item -ItemType Directory -Path $setupScriptsDir -Force | Out-Null
      $setupComplete = "@echo off`r`nsc config cloudbase-init start= auto`r`nnet start cloudbase-init`r`n"
      Set-Content -Path (Join-Path $setupScriptsDir "SetupComplete.cmd") -Value $setupComplete -Encoding Ascii
      Log "--> Cloudbase-Init configured for NoCloud (cidata) datasource with SetupComplete.cmd handoff."

      Log "==> [3/4] Tuning system power, privacy, and removing OneDrive..."
      powercfg /setactive 8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c
      powercfg /change standby-timeout-ac 0
      powercfg /change monitor-timeout-ac 0
      powercfg /hibernate off

      Set-Service -Name wuauserv -StartupType Disabled -ErrorAction SilentlyContinue

      # Remove OneDrive from the build profile and prevent first-login auto-install
      Stop-Process -Name OneDrive -Force -ErrorAction SilentlyContinue
      foreach ($odSetup in @("$env:SystemRoot\System32\OneDriveSetup.exe", "$env:SystemRoot\SysWOW64\OneDriveSetup.exe")) {
          if (Test-Path -LiteralPath $odSetup) {
              Start-Process -FilePath $odSetup -ArgumentList "/uninstall" -Wait -ErrorAction SilentlyContinue
          }
      }
      reg.exe delete "HKCU\Software\Microsoft\Windows\CurrentVersion\Run" /v OneDriveSetup /f 2>$null | Out-Null

      # Disable Start Menu Bing/web search suggestions system-wide, for Admin, and for future users
      reg.exe add "HKLM\SOFTWARE\Policies\Microsoft\Windows\Explorer" /v DisableSearchBoxSuggestions /t REG_DWORD /d 1 /f | Out-Null
      reg.exe add "HKLM\SOFTWARE\Policies\Microsoft\Windows\Windows Search" /v DisableWebSearch /t REG_DWORD /d 1 /f | Out-Null
      reg.exe add "HKLM\SOFTWARE\Policies\Microsoft\Windows\Windows Search" /v ConnectedSearchUseWeb /t REG_DWORD /d 0 /f | Out-Null
      reg.exe add "HKCU\Software\Policies\Microsoft\Windows\Explorer" /v DisableSearchBoxSuggestions /t REG_DWORD /d 1 /f | Out-Null

      reg.exe load HKU\DefaultUser "C:\Users\Default\NTUSER.DAT" | Out-Null
      if ($LASTEXITCODE -eq 0) {
          reg.exe delete "HKU\DefaultUser\Software\Microsoft\Windows\CurrentVersion\Run" /v OneDriveSetup /f 2>$null | Out-Null
          reg.exe add "HKU\DefaultUser\Software\Policies\Microsoft\Windows\Explorer" /v DisableSearchBoxSuggestions /t REG_DWORD /d 1 /f | Out-Null
          reg.exe unload HKU\DefaultUser | Out-Null
          Log "--> Removed OneDriveSetup and disabled Bing search suggestions in Default User hive."
      } else {
          Log "--> WARN: Failed to load Default User NTUSER.DAT (exit $LASTEXITCODE)."
      }

      Log "==> [4/4] Generalizing Base Image with Sysprep..."

      $sysprepXml = $scriptVol.DriveLetter + ':\sysprep.xml'
      if (-not (Test-Path -LiteralPath $sysprepXml)) {
          Fail-Build "sysprep.xml not found at $sysprepXml."
      }
      $sysprepDst = "$env:SystemRoot\System32\Sysprep\unattend.xml"
      Log "--> Installing unattended answer file to $sysprepDst for post-sysprep OOBE automation..."
      Copy-Item -Path $sysprepXml -Destination $sysprepDst -Force
      Log-WindowsVersion
      Log "ONEHOST_BUILD_SUCCESS"
      Close-ComPort
      Start-Sleep -Seconds 5
      $sysprepProc = Start-Process -FilePath "$env:SystemRoot\System32\Sysprep\sysprep.exe" -ArgumentList "/generalize", "/oobe", "/shutdown", "/quiet" -Wait -PassThru
      # If Sysprep returned instead of shutting down the VM, report failure and force poweroff.
      cmd /c "echo ONEHOST_BUILD_FAILED: sysprep exited with code $($sysprepProc.ExitCode) > COM1" 2>$null
      Start-Sleep -Seconds 2
      Start-Process -FilePath "$env:SystemRoot\System32\shutdown.exe" -ArgumentList "/s", "/t", "0", "/f" -Wait
      exit 1
    '';
in
mkFlakeModule { } {
  inherit
    mkAutounattendXml
    mkSysprepXml
    mkProvisionPs1
    cloudbaseInitConf
    ;
}
