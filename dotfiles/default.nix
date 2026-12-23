{
  mkFlakeModule,
  nixpkgs,
  ...
}:
let
  inherit (nixpkgs) lib;

  parseDotmanProfile =
    profilePath:
    let
      entries = builtins.readDir profilePath;
      dirs = builtins.filter (name: entries.${name} == "directory") (builtins.attrNames entries);

      processDir =
        dirName:
        let
          dirPath = profilePath + "/${dirName}";
          tomlPath = dirPath + "/dotman.toml";
        in
        if builtins.pathExists tomlPath then
          let
            toml = fromTOML (builtins.readFile tomlPath);
            dotman =
              if builtins.hasAttr "dotman" toml then
                toml.dotman
              else
                throw "Missing [dotman] table in ${toString tomlPath}";

            rawConfigPath =
              if builtins.hasAttr "config_path" dotman then
                dotman.config_path
              else
                throw "Missing dotman.config_path in ${toString tomlPath}";

            baseTarget =
              if rawConfigPath == "$HOME" then
                ""
              else if lib.hasPrefix "$HOME/" rawConfigPath then
                lib.removePrefix "$HOME/" rawConfigPath
              else
                throw "Unsupported dotman.config_path '${rawConfigPath}' in ${toString tomlPath} (must be \"$HOME\" or start with \"$HOME/\")";

            fileMapList = dotman.file_map or [ ];
            fileMap = builtins.listToAttrs (map (m: lib.nameValuePair m.file m.link) fileMapList);

            compEntries = builtins.readDir dirPath;
            compFiles = builtins.filter (n: n != "dotman.toml") (builtins.attrNames compEntries);

            links = builtins.listToAttrs (
              map (
                fileName:
                let
                  targetFileName = fileMap.${fileName} or fileName;
                  finalTargetPath = if baseTarget == "" then targetFileName else "${baseTarget}/${targetFileName}";
                in
                lib.nameValuePair finalTargetPath {
                  source = dirPath + "/${fileName}";
                }
              ) compFiles
            );
          in
          links
        else
          { };
    in
    builtins.foldl' (
      acc: dir:
      let
        dirLinks = processDir dir;
        collisions = builtins.filter (target: builtins.hasAttr target acc) (builtins.attrNames dirLinks);
      in
      assert lib.assertMsg (
        collisions == [ ]
      ) "Conflicting dotfile target path(s) in '${dir}': ${lib.concatStringsSep ", " collisions}";
      acc // dirLinks
    ) { } dirs;
in
mkFlakeModule { } {
  inherit parseDotmanProfile;
  sushi = parseDotmanProfile ./sushi;
}
