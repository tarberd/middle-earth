{
  mkFlakeModule,
  ...
}:
mkFlakeModule {
  public = [
    ./mkChocoPackage.nix
  ];
} { }
