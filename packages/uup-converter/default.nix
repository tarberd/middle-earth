{
  mkFlakeModule,
  nixpkgs,
  ...
}:
let
  system = "x86_64-linux";
  pkgs = nixpkgs.legacyPackages.${system};
  lib = pkgs.lib;

  rev = "65030a1e6928dc05b163e49cf23882eb8fefccd4";
  version = "0.7.3";

  convertSh = pkgs.fetchurl {
    url = "https://git.uupdump.net/uup-dump/converter/raw/commit/${rev}/convert.sh";
    sha256 = "fde98886a8d0c15de9c685a3b5bd19e66ddbbcde9fda634c7af1aa0720c2b9fc";
  };

  convertVePlugin = pkgs.fetchurl {
    url = "https://git.uupdump.net/uup-dump/converter/raw/commit/${rev}/convert_ve_plugin";
    sha256 = "02db2f5f2caf742daa6aeaa189d9af27775e8457db48fadd8d71bb1be5982eae";
  };

  # When UUP_PREPARE_ONLY=1, stop right before ISO mastering so onehost can
  # slipstream UUP updates offline into ISODIR/sources/install.wim before mkisofs.
  prepareOnlySnippet = ''
    if [ "''${UUP_PREPARE_ONLY:-0}" = "1" ]; then
      printf 'ISO_LABEL=%s\nARCH=%s\nEDITION_ID=%s\nEDITION_NAME=%s\n' \
        "$isoLabel" "$arch" "$isoEdition" "$editionName" > uup-meta.env
      rm -rf "$tempDir"
      echo -e "\033[1;92mISODIR prepared.\033[0m"
      exit 0
    fi

    echo -e "$infoColor""Creating ISO image...""$resetColor"
  '';

  runtimeDeps = [
    pkgs.aria2
    pkgs.bash
    pkgs.cabextract
    pkgs.cdrtools
    pkgs.chntpw
    pkgs.coreutils
    pkgs.findutils
    pkgs.gawk
    pkgs.gnugrep
    pkgs.gnused
    pkgs.which
    pkgs.wimlib
  ];
in
mkFlakeModule { } (
  pkgs.stdenvNoCC.mkDerivation {
    pname = "uup-converter";
    inherit version;

    dontUnpack = true;
    dontBuild = true;

    installPhase = ''
      runHook preInstall

      mkdir -p "$out/bin" "$out/libexec/uup-converter"

      cp "${convertSh}" "$out/libexec/uup-converter/convert.sh"
      cp "${convertVePlugin}" "$out/libexec/uup-converter/convert_ve_plugin"
      printf "VIRTUAL_EDITIONS_LIST=''\n" > "$out/libexec/uup-converter/convert_config_linux"
      chmod 0755 "$out/libexec/uup-converter/convert.sh"
      chmod 0644 "$out/libexec/uup-converter/convert_ve_plugin" "$out/libexec/uup-converter/convert_config_linux"

      substituteInPlace "$out/libexec/uup-converter/convert.sh" \
        --replace-fail \
          'echo -e "$infoColor""Creating ISO image...""$resetColor"' \
          ${lib.escapeShellArg prepareOnlySnippet}

      patchShebangs "$out/libexec/uup-converter/convert.sh"

      cat > "$out/bin/uup-converter" <<EOF
      #!${pkgs.bash}/bin/bash
      export PATH="${lib.makeBinPath runtimeDeps}:\$PATH"
      exec "$out/libexec/uup-converter/convert.sh" "\$@"
      EOF
      chmod 0755 "$out/bin/uup-converter"

      runHook postInstall
    '';

    meta = {
      description = "UUP dump Linux ISO converter script wrapped with cdrtools and prepare-only mode";
      homepage = "https://git.uupdump.net/uup-dump/converter";
      mainProgram = "uup-converter";
      platforms = lib.platforms.linux;
    };
  }
)
