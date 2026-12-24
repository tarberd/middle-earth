# `nofail` Secondary Storage Mounts with Mount-Gated Provisioning

Secondary data storage tiers (**Service State**, **Archive**, and their snapshot subvolumes) are mounted with `nofail` so a failed or absent data disk never blocks the host from booting into a reachable state. Essential host functions—such as SSH access and the software router—must remain available for remote recovery even when secondary storage is offline.

To prevent silent writes onto the root filesystem when secondary storage is absent, directory and subvolume creation inside secondary mountpoints must never run unconditionally at boot. Instead, storage layout initialization and dependent services are gated on the underlying mountpoint being actively mounted, ensuring services hold off cleanly until the real storage volume is present.
