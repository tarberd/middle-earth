{
  mkFlakeModule,
  ...
}:
mkFlakeModule {
  public = [
    ./hosts
    ./network
    ./users
  ];
} { }
