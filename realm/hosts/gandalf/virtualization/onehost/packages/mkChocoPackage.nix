{
  mkFlakeModule,
  nixpkgs,
  ...
}:
let
  system = "x86_64-linux";
  pkgs = nixpkgs.legacyPackages.${system};
  lib = pkgs.lib;
in
# Pure Nix builder producing an offline, hash-verified Chocolatey .nupkg archive.
# Small files belong in `extraTools` (bundled inside the .nupkg).
# Large pre-compressed installers belong in `sidecarFiles`, which `mkSeedIso` places
# alongside the .nupkg under `packages/<id>-<version>/` on the cidata ISO to avoid
# duplicating multi-hundred-MB payloads in Chocolatey's local `lib/<id>/` cache.
mkFlakeModule { } (
  {
    id,
    version,
    title,
    authors,
    description,
    installScript,
    uninstallScript,
    extraTools,
    sidecarFiles,
  }:
  let
    filename = "${id}.${version}.nupkg";
    nuspec = pkgs.writeText "${id}.nuspec" ''
      <?xml version="1.0" encoding="utf-8"?>
      <package xmlns="http://schemas.microsoft.com/packaging/2015/06/nuspec.xsd">
        <metadata>
          <id>${lib.escapeXML id}</id>
          <version>${lib.escapeXML version}</version>
          <title>${lib.escapeXML title}</title>
          <authors>${lib.escapeXML authors}</authors>
          <description>${lib.escapeXML description}</description>
        </metadata>
        <files>
          <file src="tools\**" target="tools" />
        </files>
      </package>
    '';
    installPs1 = pkgs.writeText "chocolateyInstall.ps1" installScript;
    uninstallPs1 = pkgs.writeText "chocolateyUninstall.ps1" uninstallScript;
  in
  pkgs.runCommand filename
    {
      nativeBuildInputs = [
        pkgs.findutils
        pkgs.zip
      ];
      passthru = {
        inherit
          id
          version
          filename
          sidecarFiles
          ;
      };
    }
    ''
      mkdir -p pkg/tools
      cp "${nuspec}" "pkg/${id}.nuspec"
      cp "${installPs1}" "pkg/tools/chocolateyInstall.ps1"
      ${lib.optionalString (uninstallScript != "") ''
        cp "${uninstallPs1}" "pkg/tools/chocolateyUninstall.ps1"
      ''}
      ${lib.concatStringsSep "\n" (
        lib.mapAttrsToList (name: path: ''
          cp "${path}" "pkg/tools/${name}"
        '') extraTools
      )}
      find pkg -exec touch -h -d @315532800 {} +
      (cd pkg && find . -type f | LC_ALL=C sort | TZ=UTC zip -q -X -@ "$out")
    ''
)
