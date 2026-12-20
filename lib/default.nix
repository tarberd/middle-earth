{
  mkFlakeModule,
  ...
}:
mkFlakeModule {
  public = [
    ./dotman2nix.nix
    ./mkChocoPackage.nix
  ];
} { }
