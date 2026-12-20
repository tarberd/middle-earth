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
    username = "root";
  in
  {
    imports = [
      home-manager.nixosModules.home-manager
      super
    ];

    config = {
      artifacts.store.user-root = super.mkPasswordArtifact {
        inherit pkgs username;
      };

      users.users.${username} = {
        shell = pkgs.zsh;
        openssh.authorizedKeys.keys = [ super.keys.admin ];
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

        file = lib.mkIf (!config.middle-earth.users.unlinkedConfigs) flake.dotfiles.sushi;
      };
    };
  }
)
