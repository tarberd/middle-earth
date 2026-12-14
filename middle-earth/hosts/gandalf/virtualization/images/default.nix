{
  mkFlakeModule,
  ...
}:
mkFlakeModule {
  public = [ ./windows.nix ];
} { }
