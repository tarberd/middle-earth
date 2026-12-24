{
  mkFlakeModule,
  flake,
  nixpkgs,
  ...
}:
mkFlakeModule.withNixosModule { } (
  { pkgs, ... }:
  {
    nix = {
      settings = {
        experimental-features = [
          "nix-command"
          "flakes"
        ];
        auto-optimise-store = true;
      };
      gc = {
        automatic = true;
        dates = "weekly";
        options = "--delete-older-than 14d";
      };
      nixPath = [ "nixpkgs=${nixpkgs}" ];
    };

    middle-earth.roles.admin = [ "wheel" ];
    security.sudo.wheelNeedsPassword = false;

    services.openssh = {
      enable = true;
      settings = {
        PasswordAuthentication = false;
        KbdInteractiveAuthentication = false;
        PermitRootLogin = "prohibit-password";
      };
    };

    artifacts.default.backend = "agenix";
    artifacts.config.agenix = {
      flakeStoreDir = ../../secrets;
      publicUserKeys = [ flake.realm.users.keys.admin ];
    };

    programs.zsh.enable = true;

    environment.systemPackages = [ pkgs.curl ];
  }
)
