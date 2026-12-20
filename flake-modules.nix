{
  mkFlakeModule,
  ...
}:
mkFlakeModule {
  private = [
    ./dotfiles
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
