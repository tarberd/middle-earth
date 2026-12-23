{
  mkFlakeModule,
  ...
}:
mkFlakeModule {
  public = [
    ./hardware.nix
    ./kvm.nix
    ./container.nix
    ./instances.nix
    ./windows.nix
    ./onehost
  ];
} { }
