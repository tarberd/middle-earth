# Runtime Daemons Decoupled from Dedicated Workload Services

Host virtualization and container runtimes remain decoupled from secondary storage mounts (**Service State** and **Archive**) so that a degraded boot with an offline data disk keeps host runtimes available for infrastructure workloads and recovery diagnostics.

Every server workload served by the host is orchestrated by its own dedicated host service unit rather than relying on runtime-internal autostart. Each workload service unit declares its exact runtime and storage mount preconditions, guaranteeing that:

- Workloads depending on secondary storage are skipped cleanly on a degraded boot and start automatically once storage is mounted.
- Workload shutdown completes cleanly before secondary storage unmounts on host reboot or poweroff.
- Operators inspect and control every served workload through one consistent host service interface.
