# Non-Root Administration with Shared User Tooling Across All Hosts

It is ok and sometimes even desirable that hosts declared by this flake provision the unprivileged administrative user alongside `root`, with consistent interactive CLI tooling and dotfiles available to both accounts so diagnostics and emergency maintenance work identically across machines.
It is also fine for this flake to provision non-host-relevant configuration files on the respective host. For example, provisioning wallpapers into a headless router.
