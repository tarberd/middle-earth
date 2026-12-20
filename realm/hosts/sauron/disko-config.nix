{
  mkFlakeModule,
  flake,
  ...
}:
mkFlakeModule.withNixosModule { } (
  flake.realm.lib.mkBtrfsDisko {
    device = "/dev/sda";
    imageSize = "3G";
  }
)
