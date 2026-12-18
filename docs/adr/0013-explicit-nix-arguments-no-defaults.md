# Explicit Nix Arguments Without Optional Defaults

Custom Nix functions and internal declarative schemas across this flake forbid optional argument defaults (`{ param ? default }:`) and implicit schema fallback chains (`cfg.field or default`). Every caller must explicitly supply every attribute — using explicit empty values (`null`, `""`, `[ ]`, `{ }`) when a field is intentionally absent — so configuration files are self-documenting, typos or omitted fields fail immediately at evaluation time, and hidden default behavior cannot drift across call sites.

## Boundary Exceptions

This rule applies strictly to repository-owned Nix functions and internal schemas. It does **not** prohibit:
- Dynamic map lookups against sparse external or host-scoped dictionaries (e.g., `dotman.toml` `file_map` entries in `dotman2nix/default.nix` or host role maps `config.middle-earth.roles.${role} or [ ]`).
- Upstream `nixpkgs` override hooks (`overrideAttrs (old: ...)`) where upstream derivation attributes such as `old.passthru` or `old.buildInputs` may be omitted.
- Standard NixOS module system option schemas (`lib.mkOption { default = ...; }`), which are typed and evaluated by the NixOS module system itself.
