{
  mkFlakeModule,
  flake,
  nixpkgs,
  home-manager,
  nixos-artifacts,
  nixos-artifacts-agenix,
  ...
}:
let
  inherit (nixpkgs) lib;
in
mkFlakeModule { } (
  builtins.mapAttrs (
    _hostName: host:
    lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        home-manager.nixosModules.home-manager
        nixos-artifacts.nixosModules.default
        nixos-artifacts-agenix.nixosModules.default
        {
          home-manager.useGlobalPkgs = true;
          home-manager.useUserPackages = true;
        }
        flake.realm.profiles.base
        flake.realm.users.root
        flake.realm.users.tarberd
        host
      ];
    }
  ) flake.realm.hosts
)
