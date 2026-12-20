{
  mkFlakeModule,
  ...
}:
mkFlakeModule { } (
  {
    pkgs,
    username,
  }:
  {
    prompts.password.description = "Password for user ${username}";
    generator = pkgs.writeShellScript "gen-${username}-hash" ''
      ${pkgs.mkpasswd}/bin/mkpasswd -m sha-512 -s < "$prompts/password" > "$out/hashed_password"
    '';
    files.hashed_password = {
      owner = "root";
      group = "root";
      mode = "0400";
    };
  }
)
