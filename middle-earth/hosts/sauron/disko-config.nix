{
  mkFlakeModule,
  flake,
  ...
}:
mkFlakeModule.withNixosModule { } (
  flake.middle-earth.lib.mkBtrfsDisko {
    device = "/dev/sda";
    imageSize = "3G";
  }
)
