{
  mkFlakeModule,
  ...
}:
mkFlakeModule {
  public = [
    ./base.nix
    ./btrfs-disko.nix
    ./desktop.nix
    ./firewalld.nix
  ];
} { }
