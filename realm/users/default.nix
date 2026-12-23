{
  mkFlakeModule,
  ...
}:
mkFlakeModule.withNixosModule
  {
    public = [
      ./keys.nix
      ./root.nix
      ./tarberd.nix
    ];
    private = [
      ./mkPasswordArtifact.nix
    ];
  }
  (
    {
      lib,
      pkgs,
      config,
      ...
    }:
    {
      options = {
        middle-earth.users.unlinkedConfigs = lib.mkEnableOption "disabling declarative dotfile linking via Home Manager";

        # 1. Hosts declare which system groups each role receives on this machine
        middle-earth.roles = lib.mkOption {
          type = lib.types.attrsOf (lib.types.listOf lib.types.str);
          default = { };
          description = "Mapping of role names to extraGroups granted by the host.";
        };

        # 2. Users declare which roles they have
        middle-earth.userRoles = lib.mkOption {
          type = lib.types.attrsOf (lib.types.listOf lib.types.str);
          default = { };
          description = "Mapping of username to assigned roles (e.g. admin, virtualization, desktop).";
        };
      };

      config = {
        # Provide pinned Oh My Zsh from the Nix store so interactive shells never curl-bootstrap on NixOS.
        environment.variables.ZSH = "${pkgs.oh-my-zsh}/share/oh-my-zsh";

        # Shared interactive CLI tooling available to both root and normal users on every host.
        environment.systemPackages = with pkgs; [
          git
          neovim
          tmux
          ripgrep
          bat
          code2prompt
        ];

        # 3. Automatically map each user's declared roles to the host's granted groups
        users.users = lib.mapAttrs (_username: roles: {
          extraGroups = lib.concatMap (role: config.middle-earth.roles.${role} or [ ]) roles;
        }) config.middle-earth.userRoles;
      };
    }
  )
