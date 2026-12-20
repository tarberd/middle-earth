{
  mkFlakeModule,
  super,
  flake,
  home-manager,
  ...
}:
mkFlakeModule.withNixosModule { } (
  {
    pkgs,
    lib,
    config,
    ...
  }:
  let
    username = "tarberd";
    home = "/home/${username}";
    dotmanProfilePath = ../../dotfiles/sushi;

    hasDesktopRole =
      (lib.elem "desktop" (config.middle-earth.userRoles.${username} or [ ]))
      && (config.middle-earth.roles ? desktop);
  in
  {
    imports = [
      home-manager.nixosModules.home-manager
      super
    ];

    config = {
      middle-earth.userRoles.${username} = [
        "admin"
        "virtualization"
        "desktop"
      ];

      users.users.${username} = {
        isNormalUser = true;
        shell = pkgs.zsh;
        openssh.authorizedKeys.keys = [ flake.realm.lib.adminSshKey ];
        hashedPasswordFile = lib.mkIf hasDesktopRole config.artifacts.store.user-tarberd.files.hashed_password.path;
      };

      artifacts.store = lib.mkIf hasDesktopRole {
        user-tarberd = flake.realm.lib.mkPasswordArtifact {
          inherit pkgs username;
        };
      };

      home-manager.users.${username}.home = {
        stateVersion = "26.05";

        username = username;
        homeDirectory = home;

        packages = with pkgs; [
          git
          neovim
          tmux
          ripgrep
          bat
          code2prompt
        ];

        file = lib.mkIf (!config.middle-earth.users.unlinkedConfigs) (
          flake.lib.dotman2nix.parseDotmanProfile dotmanProfilePath
        );
      };
    };
  }
)
