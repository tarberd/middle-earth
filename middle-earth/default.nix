{
  mkFlakeModule,
  ...
}:
mkFlakeModule {
  public = [
    ./hosts
    ./lib
    ./network
    ./profiles
    ./users
  ];
} { }
