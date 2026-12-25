# Coding Standards

Coding standards and architectural rules for this repository. These standards are enforced during development and evaluated by the `code-review` skill.

## Cross-Cutting Rules

### No Legacy Compatibility Fallbacks
See [ADR-0021 (No Legacy Compatibility Fallbacks Without Explicit Approval)](docs/adr/0021-no-legacy-compatibility-fallbacks.md).
- Never add fallback branches or compatibility shims for superseded contracts unless explicitly documented in an ADR.
- Before changing a contract that affects existing live artifacts, persisted state, or external integrations, always sync with the user on whether to adapt, migrate, or replace them when the transition is non-trivial (multi-step temporal/spatial ordering) or touches sensitive data.

### No Speculative Branches (YAGNI)
- Do not add nullable guards, optional modes, or abstractions for callers or variants that do not exist in the repository yet. Only branch on variation that actually exists today.

### No Premature Optimization Branching
See [ADR-0024 (No Premature Optimization That Forks Code Paths)](docs/adr/0024-no-premature-optimization-branching.md).
- Do not introduce preemptive optimizations—especially fast-path / fallback splits that multiply runtime code paths or introduce differing aliasing or side-effect semantics—unless empirically justified and explicitly documented in an ADR.

## Rust (`packages/onehost`)

See [ADR-0010 (Functional Rust Idioms and Pure Core Architecture)](docs/adr/0010-functional-rust-idioms.md).

### 1. Pure Core / Imperative Shell
- **Stateless Domain Logic**: Planners, parsers, and XML AST transformations must be pure, deterministic functions that take immutable inputs and return plain data structures.
- **Isolate Side Effects**: All side effects must sit at the boundary: hypervisor interactions sit behind the `Hypervisor` boundary port (implemented by `VirshHypervisor` in production and an in-memory `FakeHypervisor` in tests), while disk and image manipulations directly utilize the local-substitutable `QemuImgStorage` toolchain against temporary directories, avoiding mockable traits and interaction-recording spies.
- **Canonical Exemplar**: See [`packages/onehost/src/lifecycle/planner.rs`](packages/onehost/src/lifecycle/planner.rs) (`DomainLifecyclePlanner`) and [`packages/onehost/src/domain/element.rs`](packages/onehost/src/domain/element.rs) (`DomainXmlElement`).

### 2. Immutability & Functional Combinators
- **Expression-Oriented**: Prefer expressions and pattern matching (`match`, `if let`) over early returns and procedural state machines.
- **Combinators over Loops**: Transform collections and sequences using value-producing iterator combinators (`map`, `filter`, `fold`, `try_fold`, `chain`, `collect::<Result<_, _>>()`) across both `src/` and `tests/`. Both imperative `for`/`while` loops and side-effecting `.for_each(...)` / `.try_for_each(...)` combinators are forbidden.
- **Functional Builders**: When building or mutating domain structures, use functional builder patterns (`fn with_*(self, ...) -> Self`) returning new or updated instances.

### 3. Total Error Handling & Explicit Types
- **No Unchecked Unwraps or Panics**: Neither `src/` nor `tests/` may call `.unwrap()` or `panic!()`. Use `?` in production code and `.expect("reason")` or `assert!(matches!(...))` in tests.
- **Typed Error Enums**: Model domain and boundary failures using explicit `thiserror` enums. Never use stringly-typed errors or bare `anyhow` in domain code. Every failure path gets a typed variant, including cases the platform or std rules out; such variants need no tests when only a fake could reach them. A value that must be present never falls back to a default.
- **Parse, Don't Validate**: Encode invariants directly into algebraic data types (ADTs) at boundaries. A conversion gives every value of its input type a meaningful result. When only some inputs have one, either narrow the input to a type holding just those values (output → failed output → error) or widen the output to represent the missing results (output → `Option<error>`); both are fine. A caller's prior check never stands in for either.

### 4. Algebraic Data Types & Zero Dead Code
- **Zero Mutation**: Objects must be born in a valid state. All ADT methods must consume `self` or `&self`. No `&mut self` is allowed anywhere.
- **No Setters and Getters**: Treat all objects as immutable with public attributes, leveraging move semantics for setting new values.
- **Zero Dead Code**: Unused struct fields, function/method parameters, types, and local bindings must never exist anywhere in the repository (`src/` or `tests/`) for any reason. Delete unused fields, parameters, and bindings outright — never silence compiler warnings with a leading underscore (`_field`, `_param`, `_var`) or `#[allow(...)]` / `#[expect(...)]` attributes.

## Nix

See [ADR-0013 (Explicit Nix Arguments Without Optional Defaults)](docs/adr/0013-explicit-nix-arguments-no-defaults.md).

### 1. Explicit Arguments Only (No Optional Defaults)
- **No Optional Function Parameters**: Repository-owned Nix functions must never define default parameter values (`{ param ? default }:`). Every parameter must be required and explicitly passed by callers (passing `null`, `""`, `[ ]`, or `{ }` explicitly when intentionally empty).
- **No Implicit Schema Fallbacks**: Repository-owned declarative configuration schemas (such as VM/container instance definitions) must never use `cfg.field or default` or `cfg ? field` to silently backfill omitted attributes; define every field explicitly at the declaration site so missing or misspelled keys fail immediately at Nix evaluation time.
- **Permitted External Boundaries**: Sparse map lookups on external data (e.g., `dotman.toml` `file_map` or host role maps), upstream `nixpkgs` `overrideAttrs (old: ...)` hooks (`old.buildInputs or [ ]`, `old.passthru or { }`), and typed NixOS `lib.mkOption { default = ...; }` declarations remain permitted.


