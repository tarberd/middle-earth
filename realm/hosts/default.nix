{
  mkFlakeModule,
  ...
}:
mkFlakeModule {
  public = [
    ./gandalf
    ./sauron
    ./shire
    ./smeagol
  ];
} { }
