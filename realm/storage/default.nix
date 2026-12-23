{
  mkFlakeModule,
  ...
}:
let
  root = "/data";
  state = "${root}/state";
  archive = "${root}/archive";
  snapshots = "${root}/.snapshots";
  media = "${archive}/media";

  stateDir = service: "${state}/${service}";
  archiveDir = service: "${archive}/${service}";
  resticSnapshotDir = service: "${snapshots}/restic-${service}";
in
mkFlakeModule { } {
  inherit
    root
    state
    archive
    snapshots
    media
    stateDir
    archiveDir
    resticSnapshotDir
    ;
}
