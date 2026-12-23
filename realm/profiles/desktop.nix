{
  mkFlakeModule,
  ...
}:
mkFlakeModule.withNixosModule { } (
  {
    lib,
    pkgs,
    ...
  }:
  {
    specialisation.unlinked.configuration = {
      middle-earth.users.unlinkedConfigs = lib.mkForce true;
    };

    i18n = {
      defaultLocale = "en_US.UTF-8";
      extraLocales = [ "pt_BR.UTF-8/UTF-8" ];
      extraLocaleSettings = {
        LC_CTYPE = "pt_BR.UTF-8";
      };
    };

    console = {
      font = "Lat2-Terminus16";
      keyMap = "us";
    };

    middle-earth.roles.desktop = [
      "audio"
      "video"
      "networkmanager"
    ];

    services.pipewire = {
      enable = true;
      alsa.enable = true;
      alsa.support32Bit = true;
      pulse.enable = true;
    };

    hardware.graphics.enable = true;

    programs.firefox.enable = true;
    programs.sway.enable = true;
    security.soteria.enable = true;

    nixpkgs.config.allowUnfree = true;

    environment.systemPackages = with pkgs; [
      openssh
      git
      ripgrep
      jq
      bat
      tree
      vim
      neovim
      wget
      curl
      pciutils
      grim
      slurp
      wofi
      wl-clipboard
      swaybg
      waybar
      pavucontrol
      xdg-user-dirs
    ];
  }
)
