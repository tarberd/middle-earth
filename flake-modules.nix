{
  mkFlakeModule,
  ...
}:
mkFlakeModule {
  private = [
    ./middle-earth
    ./gameservers
    ./firewalld
    ./dotman2nix
  ];
  public = [
    ./apps
    ./checks
    ./packages
    ./devShells
    ./nixosConfigurations
    ./formatter.nix
  ];
} { }
