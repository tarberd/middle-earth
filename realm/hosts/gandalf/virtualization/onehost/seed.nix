{
  mkFlakeModule,
  super,
  nixpkgs,
  ...
}:
let
  system = "x86_64-linux";
  pkgs = nixpkgs.legacyPackages.${system};
  lib = pkgs.lib;

  localPackageRegistry = super.packages.localPackages;

  ejectCidataPs1 = pkgs.writeText "eject-cidata.ps1" (builtins.readFile ./scripts/eject-cidata.ps1);
  userDataPs1 = pkgs.writeText "user-data.ps1" (builtins.readFile ./scripts/user-data.ps1);

  mkSeedIso =
    {
      name,
      uuid,
      hostname,
      localPackages,
      chocoPackages,
    }:
    let
      resolvedLocalPackages = map (
        pkgName:
        if builtins.hasAttr pkgName localPackageRegistry then
          localPackageRegistry.${pkgName}
        else
          throw "Unknown local Chocolatey package '${pkgName}' in cloudInit.localPackages for instance '${name}'"
      ) localPackages;

      localPackagesMeta = map (pkg: {
        inherit (pkg) id version filename;
      }) resolvedLocalPackages;

      chocoPackagesMeta = map (pkg: {
        inherit (pkg) id version;
      }) chocoPackages;

      localPackagesJson = pkgs.writeText "local-packages-${name}.json" (
        builtins.toJSON localPackagesMeta
      );
      chocoPackagesJson = pkgs.writeText "choco-packages-${name}.json" (
        builtins.toJSON chocoPackagesMeta
      );

      seedFingerprint = builtins.substring 0 8 (
        builtins.hashString "sha256" (
          builtins.toJSON {
            inherit hostname;
            userDataScript = "${userDataPs1}";
            ejectScript = "${ejectCidataPs1}";
            localPackagePaths = map (pkg: {
              path = "${pkg}";
              sidecars = lib.mapAttrs (_: p: "${p}") pkg.sidecarFiles;
            }) resolvedLocalPackages;
            inherit chocoPackagesMeta;
          }
        )
      );
      metaData = pkgs.writeText "meta-data-${name}" ''
        instance-id: ${uuid}-${seedFingerprint}
        local-hostname: ${hostname}
      '';
    in
    super.iso.mkDeterministicIso {
      name = "seed-${name}.iso";
      volumeLabel = "cidata";
      populateScript = ''
        mkdir -p root/packages
        cp "${metaData}" root/meta-data
        cp "${userDataPs1}" root/user-data
        cp "${ejectCidataPs1}" root/eject-cidata.ps1
        cp "${localPackagesJson}" root/packages/local-packages.json
        cp "${chocoPackagesJson}" root/packages/choco-packages.json
        ${lib.concatStringsSep "\n" (
          map (pkg: ''
            cp "${pkg}" "root/packages/${pkg.filename}"
            ${lib.optionalString (pkg.sidecarFiles != { }) ''
              mkdir -p "root/packages/${pkg.id}-${pkg.version}"
              ${lib.concatStringsSep "\n" (
                lib.mapAttrsToList (sidecarName: sidecarPath: ''
                  cp "${sidecarPath}" "root/packages/${pkg.id}-${pkg.version}/${sidecarName}"
                '') pkg.sidecarFiles
              )}
            ''}
          '') resolvedLocalPackages
        )}
      '';
    };
in
mkFlakeModule { } {
  inherit mkSeedIso;
}
