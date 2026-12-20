{
  mkFlakeModule,
  ...
}:
mkFlakeModule {
  public = [
    ./dns
    ./gameservers
    ./hosts
    ./lib
    ./network
    ./profiles
    ./users
  ];
} { }
