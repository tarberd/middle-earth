# Validation and Testing Guide

How agents and contributors validate, test, and verify changes in this repository.

## Full Flake Gate

Before declaring any change complete or committing, run the full Nix flake validation gate:
```bash
nix flake check
```

This deterministically verifies:
- `formatting`: `nixfmt --check` across all `.nix` files.
- `onehost`, `onehost-fmt`, `onehost-clippy`: builds and runs the full Rust test suite, `cargo fmt --all -- --check`, and `cargo clippy --workspace --all-targets -- -D warnings`.
- `onehost-manifest`: runs `onehost validate` against the generated `onehost.json`, OEMDRV/seed ISOs, and Domain Template XMLs.
- `dns-tf`, `gameservers-tf`: runs `tofu init -backend=false && tofu validate` against the generated OpenTofu configs.
- `apps`: builds all CLI app derivations (running `shellcheck` on every `writeShellApplication`).
- `nixos-gandalf`, `nixos-sauron`, `nixos-shire`: evaluates and builds the `toplevel` derivation for every declared host.

## Hermetic DevShell (`packages/onehost`)

For fast inner-loop Rust development and targeted `/tdd` test runs, invoke Cargo through the hermetic `onehost` devShell (which provides `rustc`, `cargo`, `clippy`, `rustfmt`, `gcc`, `qemu-utils`, and `libvirt`):

```bash
# Full workspace test suite
nix develop .#onehost -c cargo test --manifest-path packages/onehost/Cargo.toml --workspace

# Single integration test during /tdd loops
nix develop .#onehost -c cargo test --manifest-path packages/onehost/Cargo.toml --test <test_name>

# Formatting and Clippy lint floor
nix develop .#onehost -c cargo fmt --manifest-path packages/onehost/Cargo.toml --all -- --check
nix develop .#onehost -c cargo clippy --manifest-path packages/onehost/Cargo.toml --workspace --all-targets -- -D warnings
```

`packages/onehost/Cargo.toml` and `packages/onehost/clippy.toml` enforce strict non-negotiable lints across all targets:
- `unused = "deny"`, `dead_code = "deny"`, `unused_variables = "deny"`, `unused_mut = "deny"`, `unused_imports = "deny"`, `unreachable_code = "deny"`, `unused_qualifications = "deny"`
- `clippy::allow_attributes = "deny"`, `clippy::used_underscore_binding = "deny"`, `clippy::pub_underscore_fields = "deny"`, `clippy::no_effect_underscore_binding = "deny"`
- `clippy::unwrap_used = "deny"`, `clippy::panic = "deny"`
- `clippy::needless_for_each = "deny"`, `clippy::disallowed_methods = "deny"` (`Iterator::for_each`, `Iterator::try_for_each`)
- `clippy::match_same_arms = "deny"`, `clippy::unnecessary_wraps = "deny"`

## Architectural and Standards Validation

- Consult [CODING_STANDARDS.md](../../CODING_STANDARDS.md) for the Rust and Nix standards evaluated by `/code-review`.
- Consult [docs/adr/](../adr/) and [GLOSSARY.md](../../GLOSSARY.md) for recorded architectural decisions and canonical domain terms.
