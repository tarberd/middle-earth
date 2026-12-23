# Dotman-Compatible Dotfiles Layout for Cross-Platform Portability

Dotfiles in this repository are consumed declaratively by NixOS configurations and imperatively on non-NixOS machines via `dotman`. Even though `dotman` has its own lifecycle outside this infrastructure repository, `dotfiles/` must retain the `dotman` directory and metadata layout so the same configuration files remain usable on both NixOS and non-NixOS systems without maintaining divergent copies.
