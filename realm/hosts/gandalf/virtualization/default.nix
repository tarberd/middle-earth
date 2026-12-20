{
  mkFlakeModule,
  ...
}:
mkFlakeModule {
  public = [
    ./kvm.nix
    ./container.nix
    ./instances.nix
    ./windows.nix
    ./onehost
  ];
} { }
