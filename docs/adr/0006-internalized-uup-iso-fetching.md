# Internalized UUP ISO Fetching Engine in Onehost

Onehost natively manages the retrieval, offline update slipstreaming, and mastering of Windows installation ISOs when missing from the depot ISO cache, achieving functional parity with Microsoft's Windows-host `uup_download_windows.cmd` pipeline while keeping each responsibility cleanly separated:

1. **UUP Package Acquisition & Content-Addressed SHA-1 Cache (`image/uup.rs` — `UupPackageFetcher`)**:
   - Fetches the release's `aria2` manifest from `uupdump.net/get.php?id=<uup_id>&pack=<language>&edition=<edition>&aria2=2` via `curl` (aborting on `#UUPDUMP_ERROR:`).
   - Checks every SHA-1-checksummed entry against an ephemeral content-addressed blob cache at `$XDG_CACHE_HOME/onehost/uup/sha1/<sha1>` for the invoking user (`sudo`/`doas` uses root's cache dir), reusing identical language-neutral and cross-release packages across languages and `uup_id` bumps without placing ephemeral files in the Depot.
   - Downloads only cache misses via `aria2c` into an isolated `/tmp` staging directory, promotes verified blobs (without `.aria2` sidecars) as read-only entries into `$XDG_CACHE_HOME/onehost/uup/sha1/`, and materializes a hermetic caller-owned `/tmp/.../UUPs/` directory via independent file copies (isolating the content-addressed cache from any scratch mutation). Has zero knowledge of QEMU, ISO mastering, or `depot_iso_dir`.

2. **Base Installation ISO Builder & Offline WinPE Update Slipstreaming (`image/iso_builder.rs` — `BaseIsoBuilder`)**:
   - Operates exclusively on Stage 1 `IsoTagSpecification` (`<uup_id>/<edition>/<language>/r<iso_rev>`, declared in top-level `manifest.isos`), decoupled from Stage 2 flavors and image revisions.
   - Short-circuits immediately when `<depot_iso_dir>/<uup_id>-<edition>-<language>-r<iso_rev>.iso` already exists.
   - Otherwise allocates an ephemeral `/tmp/onehost-iso-XXXXXX/` scratch directory, calls `UupPackageFetcher`, and invokes the pinned Nix-packaged `uup-converter` derivation (`packages/uup-converter`, `convert.sh` + `convert_ve_plugin` with `UUP_PREPARE_ONLY=1`) to assemble `ISODIR/` (`boot.wim`, base `install.wim`, bootloaders).
   - When UUP update packages (`*.msu`, `*windows1*-kb*.cab`, `ssu-*.cab`) are present, integrates them directly into the ISO for 100% parity with Windows `uup_download_windows.cmd`:
     - Setup Dynamic Update `.cab`s (without `update.mum`) are extracted lowercase onto both `ISODIR/sources/` and `boot.wim` Index 2 `/sources` via `cabextract -L` + `wimlib-imagex update` so Windows Setup's `SetupHost.exe` hash matches the media.
     - OS cumulative/enablement/`.NET` updates and WinRE SafeOS updates are applied offline via Microsoft's native `Dism.exe` inside a headless WinPE QEMU VM (via shared `image/qemu.rs`, streaming `[uup-dism]` over `COM1`), followed by `/Cleanup-Image /StartComponentCleanup /ResetBase` and uncompressed capture.
     - On Linux, `7z` extracts the updated `install.wim` in pure userspace, `wimlib-imagex` recompresses it across all host threads (`LZX`) and restores `FLAGS` metadata, and `cdrtools` `mkisofs` masters the final standalone UDF ISO.
   - Verifies the ISO 9660/UDF signature (`CD001`/`BEA01`) and atomically stages `.tmp` → final `<uup_id>-<edition>-<language>-r<iso_rev>.iso` in `depot_iso_dir`, dropping `/tmp/onehost-iso-XXXXXX/` before Stage 2 begins.

3. **Shared Headless QEMU Runner (`image/qemu.rs`)**:
   - Provides shared Q35/SMM/OVMF headless QEMU execution, AHCI CD-ROM mounting, `sendkey ret` UEFI boot prompt automation, ANSI escape sanitization, and real-time prefixed `COM1` serial streaming for both Stage 1 (`BaseIsoBuilder` WinPE) and Stage 2 (`ImageBuilder` golden master).
