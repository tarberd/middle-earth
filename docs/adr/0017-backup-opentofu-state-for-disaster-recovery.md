# Preserve OpenTofu State Under Service State for Catastrophic Recovery

OpenTofu state is not a disposable cache derivable 1:1 from declarative infrastructure definitions: it records the binding between declared resources and live provider-assigned identifiers. Losing state breaks subsequent reconciliation on already-existing external resources until manually imported and permanently orphans resources later removed from configuration. Therefore, OpenTofu state is stored under Service State and included in versioned off-site backups rather than treated as ephemeral local state.
