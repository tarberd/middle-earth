# Non-Root Administration with Shared User Tooling Across All Hosts

Routine interactive administration directly as `root` is avoided across the fleet as an operational safety practice. Every NixOS host—including headless routers and public VPS instances—provisions the unprivileged administrative user alongside `root`, with consistent interactive CLI tooling and dotfiles available to both accounts so diagnostics and emergency maintenance work identically across machines.
