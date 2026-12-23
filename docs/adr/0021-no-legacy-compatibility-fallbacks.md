# No Legacy Compatibility Fallbacks Without Explicit Approval

Code must not retain compatibility fallbacks, dual-path readers, or silent defaults to support behavior that has been superseded by a new contract, unless explicitly authorized and documented in an ADR. Whenever a contract change affects existing artifacts, persisted state, or third-party integrations, engineers and agents must identify every affected artifact upfront and sync with the user on whether to adapt, migrate, or replace them—especially when the transition involves multi-step ordering or sensitive data.
