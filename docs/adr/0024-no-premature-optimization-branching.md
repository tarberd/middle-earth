# No Premature Optimization That Forks Code Paths

Performance optimizations—especially those that split a single semantic operation into multiple runtime code paths (such as fast-path / fallback branches with differing side effects or aliasing behavior)—must not be introduced preemptively.

Forked optimization paths multiply the behavioral surface area that must be reasoned about, tested, and maintained, and routinely introduce subtle hazards when the fast path and fallback path carry different semantics. Code must prefer a single, clear, semantically uniform implementation unless a performance requirement is empirically justified and the optimization trade-off is explicitly documented in an ADR.
