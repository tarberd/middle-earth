{
  mkFlakeModule,
  flake,
  ...
}:
mkFlakeModule.withNixosModule { } (
  flake.realm.profiles.btrfs-disko {
    device = "/dev/sda";
    imageSize = "3G";
  }
)
