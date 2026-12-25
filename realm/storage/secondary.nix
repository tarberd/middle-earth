{
  mkFlakeModule,
  super,
  ...
}:
let
  storage = super;
in
mkFlakeModule.withNixosModule { } (
  {
    config,
    lib,
    pkgs,
    ...
  }:
  let
    storageCfg = config.middle-earth.storage;
    stateTmpfilesConf = pkgs.writeText "data-state-tmpfiles.conf" (
      lib.concatStringsSep "\n" storageCfg.stateTmpfiles + "\n"
    );
    archiveTmpfilesConf = pkgs.writeText "data-archive-tmpfiles.conf" (
      lib.concatStringsSep "\n" storageCfg.archiveTmpfiles + "\n"
    );
  in
  {
    options.middle-earth.storage = {
      stateTmpfiles = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = "systemd-tmpfiles rules applied only while Service State storage is mounted.";
      };

      archiveTmpfiles = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = "systemd-tmpfiles rules applied only while Archive storage is mounted.";
      };
    };

    config = {
      systemd.tmpfiles.rules = [
        "d ${storage.root} 0755 root root -"
        "d ${storage.state} 0755 root root -"
        "d ${storage.archive} 0755 root root -"
        "d ${storage.snapshots} 0700 root root -"
      ];

      systemd.services = {
        data-state-setup = lib.mkIf (storageCfg.stateTmpfiles != [ ]) {
          description = "Provision Service State subvolumes and directories when mounted";
          wantedBy = [
            "multi-user.target"
            "data-state.mount"
          ];
          unitConfig = {
            RequiresMountsFor = [ storage.state ];
            ConditionPathIsMountPoint = storage.state;
          };
          serviceConfig = {
            Type = "oneshot";
            RemainAfterExit = true;
            ExecStart = "${pkgs.systemd}/bin/systemd-tmpfiles --create ${stateTmpfilesConf}";
          };
        };

        data-archive-setup = lib.mkIf (storageCfg.archiveTmpfiles != [ ]) {
          description = "Provision Archive directories when mounted";
          wantedBy = [
            "multi-user.target"
            "data-archive.mount"
          ];
          unitConfig = {
            RequiresMountsFor = [ storage.archive ];
            ConditionPathIsMountPoint = storage.archive;
          };
          serviceConfig = {
            Type = "oneshot";
            RemainAfterExit = true;
            ExecStart = "${pkgs.systemd}/bin/systemd-tmpfiles --create ${archiveTmpfilesConf}";
          };
        };
      };
    };
  }
)
