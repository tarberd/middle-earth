{
  mkFlakeModule,
  ...
}:
mkFlakeModule {
  public = [
    ./base.nix
    ./desktop.nix
    ./firewalld.nix
  ];
} { }
