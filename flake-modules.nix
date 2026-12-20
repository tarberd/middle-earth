{
  mkFlakeModule,
  ...
}:
mkFlakeModule {
  private = [
    ./lib
    ./realm
  ];
  public = [
    ./apps
    ./checks
    ./devShells
    ./formatter
    ./nixosConfigurations
    ./nixosModules
    ./packages
  ];
} { }
