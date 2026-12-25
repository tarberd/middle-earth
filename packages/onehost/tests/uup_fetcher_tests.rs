use std::collections::HashMap;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use onehost::config::model::{
    FlavorConfiguration, OnehostManifest, StorageDirectoriesConfiguration,
};
use onehost::image::builder::{ImageBuildOptions, ImageBuildOutcome, ImageBuilder};
use onehost::image::iso_builder::{
    BaseIsoBuildError, BaseIsoBuildOutcome, BaseIsoBuilder, generate_winpe_slipstream_script,
    is_uup_update_filename, parse_uup_metadata_env, sort_winpe_update_filenames,
};
use onehost::image::tag::{ImageTagSpecification, IsoTagSpecification};
use onehost::image::uup::{
    UupPackageFetchError, UupPackageFetcher, build_uup_aria2_script_url, detect_uupdump_error,
    parse_aria2_manifest_entries, rewrite_aria2_block_output_filename,
};
use onehost::storage::QemuImgStorage;
use onehost::xdg::{XdgBaseDirectories, XdgDirectoryResolutionError};

const SHARED_SHA1: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const JA_JP_SHA1: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const EN_US_SHA1: &str = "cccccccccccccccccccccccccccccccccccccccc";
const LCU_SHA1: &str = "dddddddddddddddddddddddddddddddddddddddd";
const EKB_SHA1: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const SETUP_DU_SHA1: &str = "ffffffffffffffffffffffffffffffffffffffff";

const FAKE_SWTPM_SCRIPT: &str = r#"#!/bin/sh
CTRL=""
while [ $# -gt 0 ]; do
  case "$1" in
    --ctrl) CTRL="$2"; shift 2 ;;
    *) shift ;;
  esac
done
SOCK_PATH="${CTRL#*path=}"
if [ -n "$SOCK_PATH" ]; then
  : > "$SOCK_PATH"
fi
exec sleep 60
"#;

fn write_executable_script(path: &Path, content: &str) {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new("sh")
        .args(["-c", r#"cat > "$1" && chmod 0755 "$1""#, "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("spawn sh to write executable script");

    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(content.as_bytes())
        .expect("write script body");

    let status = child.wait().expect("wait for script writer");
    assert!(status.success(), "failed to write executable script");
}

struct Stage1TestFixture {
    temporary_directory: tempfile::TempDir,
    storage_config: StorageDirectoriesConfiguration,
    cache_dir: PathBuf,
    bin_dir: PathBuf,
    iso_tag: IsoTagSpecification,
    image_tag: ImageTagSpecification,
    curl_script: PathBuf,
    aria2c_script: PathBuf,
    converter_script: PathBuf,
    cabextract_script: PathBuf,
    wimlib_script: PathBuf,
    mkisofs_script: PathBuf,
    sevenzip_script: PathBuf,
    winpe_qemu_script: PathBuf,
}

impl Stage1TestFixture {
    fn new() -> Self {
        let temporary_directory = tempfile::tempdir().expect("create tempdir");
        let base = temporary_directory.path();
        let depot_store_dir = base.join("depot-store");
        let depot_iso_dir = base.join("depot-iso");
        let depot_backup_dir = base.join("depot-backup");
        let nvram_dir = base.join("nvram");
        let nvram_template = base.join("OVMF_VARS.fd");
        let ovmf_code = base.join("OVMF_CODE.fd");
        let cache_dir = base.join("xdg-uup-cache");
        let bin_dir = base.join("bin");

        std::fs::create_dir_all(&depot_store_dir).expect("create depot store");
        std::fs::create_dir_all(&depot_iso_dir).expect("create depot iso");
        std::fs::create_dir_all(&depot_backup_dir).expect("create depot backup");
        std::fs::create_dir_all(&nvram_dir).expect("create nvram dir");
        std::fs::create_dir_all(&cache_dir).expect("create cache dir");
        std::fs::create_dir_all(&bin_dir).expect("create bin dir");
        std::fs::write(&nvram_template, b"OVMF_VARS").expect("write nvram template");
        std::fs::write(&ovmf_code, b"OVMF_CODE").expect("write ovmf code");

        let storage_config = StorageDirectoriesConfiguration::new(
            depot_store_dir,
            depot_iso_dir,
            depot_backup_dir,
            nvram_dir,
            nvram_template,
            ovmf_code,
        );

        let iso_tag: IsoTagSpecification =
            "ba6eafb7-6fd3-4fb9-8462-3d86b81835b3/professional/ja-jp/r1"
                .parse()
                .expect("valid iso tag");
        let image_tag: ImageTagSpecification =
            "ba6eafb7-6fd3-4fb9-8462-3d86b81835b3/professional/ja-jp/looking-glass-jp/r1"
                .parse()
                .expect("valid image tag");

        let curl_script = bin_dir.join("fake-curl.sh");
        write_executable_script(
            &curl_script,
            &format!(
                r#"#!/bin/sh
OUT=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) OUT="$2"; shift 2 ;;
    *) shift ;;
  esac
done
cat <<'EOF' > "$OUT"
https://example.invalid/shared.esd
  out=Shared-Base-Package.esd
  checksum=sha-1={SHARED_SHA1}

https://example.invalid/ja-jp.esd
  out=Professional_ja-jp.esd
  checksum=sha-1={JA_JP_SHA1}
EOF
exit 0
"#
            ),
        );

        let aria2c_script = bin_dir.join("fake-aria2c.sh");
        write_executable_script(
            &aria2c_script,
            r#"#!/bin/sh
DEST=""
INPUT=""
while [ $# -gt 0 ]; do
  case "$1" in
    -d) DEST="$2"; shift 2 ;;
    -i) INPUT="$2"; shift 2 ;;
    *) shift ;;
  esac
done
mkdir -p "$DEST"
printf '\033[1;32m[#123456 500MiB/500MiB(100%%) DL:25MiB]\033[0m\n'
grep '^  out=' "$INPUT" | sed 's/^  out=//' | while IFS= read -r NAME; do
  printf 'payload:%s\n' "$NAME" > "$DEST/$NAME"
done
exit 0
"#,
        );

        let converter_script = bin_dir.join("fake-uup-converter.sh");
        write_executable_script(
            &converter_script,
            r#"#!/bin/sh
set -e
UUP_DIR="$2"
if [ "$UUP_PREPARE_ONLY" != "1" ]; then
  echo "Expected UUP_PREPARE_ONLY=1" >&2
  exit 1
fi
printf '\033[1;94mCreating ISO structure...\033[0m\n'
mkdir -p ISODIR/boot ISODIR/efi/microsoft/boot ISODIR/sources
printf 'BOOTMGR' > ISODIR/bootmgr
printf 'BOOTWIM' > ISODIR/sources/boot.wim
: > ISODIR/sources/install.wim
for f in "$UUP_DIR"/*; do
  printf 'FILE=%s\n' "$(basename "$f")" >> ISODIR/sources/install.wim
  cat "$f" >> ISODIR/sources/install.wim
done
cat <<'EOF' > uup-meta.env
ISO_LABEL=26100.1_X64_JA-JP
ARCH=x64
EDITION_ID=Professional
EDITION_NAME=Windows 11 Professional
EOF
printf '\033[1;92mISODIR prepared.\033[0m\n'
"#,
        );

        let cabextract_script = bin_dir.join("fake-cabextract.sh");
        write_executable_script(
            &cabextract_script,
            r#"#!/bin/sh
if [ "$1" = "-l" ]; then
  case "$2" in
    *SetupDU*) echo "  1234 | setuphost.exe" ;;
    *) echo "  1234 | update.mum" ;;
  esac
  exit 0
fi
if [ "$1" = "-q" ] && [ "$2" = "-L" ] && [ "$3" = "-d" ]; then
  printf 'SETUP_DU_APPLIED\n' > "$4/setup-du-marker.txt"
  exit 0
fi
exit 1
"#,
        );

        let wimlib_script = bin_dir.join("fake-wimlib.sh");
        write_executable_script(
            &wimlib_script,
            r#"#!/bin/sh
set -e
CMD="$1"
case "$CMD" in
  update)
    if [ "$3" = "2" ] && [ "$4" = "--command" ]; then
      case "$5" in
        *" /sources") printf 'BOOT_WIM_SETUP_DU_APPLIED\n' >> "$2" ;;
      esac
    fi
    exit 0
    ;;
  info) exit 0 ;;
  export)
    SRC="$2"
    DST="$4"
    cp "$SRC" "$DST"
    printf 'RECOMPRESSED_LZX\n' >> "$DST"
    exit 0
    ;;
esac
exit 1
"#,
        );

        let mkisofs_script = bin_dir.join("fake-mkisofs.sh");
        write_executable_script(
            &mkisofs_script,
            r#"#!/bin/sh
set -e
OUT=""
SRC=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) OUT="$2"; shift 2 ;;
    -b|-V|-iso-level|--hide) shift 2 ;;
    --*) shift ;;
    *) SRC="$1"; shift ;;
  esac
done
dd if=/dev/zero of="$OUT" bs=1 count=32769 2>/dev/null
printf 'CD001' >> "$OUT"
if [ -f "$SRC/sources/boot.wim" ]; then
  cat "$SRC/sources/boot.wim" >> "$OUT"
fi
if [ -f "$SRC/sources/install.wim" ]; then
  cat "$SRC/sources/install.wim" >> "$OUT"
fi
if [ -f "$SRC/sources/setup-du-marker.txt" ]; then
  cat "$SRC/sources/setup-du-marker.txt" >> "$OUT"
fi
if [ -d "$SRC/uup-updates" ]; then
  printf 'HAS_UUP_UPDATES_DIR\n' >> "$OUT"
fi
printf 'ISO mastered.\n'
"#,
        );

        let sevenzip_script = bin_dir.join("fake-7z.sh");
        write_executable_script(
            &sevenzip_script,
            r#"#!/bin/sh
set -e
OUTDIR=""
for arg in "$@"; do
  case "$arg" in
    -o*) OUTDIR="${arg#-o}" ;;
  esac
done
printf 'OK\n' > "$OUTDIR/slipstream.ok"
printf 'SLIPSTREAMED_26H2_INSTALL_WIM\n' > "$OUTDIR/install.wim"
exit 0
"#,
        );

        let winpe_qemu_script = bin_dir.join("fake-winpe-qemu.sh");
        write_executable_script(
            &winpe_qemu_script,
            r#"#!/bin/sh
printf '\033[2J==> [1/6] Applying base install.wim\r\n'
printf '==> [5/6] DisplayVersion REG_SZ 26H2\r\n'
printf '==> WinPE offline slipstreaming complete. Shutting down...\r\n'
exit 0
"#,
        );

        Self {
            temporary_directory,
            storage_config,
            cache_dir,
            bin_dir,
            iso_tag,
            image_tag,
            curl_script,
            aria2c_script,
            converter_script,
            cabextract_script,
            wimlib_script,
            mkisofs_script,
            sevenzip_script,
            winpe_qemu_script,
        }
    }

    fn expected_iso_path(&self) -> PathBuf {
        self.storage_config
            .depot_iso_dir
            .join("ba6eafb7-6fd3-4fb9-8462-3d86b81835b3-professional-ja-jp-r1.iso")
    }

    fn package_fetcher<'a>(&self, storage: &'a QemuImgStorage) -> UupPackageFetcher<'a> {
        UupPackageFetcher::new(storage)
            .with_curl_binary(&self.curl_script)
            .with_aria2c_binary(&self.aria2c_script)
            .with_cache_dir(&self.cache_dir)
    }

    fn base_iso_builder<'a>(&self, storage: &'a QemuImgStorage) -> BaseIsoBuilder<'a> {
        BaseIsoBuilder::new(storage)
            .with_package_fetcher(self.package_fetcher(storage))
            .with_converter_binary(&self.converter_script)
            .with_cabextract_binary(&self.cabextract_script)
            .with_wimlib_binary(&self.wimlib_script)
            .with_mkisofs_binary(&self.mkisofs_script)
            .with_sevenzip_binary(&self.sevenzip_script)
            .with_qemu_binary(&self.winpe_qemu_script)
    }
}

#[test]
fn test_build_uup_aria2_script_url_formats_canonical_release_tuple() {
    let tag: IsoTagSpecification = "ba6eafb7-6fd3-4fb9-8462-3d86b81835b3/professional/ja-jp/r1"
        .parse()
        .expect("valid iso tag");
    assert_eq!(
        build_uup_aria2_script_url(&tag),
        "https://uupdump.net/get.php?id=ba6eafb7-6fd3-4fb9-8462-3d86b81835b3&pack=ja-jp&edition=professional&aria2=2"
    );
}

#[test]
fn test_detect_uupdump_error_parses_upstream_directive() {
    assert_eq!(
        detect_uupdump_error("#UUPDUMP_ERROR:EMPTY_FILELIST\n"),
        Some("EMPTY_FILELIST".to_string())
    );
    assert_eq!(
        detect_uupdump_error("http://example.com/a.esd\n  out=a.esd\n"),
        None
    );
}

#[test]
fn test_parse_aria2_manifest_entries_parses_hashed_and_unhashed_blocks_and_rejects_traversal() {
    let manifest = format!(
        "# comment line\n\
         http://example.invalid/a\n  out=Base.ESD\n  checksum=sha-1={}\n\n\
         http://example.invalid/b\n  out=Extra.cab\n",
        SHARED_SHA1.to_ascii_uppercase()
    );
    let entries = parse_aria2_manifest_entries(&manifest).expect("valid manifest parses");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].output_filename, "Base.ESD");
    assert_eq!(entries[0].sha1.as_deref(), Some(SHARED_SHA1));
    assert_eq!(entries[1].output_filename, "Extra.cab");
    assert_eq!(entries[1].sha1, None);

    let traversal_manifest = "http://example.invalid/evil\n  out=../../etc/passwd\n";
    let error = parse_aria2_manifest_entries(traversal_manifest)
        .expect_err("path traversal out= must be rejected");
    assert!(matches!(
        error,
        UupPackageFetchError::InvalidAria2OutputFilename { .. }
    ));
}

#[test]
fn test_rewrite_aria2_block_output_filename_replaces_only_out_directive() {
    let block =
        format!("http://example.invalid/pkg\n  out=Original.msu\n  checksum=sha-1={SHARED_SHA1}");
    let rewritten = rewrite_aria2_block_output_filename(&block, SHARED_SHA1);
    assert_eq!(
        rewritten,
        format!("http://example.invalid/pkg\n  out={SHARED_SHA1}\n  checksum=sha-1={SHARED_SHA1}")
    );
}

#[test]
fn test_pure_uup_metadata_parser_and_winpe_script_generator() {
    let meta = parse_uup_metadata_env(
        "ISO_LABEL=26100.1_X64_EN-US\nARCH=x64\nEDITION_ID=Professional\nEDITION_NAME=Windows 11 Professional\n",
        Path::new("uup-meta.env"),
    )
    .expect("valid metadata parses");
    assert_eq!(meta.iso_label, "26100.1_X64_EN-US");
    assert_eq!(meta.arch, "x64");
    assert_eq!(meta.edition_id, "Professional");
    assert_eq!(meta.edition_name, "Windows 11 Professional");

    assert!(is_uup_update_filename("Windows11.0-KB5143899-x64.msu"));
    assert!(is_uup_update_filename("Windows11.0-KB5121794-x64.cab"));
    assert!(is_uup_update_filename("SSU-26100.1-x64.cab"));
    assert!(!is_uup_update_filename("Microsoft-Windows-Notepad-FOD.cab"));

    let ordered = sort_winpe_update_filenames(&[
        "Windows11.0-KB5121794-x64.cab".to_string(),
        "Windows11.0-KB5143899-x64.msu".to_string(),
        "ssu-26100.1-x64.cab".to_string(),
        "Windows11.0-KB5043080-x64.msu".to_string(),
    ]);
    assert_eq!(
        ordered,
        vec![
            "ssu-26100.1-x64.cab",
            "Windows11.0-KB5043080-x64.msu",
            "Windows11.0-KB5143899-x64.msu",
            "Windows11.0-KB5121794-x64.cab",
        ]
    );

    let script = generate_winpe_slipstream_script(&ordered, "Windows 11 Professional");
    let pos_ssu = script.find("ssu-26100.1-x64.cab").expect("ssu present");
    let pos_chk = script
        .find("Windows11.0-KB5043080-x64.msu")
        .expect("checkpoint present");
    let pos_lcu = script
        .find("Windows11.0-KB5143899-x64.msu")
        .expect("lcu present");
    let pos_ekb = script
        .find("Windows11.0-KB5121794-x64.cab")
        .expect("ekb present");
    assert!(pos_ssu < pos_chk && pos_chk < pos_lcu && pos_lcu < pos_ekb);
    assert!(script.contains("PortName /t REG_SZ /d COM1"));
    assert!(script.contains("pnputil /restart-device \"ACPI\\PNP0501\\1\""));
    assert!(script.contains("mode COM1: baud=115200 parity=n data=8 stop=1"));
    assert!(script.contains("W:\\upd\\Windows11.0-KB5143899-x64.msu"));
    assert!(!script.contains("(WinRE)"));
    let pos_winre_capture = script
        .find("dism /Capture-Image /ImageFile:W:\\winre.new.wim")
        .expect("winre capture stages into winre.new.wim");
    let pos_winre_replace = script
        .find("move /y W:\\winre.new.wim W:\\os\\Windows\\System32\\Recovery\\winre.wim")
        .expect("winre replaces original only after capture");
    assert!(pos_winre_capture < pos_winre_replace);
    assert!(script.contains("DISM Capture-Image for winre.wim failed"));
    assert!(script.contains("attrib -s -h -r W:\\os\\Windows\\System32\\Recovery\\winre.wim"));
    assert!(script.contains("/StartComponentCleanup /ResetBase"));
    assert!(script.contains("W:\\slipstream.ok"));
    assert!(script.contains("wpeutil shutdown"));
}

#[test]
fn test_uup_package_fetcher_full_sha1_cache_hit_skips_aria2c_and_isolates_releases() {
    let fixture = Stage1TestFixture::new();
    let storage = QemuImgStorage::new();
    let sha1_dir = fixture.cache_dir.join("sha1");
    std::fs::create_dir_all(&sha1_dir).expect("create sha1 dir");
    std::fs::write(sha1_dir.join(SHARED_SHA1), b"CACHED_SHARED_BLOB").expect("seed shared");
    std::fs::write(sha1_dir.join(JA_JP_SHA1), b"CACHED_JA_JP_BLOB").expect("seed ja-jp");
    std::fs::write(sha1_dir.join(EN_US_SHA1), b"UNRELATED_EN_US_BLOB").expect("seed en-us");

    let target_uups = fixture.temporary_directory.path().join("isolated-uups");
    let mut progress = Vec::new();
    let materialized = fixture
        .package_fetcher(&storage)
        .with_aria2c_binary(fixture.bin_dir.join("must-not-run-aria2c"))
        .materialize_packages(&fixture.iso_tag, &target_uups, &mut progress)
        .expect("full SHA-1 cache hit succeeds without invoking aria2c");

    assert_eq!(materialized.cached_hits, 2);
    assert_eq!(materialized.downloaded_count, 0);
    assert_eq!(
        std::fs::read(target_uups.join("Shared-Base-Package.esd")).expect("read shared"),
        b"CACHED_SHARED_BLOB"
    );
    assert_eq!(
        std::fs::read(target_uups.join("Professional_ja-jp.esd")).expect("read ja-jp"),
        b"CACHED_JA_JP_BLOB"
    );
    assert!(!target_uups.join("Professional_en-us.esd").exists());

    // Materialized UUP files must be independent copies (distinct inodes) so scratch mutation never corrupts the cache
    let cached_shared_path = sha1_dir.join(SHARED_SHA1);
    let materialized_shared_path = target_uups.join("Shared-Base-Package.esd");
    assert_ne!(
        std::fs::metadata(&cached_shared_path)
            .expect("cached metadata")
            .ino(),
        std::fs::metadata(&materialized_shared_path)
            .expect("materialized metadata")
            .ino(),
        "materialized UUP file must not alias cached SHA-1 blob inode"
    );
    std::fs::write(&materialized_shared_path, b"MUTATED_SCRATCH_PAYLOAD")
        .expect("mutate materialized scratch file");
    assert_eq!(
        std::fs::read(&cached_shared_path).expect("read cached blob after scratch mutation"),
        b"CACHED_SHARED_BLOB"
    );
}

#[test]
fn test_uup_package_fetcher_preserves_verified_blobs_on_partial_aria2_failure() {
    let fixture = Stage1TestFixture::new();
    let staging_parent = fixture.temporary_directory.path().join("staging-parent");
    std::fs::create_dir_all(&staging_parent).expect("create staging parent");

    let partial_aria2 = fixture.bin_dir.join("partial-aria2.sh");
    write_executable_script(
        &partial_aria2,
        &format!(
            r#"#!/bin/sh
DEST=""
while [ $# -gt 0 ]; do
  case "$1" in
    -d) DEST="$2"; shift 2 ;;
    *) shift ;;
  esac
done
mkdir -p "$DEST"
printf 'verified-shared' > "$DEST/{SHARED_SHA1}"
printf 'truncated-ja-jp' > "$DEST/{JA_JP_SHA1}"
printf 'in-progress' > "$DEST/{JA_JP_SHA1}.aria2"
echo "transient CDN timeout" >&2
exit 3
"#
        ),
    );

    let storage = QemuImgStorage::new();
    let target_uups = fixture.temporary_directory.path().join("target-uups");
    let mut progress = Vec::new();
    let error = fixture
        .package_fetcher(&storage)
        .with_aria2c_binary(&partial_aria2)
        .with_staging_parent_dir(&staging_parent)
        .materialize_packages(&fixture.iso_tag, &target_uups, &mut progress)
        .expect_err("partial aria2 failure must abort");

    assert!(matches!(
        error,
        UupPackageFetchError::Aria2DownloadFailed {
            exit_code: Some(3),
            ref stderr,
        } if stderr.contains("transient CDN timeout")
    ));

    let sha1_dir = fixture.cache_dir.join("sha1");
    let promoted_shared_path = sha1_dir.join(SHARED_SHA1);
    assert_eq!(
        std::fs::read(&promoted_shared_path).expect("completed blob preserved"),
        b"verified-shared"
    );
    assert_eq!(
        std::fs::metadata(&promoted_shared_path)
            .expect("promoted blob metadata")
            .permissions()
            .mode()
            & 0o777,
        0o444,
        "promoted SHA-1 cache blobs must be marked read-only"
    );
    assert!(!sha1_dir.join(JA_JP_SHA1).exists());
    assert!(!sha1_dir.join(format!("{JA_JP_SHA1}.aria2")).exists());

    // Staging parent cleaned up completely
    let leftover_staging: Vec<PathBuf> = std::fs::read_dir(&staging_parent)
        .expect("read staging parent")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert!(leftover_staging.is_empty());
}

#[test]
fn test_base_iso_builder_skips_all_work_when_iso_already_exists() {
    let fixture = Stage1TestFixture::new();
    let expected_iso = fixture.expected_iso_path();
    std::fs::write(&expected_iso, b"EXISTING_ISO_CONTENT").expect("write existing iso");

    let storage = QemuImgStorage::new();
    let builder = BaseIsoBuilder::new(&storage)
        .with_package_fetcher(
            UupPackageFetcher::new(&storage)
                .with_curl_binary(fixture.bin_dir.join("nonexistent-curl"))
                .with_aria2c_binary(fixture.bin_dir.join("nonexistent-aria2c"))
                .with_cache_dir(&fixture.cache_dir),
        )
        .with_converter_binary(fixture.bin_dir.join("nonexistent-converter"))
        .with_qemu_binary(fixture.bin_dir.join("nonexistent-qemu"));

    let outcome = builder
        .ensure_iso(&fixture.storage_config, &fixture.iso_tag)
        .expect("existing ISO must short-circuit before UUP fetch or QEMU");

    assert_eq!(
        outcome,
        BaseIsoBuildOutcome::AlreadyExists {
            iso_path: expected_iso.clone(),
        }
    );
    assert_eq!(
        std::fs::read(&expected_iso).expect("read existing iso"),
        b"EXISTING_ISO_CONTENT"
    );
}

#[test]
fn test_base_iso_builder_without_updates_skips_winpe_and_promotes_verified_iso() {
    let fixture = Stage1TestFixture::new();
    let scratch_parent = fixture.temporary_directory.path().join("iso-scratch");
    std::fs::create_dir_all(&scratch_parent).expect("create iso scratch");

    let storage = QemuImgStorage::new();
    let builder = fixture
        .base_iso_builder(&storage)
        .with_qemu_binary(fixture.bin_dir.join("must-not-run-winpe-qemu"))
        .with_sevenzip_binary(fixture.bin_dir.join("must-not-run-7z"))
        .with_scratch_parent_dir(&scratch_parent);

    let mut progress_sink = Vec::new();
    let outcome = builder
        .ensure_iso_with_progress_sink(
            &fixture.storage_config,
            &fixture.iso_tag,
            &mut progress_sink,
        )
        .expect("no-updates ISO build succeeds without invoking WinPE QEMU");

    let expected_iso = fixture.expected_iso_path();
    assert_eq!(
        outcome,
        BaseIsoBuildOutcome::Built {
            iso_path: expected_iso.clone(),
        }
    );

    let progress_text = String::from_utf8(progress_sink).expect("utf8 progress");
    assert!(progress_text.contains("[uup] [#123456 500MiB/500MiB(100%) DL:25MiB]\n"));
    assert!(progress_text.contains("[uup] Creating ISO structure...\n"));
    assert!(!progress_text.contains('\x1b'));

    let iso_bytes = std::fs::read(&expected_iso).expect("read promoted iso");
    let iso_text = String::from_utf8_lossy(&iso_bytes);
    assert!(iso_text.contains("CD001"));
    assert!(iso_text.contains("FILE=Shared-Base-Package.esd"));
    assert!(iso_text.contains("FILE=Professional_ja-jp.esd"));
    assert!(!iso_text.contains("HAS_UUP_UPDATES_DIR"));

    // Scratch parent completely cleaned; cache holds ONLY sha1/ blobs
    let leftover_scratch: Vec<PathBuf> = std::fs::read_dir(&scratch_parent)
        .expect("read scratch parent")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert!(leftover_scratch.is_empty());

    let cache_top_entries: Vec<PathBuf> = std::fs::read_dir(&fixture.cache_dir)
        .expect("read cache_dir")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert_eq!(cache_top_entries, vec![fixture.cache_dir.join("sha1")]);
}

#[test]
fn test_base_iso_builder_with_updates_runs_setup_du_and_winpe_slipstream_with_clean_final_iso() {
    let fixture = Stage1TestFixture::new();
    let scratch_parent = fixture.temporary_directory.path().join("iso-scratch");
    std::fs::create_dir_all(&scratch_parent).expect("create iso scratch");

    let updates_curl = fixture.bin_dir.join("updates-curl.sh");
    write_executable_script(
        &updates_curl,
        &format!(
            r#"#!/bin/sh
OUT=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) OUT="$2"; shift 2 ;;
    *) shift ;;
  esac
done
cat <<'EOF' > "$OUT"
https://example.invalid/shared.esd
  out=Shared-Base-Package.esd
  checksum=sha-1={SHARED_SHA1}

https://example.invalid/lcu.msu
  out=Windows11.0-KB5143899-x64.msu
  checksum=sha-1={LCU_SHA1}

https://example.invalid/ekb.cab
  out=Windows11.0-KB5121794-x64.cab
  checksum=sha-1={EKB_SHA1}

https://example.invalid/setupdu.cab
  out=Windows11.0-KB5135609-SetupDU-x64.cab
  checksum=sha-1={SETUP_DU_SHA1}
EOF
exit 0
"#
        ),
    );

    let storage = QemuImgStorage::new();
    let fetcher = fixture
        .package_fetcher(&storage)
        .with_curl_binary(&updates_curl);
    let builder = fixture
        .base_iso_builder(&storage)
        .with_package_fetcher(fetcher)
        .with_scratch_parent_dir(&scratch_parent);

    let mut progress_sink = Vec::new();
    let outcome = builder
        .ensure_iso_with_progress_sink(
            &fixture.storage_config,
            &fixture.iso_tag,
            &mut progress_sink,
        )
        .expect("updates ISO build succeeds through WinPE slipstream");

    let expected_iso = fixture.expected_iso_path();
    assert_eq!(
        outcome,
        BaseIsoBuildOutcome::Built {
            iso_path: expected_iso.clone(),
        }
    );

    let progress_text = String::from_utf8(progress_sink).expect("utf8 progress");
    assert!(progress_text.contains("[uup-dism] ==> [1/6] Applying base install.wim\n"));
    assert!(progress_text.contains("[uup-dism] ==> [5/6] DisplayVersion REG_SZ 26H2\n"));

    let iso_bytes = std::fs::read(&expected_iso).expect("read promoted iso");
    let iso_text = String::from_utf8_lossy(&iso_bytes);
    assert!(iso_text.contains("CD001"));
    assert!(iso_text.contains("SLIPSTREAMED_26H2_INSTALL_WIM"));
    assert!(iso_text.contains("RECOMPRESSED_LZX"));
    assert!(iso_text.contains("SETUP_DU_APPLIED"));
    assert!(iso_text.contains("BOOT_WIM_SETUP_DU_APPLIED"));
    assert!(
        !iso_text.contains("HAS_UUP_UPDATES_DIR"),
        "Final standalone ISO must not carry raw /uup-updates directory"
    );

    let leftover_scratch: Vec<PathBuf> = std::fs::read_dir(&scratch_parent)
        .expect("read scratch parent")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert!(leftover_scratch.is_empty());
}

#[test]
fn test_base_iso_builder_aborts_cleanly_when_winpe_sentinel_is_missing() {
    let fixture = Stage1TestFixture::new();
    let updates_curl = fixture.bin_dir.join("updates-curl.sh");
    write_executable_script(
        &updates_curl,
        &format!(
            r#"#!/bin/sh
OUT=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) OUT="$2"; shift 2 ;;
    *) shift ;;
  esac
done
cat <<'EOF' > "$OUT"
https://example.invalid/lcu.msu
  out=Windows11.0-KB5143899-x64.msu
  checksum=sha-1={LCU_SHA1}
EOF
exit 0
"#
        ),
    );

    let missing_sentinel_7z = fixture.bin_dir.join("missing-sentinel-7z.sh");
    write_executable_script(
        &missing_sentinel_7z,
        "#!/bin/sh\n# succeeds without writing slipstream.ok\nexit 0\n",
    );

    let storage = QemuImgStorage::new();
    let fetcher = fixture
        .package_fetcher(&storage)
        .with_curl_binary(&updates_curl);
    let builder = fixture
        .base_iso_builder(&storage)
        .with_package_fetcher(fetcher)
        .with_sevenzip_binary(&missing_sentinel_7z);

    let error = builder
        .ensure_iso(&fixture.storage_config, &fixture.iso_tag)
        .expect_err("missing slipstream.ok sentinel must fail");

    assert!(matches!(
        error,
        BaseIsoBuildError::WinPeSlipstreamFailed { .. }
    ));
    let depot_entries: Vec<PathBuf> = std::fs::read_dir(&fixture.storage_config.depot_iso_dir)
        .expect("read depot iso dir")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert!(depot_entries.is_empty());
}

#[test]
fn test_base_iso_builder_rejects_corrupt_non_iso_file_and_leaves_depot_clean() {
    let fixture = Stage1TestFixture::new();
    let corrupt_mkisofs = fixture.bin_dir.join("corrupt-mkisofs.sh");
    write_executable_script(
        &corrupt_mkisofs,
        r#"#!/bin/sh
OUT=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) OUT="$2"; shift 2 ;;
    *) shift ;;
  esac
done
printf 'not-a-valid-iso-file' > "$OUT"
exit 0
"#,
    );

    let storage = QemuImgStorage::new();
    let builder = fixture
        .base_iso_builder(&storage)
        .with_mkisofs_binary(&corrupt_mkisofs);

    let error = builder
        .ensure_iso(&fixture.storage_config, &fixture.iso_tag)
        .expect_err("corrupt ISO without CD001 signature must be rejected");

    assert!(matches!(error, BaseIsoBuildError::InvalidIsoArchive { .. }));
    let depot_entries: Vec<PathBuf> = std::fs::read_dir(&fixture.storage_config.depot_iso_dir)
        .expect("read depot iso dir")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert!(depot_entries.is_empty());
}

#[test]
fn test_image_builder_with_base_iso_builder_builds_missing_iso_and_golden_master() {
    let fixture = Stage1TestFixture::new();
    let base = fixture.temporary_directory.path();
    let scratch_dir = base.join("stage2-build-scratch");
    let oemdrv_path = base.join("oemdrv-jp.iso");
    std::fs::create_dir_all(&scratch_dir).expect("create stage 2 scratch");
    std::fs::write(&oemdrv_path, b"OEMDRV_JP").expect("write oemdrv");

    let swtpm_script = fixture.bin_dir.join("fake-swtpm.sh");
    let stage2_qemu_script = fixture.bin_dir.join("fake-stage2-qemu.sh");
    write_executable_script(&swtpm_script, FAKE_SWTPM_SCRIPT);
    write_executable_script(
        &stage2_qemu_script,
        "#!/bin/sh\nprintf 'ONEHOST_BUILD_SUCCESS\\n'\nexit 0\n",
    );

    let flavors = HashMap::from([(
        "looking-glass-jp".to_string(),
        FlavorConfiguration::new_simple(oemdrv_path),
    )]);
    let manifest = OnehostManifest::new(
        "1.0",
        fixture.storage_config.clone(),
        vec![fixture.iso_tag.clone()],
        flavors,
        HashMap::new(),
    )
    .expect("valid manifest");

    let storage = QemuImgStorage::new();
    let builder = ImageBuilder::new(&storage)
        .with_swtpm_binary(&swtpm_script)
        .with_qemu_binary(&stage2_qemu_script)
        .with_base_iso_builder(fixture.base_iso_builder(&storage));

    let options = ImageBuildOptions {
        scratch_dir: Some(scratch_dir),
        ..Default::default()
    };

    let outcome = builder
        .build_image(&manifest, &fixture.image_tag, &options)
        .expect("stage 2 builder should build missing ISO via stage 1 and produce golden master");

    assert!(fixture.expected_iso_path().exists());
    assert!(matches!(outcome, ImageBuildOutcome::Built { .. }));
}

#[test]
fn test_uup_package_fetcher_propagates_injected_xdg_resolution_error() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let storage = QemuImgStorage::new();
    let invalid_xdg = XdgBaseDirectories::from_environment_lookup(|key| match key {
        "XDG_CACHE_HOME" => Some("relative/cache/path".to_string()),
        _ => None,
    });

    let fetcher = UupPackageFetcher::new(&storage).with_xdg_directories(&invalid_xdg);
    let iso_tag = "ce863cb6-6967-4632-a567-eb965a6f2ea3/pro/en-us/r1"
        .parse()
        .expect("valid iso tag");
    let mut progress = Vec::new();
    let error = fetcher
        .materialize_packages(&iso_tag, &temp.path().join("uups"), &mut progress)
        .expect_err("relative XDG_CACHE_HOME must fail instead of falling back to process env");

    assert!(matches!(
        error,
        UupPackageFetchError::CacheDirectoryResolutionError(
            XdgDirectoryResolutionError::RelativePathNotAllowed {
                ref variable_name, ..
            }
        ) if variable_name == "XDG_CACHE_HOME"
    ));
}
