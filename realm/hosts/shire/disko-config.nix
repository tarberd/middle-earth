{
  mkFlakeModule,
  flake,
  ...
}:
mkFlakeModule.withNixosModule { } (
  flake.realm.profiles.btrfs-disko {
    device = "/dev/vda";
    imageSize = "4G";
  }
)
