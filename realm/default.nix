{
  mkFlakeModule,
  ...
}:
mkFlakeModule {
  public = [
    ./dns
    ./gameservers
    ./hosts
    ./network
    ./profiles
    ./storage
    ./users
  ];
  private = [
    ./mkTofuApps.nix
  ];
} { }
