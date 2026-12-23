{
  mkFlakeModule,
  self,
  flake,
  antigravity-nix,
  ...
}:
mkFlakeModule.withNixosModule
  {
    public = [
      ./virtualization
    ];
    private = [
      ./hardware-configuration.nix
      ./storage.nix
      ./network.nix
      ./backup.nix
      ./samba.nix
    ];
  }
  (
    {
      pkgs,
      ...
    }:
    {
      imports = [
        flake.realm.profiles.desktop
        self.hardware-configuration
        self.storage
        self.network
        self.virtualization.kvm
        self.virtualization.container
        self.backup
        self.samba
      ];

      system.stateVersion = "26.05";

      boot.loader.systemd-boot.enable = true;
      boot.loader.efi.canTouchEfiVariables = true;
      boot.kernelPackages = pkgs.linuxPackages_latest;
      boot.initrd.kernelModules = [ "xe" ];

      time.timeZone = "Europe/Amsterdam";

      middle-earth.roles.desktop = [
        "lp"
        "scanner"
      ];

      services.printing = {
        enable = true;
        drivers = [ pkgs.epson-escpr2 ];
        browsed.enable = true;
      };

      services.avahi = {
        enable = true;
        nssmdns4 = true;
        settings = {
          reflector.enable-reflector = false;
          server.allow-interfaces = [ "br-lan" ];
        };
      };

      hardware.sane = {
        enable = true;
        extraBackends = [
          pkgs.sane-airscan
          pkgs.epsonscan2
        ];
      };

      hardware.printers = {
        ensurePrinters = [
          {
            name = "EPSON_EP-8550";
            location = "Local Network";
            description = "Epson EcoTank EP-8550 / ET-8550";
            deviceUri = "ipp://EPSON5CA9BE.local:631/ipp/print";
            model = "everywhere";
          }
        ];
        ensureDefaultPrinter = "EPSON_EP-8550";
      };

      environment.etc."sane.d/airscan.conf".text = ''
        [devices]
        "EPSON EP-8550" = https://EPSON5CA9BE.local:443/eSCL/
      '';

      artifacts.config.agenix.publicHostKey = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIDWEK3UDyNqU4vK8d/C8HQzclf7AGkjEW533k5RpV9cJ root@gandalf";

      artifacts.store.cloudflare-dns = {
        prompts.api_token.description = "Cloudflare API Token (Zone:Read + DNS:Edit for tarberd.me)";
        generator = pkgs.writeShellScript "gen-cloudflare-dns-token" ''
          tr -d '[:space:]' < "$prompts/api_token" > "$out/api_token"
        '';
        files.api_token = {
          owner = "tarberd";
          group = "users";
          mode = "0400";
        };
      };

      programs.steam.enable = true;

      environment.systemPackages = with pkgs; [
        rclone
        tcpdump
        vulkan-tools
        code2prompt
        python3
        pipx
        nixd
        nixfmt
        cargo
        rustc
        rust-analyzer
        rustfmt
        antigravity-nix.packages.x86_64-linux.default # Base App
        antigravity-nix.packages.x86_64-linux.google-antigravity-ide # IDE
        antigravity-nix.packages.x86_64-linux.google-antigravity-cli # CLI
        claude-code
      ];
    }
  )
