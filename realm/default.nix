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
    ./users
  ];
} { }
