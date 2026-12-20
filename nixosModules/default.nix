{
  mkFlakeModule,
  ...
}:
mkFlakeModule {
  public = [
    ./firewalld-policies.nix
    ./onehost.nix
  ];
} { }
