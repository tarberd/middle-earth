{
  mkFlakeModule,
  flake,
  ...
}:
mkFlakeModule.withNixosModule { } (
  flake.middle-earth.lib.mkBtrfsDisko {
    device = "/dev/vda";
    imageSize = "4G";
  }
)
