{
  mkFlakeModule,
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
    username = "root";
    dotmanProfilePath = ../../../dotfiles/sushi;
  in
  {
    imports = [
      home-manager.nixosModules.home-manager
      flake.middle-earth.users
    ];

    config = {
      artifacts.store.user-root = flake.middle-earth.lib.mkPasswordArtifact {
        inherit pkgs username;
      };

      users.users.${username} = {
        shell = pkgs.zsh;
        openssh.authorizedKeys.keys = [ flake.middle-earth.lib.adminSshKey ];
        hashedPasswordFile = config.artifacts.store.user-root.files.hashed_password.path;
      };

      home-manager.users.${username}.home = {
        stateVersion = "26.05";

        packages = with pkgs; [
          git
          neovim
          tmux
          ripgrep
          bat
          code2prompt
        ];

        file = lib.mkIf (!config.middle-earth.users.unlinkedConfigs) (
          flake.dotman2nix.parseDotmanProfile dotmanProfilePath
        );
      };
    };
  }
)
