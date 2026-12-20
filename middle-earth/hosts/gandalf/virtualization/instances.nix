{
  mkFlakeModule,
  flake,
  ...
}:
let
  net = flake.middle-earth.network;
  baseLocalPackages = [
    "looking-glass-idd"
    "intel-arc-pro-driver"
    "winget-cli"
  ];

  baseChocoPackages = [
    {
      id = "qemu-virtio-driver";
      version = null;
    }
    {
      id = "qemu-guest-agent";
      version = null;
    }
    {
      id = "vcredist140";
      version = null;
    }
    {
      id = "webview2-runtime";
      version = null;
    }
    {
      id = "microsoft-windows-terminal";
      version = null;
    }
    {
      id = "powershell-core";
      version = null;
    }
    {
      id = "firefox";
      version = null;
    }
    {
      id = "7zip";
      version = null;
    }
    {
      id = "notepadplusplus";
      version = null;
    }
    {
      id = "mpvio";
      version = null;
    }
  ];
in
mkFlakeModule { } {
  gollum = {
    image = {
      uup_id = "bab760b5-2105-4bd9-ab02-ea89b4f03f2e";
      edition = "professional";
      language = "en-us";
      flavor = "looking-glass-en";
      revision = 1;
    };
    uuid = "e5a7d620-8931-4bf6-98ec-7e44a30e8c45";
    mac = net.hosts.gollum.mac;
    kvmfrDev = "/dev/kvmfr0";
    spicePort = 5900;
    vfFunction = "0x1";
    memory = 16777216; # KiB (16 GiB)
    cpus = 16;
    pool = "onehost";
    cloudInit = {
      hostname = "gollum";
      localPackages = baseLocalPackages;
      chocoPackages = baseChocoPackages;
      userData = "";
      networkConfig = null;
    };
  };

  beruthiel = {
    image = {
      uup_id = "bab760b5-2105-4bd9-ab02-ea89b4f03f2e";
      edition = "professional";
      language = "ja-jp";
      flavor = "looking-glass-jp";
      revision = 1;
    };
    uuid = "b2c81f24-4b38-4c7f-a0c7-cae44c33b063";
    mac = net.hosts.beruthiel.mac;
    kvmfrDev = "/dev/kvmfr1";
    spicePort = 5901;
    vfFunction = "0x2";
    memory = 16777216; # KiB (16 GiB)
    cpus = 16;
    pool = "onehost";
    cloudInit = {
      hostname = "beruthiel";
      localPackages = baseLocalPackages;
      chocoPackages = baseChocoPackages;
      userData = "";
      networkConfig = null;
    };
  };
}
