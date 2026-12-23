# Restrict Flake Input Overrides to Shared Runtime and Plugin Contracts

Multiple pinned versions of private transitive dependencies coexisting in a Nix flake lockfile is an intended isolation guarantee, not bloat to eliminate. Injecting different revisions of third-party internal build or evaluation helpers via `follows` breaks upstream test assumptions for negligible gain. Input overrides are therefore restricted to shared system-wide runtime closures and direct plugin-to-host module contracts; third-party internal transitive dependencies remain pinned as declared upstream.
