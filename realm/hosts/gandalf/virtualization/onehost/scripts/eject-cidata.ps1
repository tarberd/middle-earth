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

# Respect ADR-0018: leave cidata mounted when user-data provisioning recorded failures.
if (Test-Path -LiteralPath 'C:\ProgramData\onehost\user-data.log') {
    exit 0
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
