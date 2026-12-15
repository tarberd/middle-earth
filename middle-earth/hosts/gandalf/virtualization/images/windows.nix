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
              <RunSynchronousCommand wcm:action="add">
                <Order>8</Order>
                <Path>cmd /c (for %d in (D E F G H) do if exist %d:\ErrorHandler.cmd (mkdir C:\Windows\Setup\Scripts 2&gt;nul &amp; copy /y %d:\ErrorHandler.cmd C:\Windows\Setup\Scripts\ErrorHandler.cmd)) &amp; exit /b 0</Path>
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
                <Path>F:\viostor\w11\amd64</Path>
              </PathAndCredentials>
              <PathAndCredentials wcm:action="add" wcm:keyValue="2">
                <Path>F:\vioscsi\w11\amd64</Path>
              </PathAndCredentials>
              <PathAndCredentials wcm:action="add" wcm:keyValue="3">
                <Path>F:\NetKVM\w11\amd64</Path>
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
      computerName,
      enableCloudbaseInit ? false,
    }:
    let
      langTag = normalizeLang language;
    in
    pkgs.writeText "sysprep-${langTag}-${computerName}.xml" ''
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
            ${lib.optionalString (!enableCloudbaseInit) "<ComputerName>${computerName}</ComputerName>\n      "}<TimeZone>W. Europe Standard Time</TimeZone>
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

  errorHandlerCmd = pkgs.writeText "ErrorHandler.cmd" ''
    @echo off
    echo ============================================================ > COM1
    echo [ERROR] Windows Setup encountered a fatal error! >> COM1
    echo ============================================================ >> COM1
    if exist C:\Windows\Panther\setuperr.log (
      echo --- C:\Windows\Panther\setuperr.log --- >> COM1
      type C:\Windows\Panther\setuperr.log >> COM1
    )
    if exist C:\Windows\Panther\UnattendGC\setuperr.log (
      echo --- C:\Windows\Panther\UnattendGC\setuperr.log --- >> COM1
      type C:\Windows\Panther\UnattendGC\setuperr.log >> COM1
    )
    if exist C:\Windows\Panther\setupact.log (
      echo --- Tail of C:\Windows\Panther\setupact.log --- >> COM1
      powershell -Command "Get-Content C:\Windows\Panther\setupact.log -Tail 60" >> COM1
    )
    echo ============================================================ >> COM1
  '';

  provisionPs1 = pkgs.writeText "provision.ps1" ''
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

    Log-WindowsVersion

    Log "==> [1/4] Installing VirtIO Guest Tools..."
    $virtioVol = Get-Volume | Where-Object { $_.DriveLetter -and (Test-Path ($_.DriveLetter + ':\virtio-win-guest-tools.exe')) } | Select-Object -First 1
    if ($virtioVol) {
        Log "--> Found VirtIO media on $($virtioVol.DriveLetter):, launching installer..."
        Start-Process -FilePath ($virtioVol.DriveLetter + ':\virtio-win-guest-tools.exe') -ArgumentList "/install", "/passive", "/norestart" -Wait
        Log "--> VirtIO Guest Tools installation complete."
    }

    Log "==> [2/4] Installing Looking Glass Host (if provided in OEMDRV)..."
    $scriptVol = Get-Volume | Where-Object { $_.DriveLetter -and (Test-Path ($_.DriveLetter + ':\provision.ps1')) } | Select-Object -First 1
    if ($scriptVol) {
        $scriptDrive = $scriptVol.DriveLetter
        $lgZip = $scriptDrive + ':\looking-glass-host.zip'
        $lgExe = $scriptDrive + ':\looking-glass-host-setup.exe'

        if (Test-Path $lgExe) {
            Start-Process -FilePath $lgExe -ArgumentList "/S" -Wait
            Log "--> Looking Glass Host installed via setup.exe."
        } elseif (Test-Path $lgZip) {
            $dest = "C:\Program Files\Looking Glass (host)"
            New-Item -ItemType Directory -Path $dest -Force | Out-Null
            Expand-Archive -Path $lgZip -DestinationPath $dest -Force
            $hostBin = Join-Path $dest "looking-glass-host.exe"
            if (Test-Path $hostBin) {
                Start-Process -FilePath $hostBin -ArgumentList "--install" -Wait
                Log "--> Looking Glass Host service installed."
            }
        }
    }

    Log "==> [3/4] Tuning system power and service settings..."
    powercfg /setactive 8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c
    powercfg /change standby-timeout-ac 0
    powercfg /change monitor-timeout-ac 0
    powercfg /hibernate off

    Set-Service -Name wuauserv -StartupType Disabled -ErrorAction SilentlyContinue

    Log "==> [4/4] Generalizing golden image with Sysprep..."

    if ($scriptVol) {
        $sysprepXml = $scriptVol.DriveLetter + ':\sysprep.xml'
        if (Test-Path $sysprepXml) {
            $sysprepDst = "$env:SystemRoot\System32\Sysprep\unattend.xml"
            Log "--> Installing unattended answer file to $sysprepDst for post-sysprep OOBE automation..."
            Copy-Item -Path $sysprepXml -Destination $sysprepDst -Force
        }
    }
    Log-WindowsVersion
    Close-ComPort
    Start-Sleep -Seconds 5
    Start-Process -FilePath "$env:SystemRoot\System32\Sysprep\sysprep.exe" -ArgumentList "/generalize", "/oobe", "/shutdown", "/quiet" -Wait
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

  provisionCloudbasePs1 = pkgs.writeText "provision.ps1" ''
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

    Log-WindowsVersion

    Log "==> [1/5] Installing VirtIO Guest Tools..."
    $virtioVol = Get-Volume | Where-Object { $_.DriveLetter -and (Test-Path ($_.DriveLetter + ':\virtio-win-guest-tools.exe')) } | Select-Object -First 1
    if ($virtioVol) {
        Log "--> Found VirtIO media on $($virtioVol.DriveLetter):, launching installer..."
        Start-Process -FilePath ($virtioVol.DriveLetter + ':\virtio-win-guest-tools.exe') -ArgumentList "/install", "/passive", "/norestart" -Wait
        Log "--> VirtIO Guest Tools installation complete."
    }

    Log "==> [2/5] Installing Looking Glass Host (if provided in OEMDRV)..."
    $scriptVol = Get-Volume | Where-Object { $_.DriveLetter -and (Test-Path ($_.DriveLetter + ':\provision.ps1')) } | Select-Object -First 1
    if ($scriptVol) {
        $scriptDrive = $scriptVol.DriveLetter
        $lgZip = $scriptDrive + ':\looking-glass-host.zip'
        $lgExe = $scriptDrive + ':\looking-glass-host-setup.exe'

        if (Test-Path $lgExe) {
            Start-Process -FilePath $lgExe -ArgumentList "/S" -Wait
            Log "--> Looking Glass Host installed via setup.exe."
        } elseif (Test-Path $lgZip) {
            $dest = "C:\Program Files\Looking Glass (host)"
            New-Item -ItemType Directory -Path $dest -Force | Out-Null
            Expand-Archive -Path $lgZip -DestinationPath $dest -Force
            $hostBin = Join-Path $dest "looking-glass-host.exe"
            if (Test-Path $hostBin) {
                Start-Process -FilePath $hostBin -ArgumentList "--install" -Wait
                Log "--> Looking Glass Host service installed."
            }
        }
    }

    Log "==> [3/5] Installing and configuring Cloudbase-Init..."
    if ($scriptVol) {
        $cbMsi = $scriptVol.DriveLetter + ':\CloudbaseInitSetup_1_1_6_x64.msi'
        if (Test-Path $cbMsi) {
            Log "--> Installing $cbMsi..."
            $msiProc = Start-Process -FilePath "msiexec.exe" -ArgumentList "/i", "`"$cbMsi`"", "/qn", "/norestart", "USERNAME=Admin", "USERGROUPS=Administrators", "RUN_SERVICE_AS_LOCAL_SYSTEM=1", "SERIALPORTNAME=COM1" -Wait -PassThru
            Log "--> Cloudbase-Init MSI exited with code $($msiProc.ExitCode)."
            Stop-Service -Name cloudbase-init -Force -ErrorAction SilentlyContinue
            $cbConfDir = "C:\Program Files\Cloudbase Solutions\Cloudbase-Init\conf"
            New-Item -ItemType Directory -Path $cbConfDir -Force | Out-Null
            $srcConf = $scriptVol.DriveLetter + ':\cloudbase-init.conf'
            if (Test-Path $srcConf) {
                Copy-Item -Path $srcConf -Destination (Join-Path $cbConfDir "cloudbase-init.conf") -Force
            }
            # Keep service Manual during Sysprep specialize/OOBE so it never races with Windows Setup;
            # SetupComplete.cmd enables and starts it once OOBE finishes.
            Set-Service -Name cloudbase-init -StartupType Manual -ErrorAction SilentlyContinue
            $setupScriptsDir = "$env:SystemRoot\Setup\Scripts"
            New-Item -ItemType Directory -Path $setupScriptsDir -Force | Out-Null
            $setupComplete = "@echo off`r`nsc config cloudbase-init start= auto`r`nnet start cloudbase-init`r`n"
            Set-Content -Path (Join-Path $setupScriptsDir "SetupComplete.cmd") -Value $setupComplete -Encoding Ascii
            Log "--> Cloudbase-Init configured for NoCloud (cidata) datasource with SetupComplete.cmd handoff."
        }
    }

    Log "==> [4/5] Tuning system power and service settings..."
    powercfg /setactive 8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c
    powercfg /change standby-timeout-ac 0
    powercfg /change monitor-timeout-ac 0
    powercfg /hibernate off

    Set-Service -Name wuauserv -StartupType Disabled -ErrorAction SilentlyContinue

    Log "==> [5/5] Generalizing golden image with Sysprep..."

    if ($scriptVol) {
        $sysprepXml = $scriptVol.DriveLetter + ':\sysprep.xml'
        if (Test-Path $sysprepXml) {
            $sysprepDst = "$env:SystemRoot\System32\Sysprep\unattend.xml"
            Log "--> Installing unattended answer file to $sysprepDst for post-sysprep OOBE automation..."
            Copy-Item -Path $sysprepXml -Destination $sysprepDst -Force
        }
    }
    Log-WindowsVersion
    Close-ComPort
    Start-Sleep -Seconds 5
    Start-Process -FilePath "$env:SystemRoot\System32\Sysprep\sysprep.exe" -ArgumentList "/generalize", "/oobe", "/shutdown", "/quiet" -Wait
  '';
in
mkFlakeModule { } {
  inherit
    mkAutounattendXml
    mkSysprepXml
    provisionPs1
    provisionCloudbasePs1
    cloudbaseInitConf
    errorHandlerCmd
    ;
}
