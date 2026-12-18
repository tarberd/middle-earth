{
  mkFlakeModule,
  flake,
  nixpkgs,
  ...
}:
let
  system = "x86_64-linux";
  pkgs = nixpkgs.legacyPackages.${system};
  lib = pkgs.lib;

  windows = flake.middle-earth.hosts.gandalf.virtualization.images.windows;
  instances = flake.middle-earth.hosts.gandalf.virtualization.instances;
  onehostPkg = flake.packages.x86_64-linux.onehost;
  virtioWinIso = flake.packages.x86_64-linux.virtio-win;
  lookingGlassB8 = flake.packages.x86_64-linux.looking-glass-b8;
  intelArcProDriver = flake.packages.x86_64-linux.intel-arc-pro-driver;

  localPackageRegistry = {
    intel-arc-pro-driver = intelArcProDriver;
    looking-glass-idd = lookingGlassB8.iddNupkg;
  };

  lookingGlassHostZip = pkgs.fetchurl {
    url = "https://looking-glass.io/artifact/B7/host";
    name = "looking-glass-host.zip";
    sha256 = "06vv0jzf4frw25z788a59dbm0v409gfnp61nm5m1sps01id5lhf2";
  };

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
      autounattend,
      sysprep,
      provision,
      extraFiles,
    }:
    mkDeterministicIso {
      name = "oemdrv-${flavor}.iso";
      volumeLabel = "OEMDRV";
      populateScript = ''
        cp "${autounattend}" root/autounattend.xml
        cp "${sysprep}" root/sysprep.xml
        cp "${provision}" root/provision.ps1
        cp "${windows.errorHandlerCmd}" root/ErrorHandler.cmd

        ${lib.concatStringsSep "\n" (
          lib.mapAttrsToList (name: path: ''
            cp "${path}" "root/${name}"
          '') extraFiles
        )}
      '';
    };

  mkSeedIso =
    {
      name,
      uuid,
      hostname,
      localPackages,
      chocoPackages,
      userData,
      networkConfig,
    }:
    let
      resolvedLocalPackages = map (
        pkgName:
        if builtins.hasAttr pkgName localPackageRegistry then
          localPackageRegistry.${pkgName}
        else
          throw "Unknown local Chocolatey package '${pkgName}' in cloudInit.localPackages for instance '${name}'"
      ) localPackages;

      localPackagesMeta = map (pkg: {
        inherit (pkg) id version filename;
      }) resolvedLocalPackages;

      chocoPackagesMeta = map (pkg: {
        inherit (pkg) id version;
      }) chocoPackages;

      localPackagesJson = pkgs.writeText "local-packages-${name}.json" (
        builtins.toJSON localPackagesMeta
      );
      chocoPackagesJson = pkgs.writeText "choco-packages-${name}.json" (
        builtins.toJSON chocoPackagesMeta
      );

      ejectCidataPs1 = pkgs.writeText "eject-cidata.ps1" ''
        $ErrorActionPreference = 'Continue'

        # Wait for cloudbase-init to start on this boot (or finish logging after boot), then stop.
        $bootTime = (Get-CimInstance Win32_OperatingSystem).LastBootUpTime
        $cbLog = 'C:\Program Files\Cloudbase Solutions\Cloudbase-Init\log\cloudbase-init.log'

        for ($i = 0; $i -lt 60; $i++) {
            $svc = Get-Service -Name 'cloudbase-init' -ErrorAction SilentlyContinue
            if ($svc -and $svc.Status -eq 'Running') { break }
            if ((Test-Path -LiteralPath $cbLog) -and ((Get-Item -LiteralPath $cbLog).LastWriteTime -ge $bootTime)) { break }
            Start-Sleep -Seconds 1
        }

        # Wait up to 30 minutes for cloudbase-init to finish provisioning before ejecting cidata.
        for ($i = 0; $i -lt 900; $i++) {
            $svc = Get-Service -Name 'cloudbase-init' -ErrorAction SilentlyContinue
            if (-not $svc -or $svc.Status -ne 'Running') { break }
            Start-Sleep -Seconds 2
        }

        $cidataVol = Get-Volume | Where-Object { $_.DriveLetter -and $_.FileSystemLabel -eq 'cidata' } | Select-Object -First 1
        if (-not $cidataVol) { exit 0 }

        $drivePath = "\\.\$($cidataVol.DriveLetter):"

        Add-Type -TypeDefinition @"
        using System;
        using System.Runtime.InteropServices;

        public static class CdEject {
            [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
            static extern IntPtr CreateFile(
                string lpFileName, uint dwDesiredAccess, uint dwShareMode,
                IntPtr lpSecurityAttributes, uint dwCreationDisposition,
                uint dwFlagsAndAttributes, IntPtr hTemplateFile);

            [DllImport("kernel32.dll", SetLastError = true)]
            static extern bool DeviceIoControl(
                IntPtr hDevice, uint dwIoControlCode,
                IntPtr lpInBuffer, uint nInBufferSize,
                IntPtr lpOutBuffer, uint nOutBufferSize,
                out uint lpBytesReturned, IntPtr lpOverlapped);

            [DllImport("kernel32.dll", SetLastError = true)]
            static extern bool CloseHandle(IntPtr hObject);

            public static bool Eject(string volumePath) {
                const uint GENERIC_READ = 0x80000000;
                const uint FILE_SHARE_READ = 0x00000001;
                const uint FILE_SHARE_WRITE = 0x00000002;
                const uint OPEN_EXISTING = 3;
                const uint FSCTL_LOCK_VOLUME = 0x00090018;
                const uint FSCTL_DISMOUNT_VOLUME = 0x00090020;
                const uint IOCTL_STORAGE_MEDIA_REMOVAL = 0x002D4804;
                const uint IOCTL_STORAGE_EJECT_MEDIA = 0x002D4808;

                IntPtr h = CreateFile(volumePath, GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, IntPtr.Zero, OPEN_EXISTING, 0, IntPtr.Zero);
                if (h == IntPtr.Zero || h == new IntPtr(-1)) {
                    return false;
                }
                try {
                    uint bytes = 0;
                    DeviceIoControl(h, FSCTL_LOCK_VOLUME, IntPtr.Zero, 0, IntPtr.Zero, 0, out bytes, IntPtr.Zero);
                    DeviceIoControl(h, FSCTL_DISMOUNT_VOLUME, IntPtr.Zero, 0, IntPtr.Zero, 0, out bytes, IntPtr.Zero);
                    IntPtr prevent = Marshal.AllocHGlobal(1);
                    try {
                        Marshal.WriteByte(prevent, 0);
                        DeviceIoControl(h, IOCTL_STORAGE_MEDIA_REMOVAL, prevent, 1, IntPtr.Zero, 0, out bytes, IntPtr.Zero);
                    } finally {
                        Marshal.FreeHGlobal(prevent);
                    }
                    return DeviceIoControl(h, IOCTL_STORAGE_EJECT_MEDIA, IntPtr.Zero, 0, IntPtr.Zero, 0, out bytes, IntPtr.Zero);
                } finally {
                    CloseHandle(h);
                }
            }
        }
        "@

        [void][CdEject]::Eject($drivePath)
      '';

      renderedUserData = ''
        #ps1_sysnative
        $ErrorActionPreference = 'Continue'

        # 1. Wait for NLA and mark network profile(s) Private
        for ($i = 0; $i -lt 30; $i++) {
            $profiles = Get-NetConnectionProfile -ErrorAction SilentlyContinue
            if ($profiles) {
                $profiles | Set-NetConnectionProfile -NetworkCategory Private
                break
            }
            Start-Sleep -Seconds 1
        }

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
        ${lib.optionalString (userData != "") "\n${userData}"}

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
      '';

      seedFingerprint = builtins.substring 0 8 (
        builtins.hashString "sha256" (
          builtins.toJSON {
            inherit hostname renderedUserData networkConfig;
            ejectScript = "${ejectCidataPs1}";
            localPackagePaths = map (pkg: {
              path = "${pkg}";
              sidecars = lib.mapAttrs (_: p: "${p}") pkg.sidecarFiles;
            }) resolvedLocalPackages;
            inherit chocoPackagesMeta;
          }
        )
      );
      metaData = pkgs.writeText "meta-data-${name}" ''
        instance-id: ${uuid}-${seedFingerprint}
        local-hostname: ${hostname}
      '';
      userDataFile = pkgs.writeText "user-data-${name}" renderedUserData;
      networkConfigFile =
        if networkConfig != null then
          pkgs.writeText "network-config-${name}" networkConfig
        else
          null;
    in
    mkDeterministicIso {
      name = "seed-${name}.iso";
      volumeLabel = "cidata";
      populateScript = ''
        mkdir -p root/packages
        cp "${metaData}" root/meta-data
        cp "${userDataFile}" root/user-data
        cp "${ejectCidataPs1}" root/eject-cidata.ps1
        cp "${localPackagesJson}" root/packages/local-packages.json
        cp "${chocoPackagesJson}" root/packages/choco-packages.json
        ${lib.concatStringsSep "\n" (
          map (pkg: ''
            cp "${pkg}" "root/packages/${pkg.filename}"
            ${lib.optionalString (pkg.sidecarFiles != { }) ''
              mkdir -p "root/packages/${pkg.id}-${pkg.version}"
              ${lib.concatStringsSep "\n" (
                lib.mapAttrsToList (sidecarName: sidecarPath: ''
                  cp "${sidecarPath}" "root/packages/${pkg.id}-${pkg.version}/${sidecarName}"
                '') pkg.sidecarFiles
              )}
            ''}
          '') resolvedLocalPackages
        )}
        ${lib.optionalString (networkConfigFile != null) ''
          cp "${networkConfigFile}" root/network-config
        ''}
      '';
    };

  oemdrvFlavors = {
    looking-glass-en = mkOemdrv {
      flavor = "looking-glass-en";
      autounattend = windows.mkAutounattendXml {
        edition = "professional";
        language = "en-us";
        computerName = "WIN11-VM";
      };
      sysprep = windows.mkSysprepXml {
        language = "en-us";
        computerName = "WIN11-VM";
        enableCloudbaseInit = true;
      };
      provision = windows.provisionCloudbasePs1;
      extraFiles = {
        "CloudbaseInitSetup_1_1_6_x64.msi" = cloudbaseInitMsi;
        "cloudbase-init.conf" = windows.cloudbaseInitConf;
      };
    };
    looking-glass-jp = mkOemdrv {
      flavor = "looking-glass-jp";
      autounattend = windows.mkAutounattendXml {
        edition = "professional";
        language = "ja-jp";
        computerName = "WIN11-VM";
      };
      sysprep = windows.mkSysprepXml {
        language = "ja-jp";
        computerName = "WIN11-VM";
        enableCloudbaseInit = false;
      };
      provision = windows.provisionPs1;
      extraFiles = {
        "looking-glass-host.zip" = lookingGlassHostZip;
      };
    };
  };

  mkDomainVFIOTemplateXml =
    {
      name,
      uuid,
      mac,
      kvmfrDev,
      vfFunction,
      memory,
      cpus,
      seedIso,
    }:
    pkgs.writeText "${name}-domain-template.xml" ''
      <domain type='kvm' xmlns:qemu='http://libvirt.org/schemas/domain/qemu/1.0' xmlns:onehost='https://middle-earth.internal/onehost'>
        <name>${name}</name>
        <uuid>${uuid}</uuid>
        <metadata>
          <libosinfo:libosinfo xmlns:libosinfo="http://libosinfo.org/xmlns/libvirt/domain/1.0">
            <libosinfo:os id="http://microsoft.com/win/11"/>
          </libosinfo:libosinfo>
        </metadata>
        <memory unit='KiB'>${toString memory}</memory>
        <currentMemory unit='KiB'>${toString memory}</currentMemory>
        <vcpu placement='static'>${toString cpus}</vcpu>
        <iothreads>1</iothreads>
        <cputune>
          <vcpupin vcpu='0' cpuset='8'/>
          <vcpupin vcpu='1' cpuset='24'/>
          <vcpupin vcpu='2' cpuset='9'/>
          <vcpupin vcpu='3' cpuset='25'/>
          <vcpupin vcpu='4' cpuset='10'/>
          <vcpupin vcpu='5' cpuset='26'/>
          <vcpupin vcpu='6' cpuset='11'/>
          <vcpupin vcpu='7' cpuset='27'/>
          <vcpupin vcpu='8' cpuset='12'/>
          <vcpupin vcpu='9' cpuset='28'/>
          <vcpupin vcpu='10' cpuset='13'/>
          <vcpupin vcpu='11' cpuset='29'/>
          <vcpupin vcpu='12' cpuset='14'/>
          <vcpupin vcpu='13' cpuset='30'/>
          <vcpupin vcpu='14' cpuset='15'/>
          <vcpupin vcpu='15' cpuset='31'/>
          <emulatorpin cpuset='0,16'/>
          <iothreadpin iothread='1' cpuset='0,16'/>
        </cputune>
        <os firmware='efi'>
          <type arch='x86_64' machine='pc-q35-11.1'>hvm</type>
          <firmware>
            <feature enabled='no' name='enrolled-keys'/>
            <feature enabled='yes' name='secure-boot'/>
          </firmware>
          <loader readonly='yes' secure='yes' type='pflash' format='raw'>/run/libvirt/nix-ovmf/edk2-x86_64-secure-code.fd</loader>
          <nvram template='/run/libvirt/nix-ovmf/edk2-i386-vars.fd' templateFormat='raw' format='raw'>/var/lib/libvirt/qemu/nvram/${name}_VARS.fd</nvram>
          <boot dev='hd'/>
        </os>
        <features>
          <acpi/>
          <apic/>
          <hyperv mode='custom'>
            <relaxed state='on'/>
            <vapic state='on'/>
            <spinlocks state='on' retries='8191'/>
            <vpindex state='on'/>
            <runtime state='on'/>
            <synic state='on'/>
            <stimer state='on'/>
            <frequencies state='on'/>
            <tlbflush state='on'/>
            <ipi state='on'/>
            <avic state='on'/>
          </hyperv>
          <vmport state='off'/>
          <smm state='on'/>
        </features>
        <cpu mode='host-passthrough' check='none' migratable='on'>
          <topology sockets='1' dies='1' clusters='1' cores='8' threads='2'/>
          <feature policy='require' name='topoext'/>
        </cpu>
        <clock offset='localtime'>
          <timer name='rtc' tickpolicy='catchup'/>
          <timer name='pit' tickpolicy='delay'/>
          <timer name='hpet' present='no'/>
          <timer name='hypervclock' present='yes'/>
        </clock>
        <on_poweroff>destroy</on_poweroff>
        <on_reboot>restart</on_reboot>
        <on_crash>destroy</on_crash>
        <pm>
          <suspend-to-mem enabled='no'/>
          <suspend-to-disk enabled='no'/>
        </pm>
        <devices>
          <emulator>/run/libvirt/nix-emulators/qemu-system-x86_64</emulator>
          <disk type='file' device='disk' onehost:role='os-disk'>
            <target dev='sda' bus='sata'/>
            <address type='drive' controller='0' bus='0' target='0' unit='0'/>
          </disk>
          ${lib.optionalString (seedIso != null) ''
            <disk type='file' device='cdrom'>
              <driver name='qemu' type='raw'/>
              <source file='${seedIso}'/>
              <target dev='sdb' bus='sata'/>
              <readonly/>
              <address type='drive' controller='0' bus='0' target='0' unit='1'/>
            </disk>
          ''}
          <controller type='usb' index='0' model='qemu-xhci' ports='15'>
            <address type='pci' domain='0x0000' bus='0x02' slot='0x00' function='0x0'/>
          </controller>
          <controller type='pci' index='0' model='pcie-root'/>
          <controller type='pci' index='1' model='pcie-root-port'>
            <model name='pcie-root-port'/>
            <target chassis='1' port='0x10'/>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x02' function='0x0' multifunction='on'/>
          </controller>
          <controller type='pci' index='2' model='pcie-root-port'>
            <model name='pcie-root-port'/>
            <target chassis='2' port='0x11'/>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x02' function='0x1'/>
          </controller>
          <controller type='pci' index='3' model='pcie-root-port'>
            <model name='pcie-root-port'/>
            <target chassis='3' port='0x12'/>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x02' function='0x2'/>
          </controller>
          <controller type='pci' index='4' model='pcie-root-port'>
            <model name='pcie-root-port'/>
            <target chassis='4' port='0x13'/>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x02' function='0x3'/>
          </controller>
          <controller type='pci' index='5' model='pcie-root-port'>
            <model name='pcie-root-port'/>
            <target chassis='5' port='0x14'/>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x02' function='0x4'/>
          </controller>
          <controller type='pci' index='6' model='pcie-root-port'>
            <model name='pcie-root-port'/>
            <target chassis='6' port='0x15'/>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x02' function='0x5'/>
          </controller>
          <controller type='pci' index='7' model='pcie-root-port'>
            <model name='pcie-root-port'/>
            <target chassis='7' port='0x16'/>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x02' function='0x6'/>
          </controller>
          <controller type='pci' index='8' model='pcie-root-port'>
            <model name='pcie-root-port'/>
            <target chassis='8' port='0x17'/>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x02' function='0x7'/>
          </controller>
          <controller type='sata' index='0'>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x1f' function='0x2'/>
          </controller>
          <controller type='virtio-serial' index='0'>
            <address type='pci' domain='0x0000' bus='0x03' slot='0x00' function='0x0'/>
          </controller>
          <interface type='network'>
            <mac address='${mac}'/>
            <source network='default'/>
            <model type='e1000e'/>
            <address type='pci' domain='0x0000' bus='0x01' slot='0x00' function='0x0'/>
          </interface>
          <serial type='pty'>
            <target type='isa-serial' port='0'>
              <model name='isa-serial'/>
            </target>
          </serial>
          <console type='pty'>
            <target type='serial' port='0'/>
          </console>
          <channel type='spicevmc'>
            <target type='virtio' name='com.redhat.spice.0'/>
            <address type='virtio-serial' controller='0' bus='0' port='1'/>
          </channel>
          <channel type='unix'>
            <target type='virtio' name='org.qemu.guest_agent.0'/>
            <address type='virtio-serial' controller='0' bus='0' port='2'/>
          </channel>
          <input type='tablet' bus='usb'>
            <address type='usb' bus='0' port='1'/>
          </input>
          <input type='mouse' bus='ps2'/>
          <input type='keyboard' bus='ps2'/>
          <input type='keyboard' bus='usb'>
            <address type='usb' bus='0' port='4'/>
          </input>
          <tpm model='tpm-crb'>
            <backend type='emulator' version='2.0'/>
          </tpm>
          <graphics type='spice' autoport='yes'>
            <listen type='address'/>
            <image compression='off'/>
          </graphics>
          <sound model='ich9'>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x1b' function='0x0'/>
          </sound>
          <audio id='1' type='spice'/>
          <video>
            <model type='qxl' ram='65536' vram='65536' vgamem='16384' heads='1' primary='yes'/>
            <address type='pci' domain='0x0000' bus='0x00' slot='0x01' function='0x0'/>
          </video>
          ${lib.optionalString (vfFunction != null) ''
            <hostdev mode='subsystem' type='pci' managed='yes'>
              <driver name='vfio'/>
              <source>
                <address domain='0x0000' bus='0x07' slot='0x00' function='${vfFunction}'/>
              </source>
              <address type='pci' domain='0x0000' bus='0x05' slot='0x00' function='0x0'/>
            </hostdev>
          ''}
          <watchdog model='itco' action='reset'/>
          <memballoon model='virtio'>
            <address type='pci' domain='0x0000' bus='0x04' slot='0x00' function='0x0'/>
          </memballoon>
        </devices>
        ${lib.optionalString (kvmfrDev != null) ''
          <qemu:commandline>
            <qemu:arg value='-device'/>
            <qemu:arg value='{&apos;driver&apos;:&apos;ivshmem-plain&apos;,&apos;id&apos;:&apos;shmem0&apos;,&apos;memdev&apos;:&apos;looking-glass&apos;}'/>
            <qemu:arg value='-object'/>
            <qemu:arg value='{&apos;qom-type&apos;:&apos;memory-backend-file&apos;,&apos;id&apos;:&apos;looking-glass&apos;,&apos;mem-path&apos;:&apos;${kvmfrDev}&apos;,&apos;size&apos;:134217728,&apos;share&apos;:true}'/>
          </qemu:commandline>
        ''}
      </domain>
    '';

  templateXmls = lib.mapAttrs (
    name: cfg:
    let
      seedIso =
        if cfg.cloudInit != null then
          mkSeedIso {
            inherit name;
            inherit (cfg) uuid;
            inherit (cfg.cloudInit)
              hostname
              localPackages
              chocoPackages
              userData
              networkConfig
              ;
          }
        else
          null;
    in
    mkDomainVFIOTemplateXml {
      inherit name seedIso;
      inherit (cfg)
        uuid
        mac
        kvmfrDev
        vfFunction
        memory
        cpus
        ;
    }
  ) instances;

  manifest = {
    "$schema" = "https://middle-earth.internal/schemas/onehost.v1.json";
    version = "1.0";
    storage = {
      depot_store_dir = "/data/depot/virtualization/libvirt/store";
      depot_iso_dir = "/data/depot/virtualization/libvirt/iso";
      depot_backup_dir = "/data/depot/virtualization/libvirt/backup";
      nvram_dir = "/var/lib/libvirt/qemu/nvram";
      nvram_template = "/run/libvirt/nix-ovmf/edk2-i386-vars.fd";
      ovmf_code = "/run/libvirt/nix-ovmf/edk2-x86_64-secure-code.fd";
    };
    isos = [
      {
        uup_id = "bab760b5-2105-4bd9-ab02-ea89b4f03f2e";
        edition = "professional";
        language = "en-us";
        revision = 1;
      }
      {
        uup_id = "bab760b5-2105-4bd9-ab02-ea89b4f03f2e";
        edition = "professional";
        language = "ja-jp";
        revision = 1;
      }
    ];
    flavors = lib.mapAttrs (_name: oemdrv: {
      oemdrv_path = "${oemdrv}";
      extra_isos = {
        virtio = "${virtioWinIso}";
      };
    }) oemdrvFlavors;
    instances = lib.mapAttrs (name: cfg: {
      uuid = cfg.uuid;
      template_xml = "${templateXmls.${name}}";
      image = cfg.image;
      pool = cfg.pool;
    }) instances;
  };

  manifestJson = pkgs.writeText "onehost.json" (builtins.toJSON manifest);

  makeOnehostApp =
    name: cmd:
    pkgs.writeShellApplication {
      inherit name;
      runtimeInputs = [
        onehostPkg
        pkgs.libvirt
        pkgs.qemu_kvm
      ];
      text = ''
        if [ "$(id -u)" -ne 0 ]; then
          exec sudo "$0" "$@"
        fi
        exec ${onehostPkg}/bin/onehost ${cmd} --manifest "${manifestJson}" "$@"
      '';
    };

  backupApp = pkgs.writeShellApplication {
    name = "onehost-backup";
    runtimeInputs = [
      onehostPkg
      pkgs.libvirt
      pkgs.qemu_kvm
    ];
    text = ''
      if [ "$(id -u)" -ne 0 ]; then
        exec sudo "$0" "$@"
      fi

      TARGET="''${1:-all}"
      if [ "$TARGET" = "all" ]; then
        ${lib.concatStringsSep "\n" (
          map (instanceName: ''
            echo "==> Backing up instance ${instanceName}..."
            ${onehostPkg}/bin/onehost backup "${instanceName}" --manifest "${manifestJson}" "''${@:2}"
          '') (builtins.attrNames instances)
        )}
      else
        exec ${onehostPkg}/bin/onehost backup "$@" --manifest "${manifestJson}"
      fi
    '';
  };

in
mkFlakeModule { } {
  manifest = manifestJson;
  inherit
    templateXmls
    oemdrvFlavors
    mkOemdrv
    mkDomainVFIOTemplateXml
    ;
  apps = {
    plan = makeOnehostApp "onehost-plan" "plan";
    apply = makeOnehostApp "onehost-apply" "apply";
    destroy = makeOnehostApp "onehost-destroy" "destroy";
    backup = backupApp;
    restore = makeOnehostApp "onehost-restore" "restore";
    status = makeOnehostApp "onehost-status" "status";
    buildImage = makeOnehostApp "onehost-build-image" "image build";
  };
}
