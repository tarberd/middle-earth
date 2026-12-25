{
  mkFlakeModule,
  self,
  super,
  flake,
  terranix,
  nixpkgs,
  ...
}:
let
  system = "x86_64-linux";
  pkgs = nixpkgs.legacyPackages.${system};
  lib = pkgs.lib;

  tofuWithPlugins = pkgs.opentofu.withPlugins (p: [
    p.lxc_incus
  ]);

  terraformConfiguration = terranix.lib.terranixConfiguration {
    inherit system;
    modules = [ self.config ];
  };

  storage = flake.realm.storage;
  saveDirs = map storage.gameservers.saveDir (builtins.attrNames self.instances);

  apps = super.mkTofuApps {
    namePrefix = "gameservers";
    stateSubdir = "gameservers";
    inherit tofuWithPlugins terraformConfiguration;
    extraRuntimeInputs = [
      pkgs.btrfs-progs
      pkgs.coreutils
      pkgs.util-linux
    ];
    preInitScript = "";
    preApplyScript = ''
      if ! mountpoint -q "${storage.state}"; then
        echo "[ERROR] ${storage.state} is not mounted; refusing to provision gameserver save subvolumes." >&2
        exit 1
      fi
      mkdir -p "${storage.gameservers.savesRoot}"
      SAVE_DIRS=(${lib.escapeShellArgs saveDirs})
      for save_dir in "''${SAVE_DIRS[@]}"; do
        if [ ! -e "$save_dir" ]; then
          btrfs subvolume create "$save_dir"
        elif [ "$(stat -c '%i' "$save_dir")" != "256" ]; then
          echo "[ERROR] $save_dir exists but is not a Btrfs subvolume (inode != 256); migrate it before applying." >&2
          exit 1
        fi
      done
    '';
  };
in
mkFlakeModule
  {
    private = [
      ./config.nix
      ./instances.nix
      ./palworld.nix
    ];
  }
  (
    {
      inherit terraformConfiguration tofuWithPlugins;
      instanceNames = builtins.attrNames self.instances;
      storagePools = lib.unique (map (cfg: cfg.storagePool) (builtins.attrValues self.instances));
      buildPalworldImage = self.palworld.buildApp;
    }
    // apps
  )
