{
  mkFlakeModule,
  self,
  flake,
  ...
}:
mkFlakeModule.withNixosModule
  {
    private = [
      ./disko-config.nix
      ./hardware-configuration.nix
    ];
  }
  (
    {
      lib,
      ...
    }:
    {
      imports = [
        flake.realm.profiles.desktop
        self.disko-config
        self.hardware-configuration
      ];

      boot.loader.systemd-boot = {
        enable = true;
        configurationLimit = 10;
      };
      boot.loader.efi.canTouchEfiVariables = true;

      time.timeZone = "America/Sao_Paulo";

      networking = {
        hostName = "smeagol";
        networkmanager.enable = true;
      };

      # Replace with /mnt/etc/ssh/ssh_host_ed25519_key.pub generated during install
      artifacts.config.agenix.publicHostKey = "ssh-ed25519 REPLACE_WITH_SMEAGOL_HOST_KEY";

      nixpkgs.config.allowInsecurePredicate = pkg: builtins.elem (lib.getName pkg) [ "broadcom-sta" ];
    }
  )
