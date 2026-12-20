{
  mkFlakeModule,
  flake,
  ...
}:
mkFlakeModule.withNixosModule { } (
  { ... }:
  {
    imports = [
      flake.nixosModules.firewalld-policies
    ];

    networking = {
      firewall.enable = false;
      nftables = {
        enable = true;
        flushRuleset = false;
      };
    };

    services.firewalld.enable = true;
  }
)
