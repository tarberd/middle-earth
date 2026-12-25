{
  mkFlakeModule,
  ...
}:
mkFlakeModule.withNixosModule { } (
  {
    config,
    lib,
    ...
  }:
  let
    cfg = config.services.onehost;
  in
  {
    options.services.onehost = {
      enable = lib.mkEnableOption "onehost host runtime lockfile setup";
    };

    config = lib.mkIf cfg.enable {
      assertions = [
        {
          assertion = config.virtualisation.libvirtd.enable;
          message = "services.onehost.enable requires virtualisation.libvirtd.enable = true (for the libvirtd lockfile group).";
        }
      ];

      systemd.tmpfiles.rules = [
        "d /run/lock/onehost 2775 root libvirtd -"
        "f /run/lock/onehost/onehost.lock 0660 root libvirtd -"
      ];
    };
  }
)
