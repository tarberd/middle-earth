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

  onehost = {
    state = stateDir "onehost";
    store = "${stateDir "onehost"}/store";
    backupRoot = "${stateDir "onehost"}/backup";
    backupDir = name: "${stateDir "onehost"}/backup/${name}";
    archive = archiveDir "onehost";
    iso = "${archiveDir "onehost"}/iso";
  };

  gameservers = {
    state = stateDir "gameservers";
    savesRoot = "${stateDir "gameservers"}/saves";
    saveDir = name: "${stateDir "gameservers"}/saves/${name}";
    archive = archiveDir "gameservers";
    images = "${archiveDir "gameservers"}/images";
  };
in
mkFlakeModule { public = [ ./secondary.nix ]; } {
  inherit
    root
    state
    archive
    snapshots
    media
    stateDir
    archiveDir
    resticSnapshotDir
    onehost
    gameservers
    ;
}
