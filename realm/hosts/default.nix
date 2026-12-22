{
  mkFlakeModule,
  ...
}:
mkFlakeModule {
  public = [
    ./gandalf
    ./sauron
    ./shire
  ];
} { }
