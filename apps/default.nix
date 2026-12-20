{
  mkFlakeModule,
  flake,
  nixpkgs,
  nixos-artifacts-agenix,
  ...
}:
let
  pkgs = nixpkgs.legacyPackages.x86_64-linux;
  net = flake.middle-earth.network;
  onehostApps = flake.middle-earth.hosts.gandalf.virtualization.onehost.apps;

  mkDeployApp =
    {
      name,
      flakeAttr,
      targetHost,
    }:
    pkgs.writeShellApplication {
      inherit name;
      runtimeInputs = [
        pkgs.nixos-rebuild
        pkgs.openssh
      ];
      text = ''
        exec nixos-rebuild switch \
          --flake ".#${flakeAttr}" \
          --target-host "${targetHost}" \
          --use-substitutes \
          "$@"
      '';
    };

  deploySauron = mkDeployApp {
    name = "deploy-sauron";
    flakeAttr = "sauron";
    targetHost = "root@${net.sauronWan.ipv4}";
  };

  deployShire = mkDeployApp {
    name = "deploy-shire";
    flakeAttr = "shire";
    targetHost = "root@${net.hosts.shire.ipv4}";
  };
in
mkFlakeModule { } {
  x86_64-linux = {
    artifacts = {
      type = "app";
      program = "${nixos-artifacts-agenix.packages.x86_64-linux.default}/bin/artifacts";
    };
    deploy-sauron = {
      type = "app";
      program = "${deploySauron}/bin/deploy-sauron";
    };
    deploy-shire = {
      type = "app";
      program = "${deployShire}/bin/deploy-shire";
    };
    plan = {
      type = "app";
      program = "${flake.gameservers.plan}/bin/plan";
    };
    apply = {
      type = "app";
      program = "${flake.gameservers.apply}/bin/apply";
    };
    destroy = {
      type = "app";
      program = "${flake.gameservers.destroy}/bin/destroy";
    };
    build-palworld-image = {
      type = "app";
      program = "${flake.gameservers.buildPalworldImage}/bin/build-palworld-image";
    };
    onehost = {
      type = "app";
      program = "${flake.packages.x86_64-linux.onehost}/bin/onehost";
    };
    onehost-plan = {
      type = "app";
      program = "${onehostApps.plan}/bin/onehost-plan";
    };
    onehost-apply = {
      type = "app";
      program = "${onehostApps.apply}/bin/onehost-apply";
    };
    onehost-destroy = {
      type = "app";
      program = "${onehostApps.destroy}/bin/onehost-destroy";
    };
    onehost-backup = {
      type = "app";
      program = "${onehostApps.backup}/bin/onehost-backup";
    };
    onehost-restore = {
      type = "app";
      program = "${onehostApps.restore}/bin/onehost-restore";
    };
    onehost-status = {
      type = "app";
      program = "${onehostApps.status}/bin/onehost-status";
    };
    onehost-build-image = {
      type = "app";
      program = "${onehostApps.buildImage}/bin/onehost-build-image";
    };
    default = {
      type = "app";
      program = "${flake.gameservers.apply}/bin/apply";
    };
  };
}
