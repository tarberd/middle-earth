{
  mkFlakeModule,
  flake,
  ...
}:
mkFlakeModule.withNixosModule { } (
  flake.realm.lib.mkBtrfsDisko {
    device = "/dev/vda";
    imageSize = "4G";
  }
)
