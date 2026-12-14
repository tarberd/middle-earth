use std::collections::HashMap;
use std::path::{Path, PathBuf};

use onehost::config::model::{
    FlavorConfiguration, OnehostManifest, StorageDirectoriesConfiguration,
};
use onehost::image::builder::{ImageBuildOptions, ImageBuildOutcome, ImageBuilder};
use onehost::image::tag::ImageTagSpecification;
use onehost::image::uup::{
    UupFetchError, UupFetchOutcome, UupIsoFetcher, build_uup_aria2_script_url,
    detect_uupdump_error, parse_aria2_manifest_entries, rewrite_aria2_block_output_filename,
};
use onehost::storage::QemuImgStorage;

const SHARED_SHA1: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const JA_JP_SHA1: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const EN_US_SHA1: &str = "cccccccccccccccccccccccccccccccccccccccc";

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

struct UupFetcherFixture {
    temporary_directory: tempfile::TempDir,
    depot_iso_dir: PathBuf,
    cache_dir: PathBuf,
    bin_dir: PathBuf,
    image_tag: ImageTagSpecification,
    curl_script: PathBuf,
    aria2c_script: PathBuf,
    converter_script: PathBuf,
}

impl UupFetcherFixture {
    fn new() -> Self {
        let temporary_directory = tempfile::tempdir().expect("create tempdir");
        let base = temporary_directory.path();
        let depot_iso_dir = base.join("depot-iso");
        let cache_dir = base.join("xdg-uup-cache");
        let bin_dir = base.join("bin");
        std::fs::create_dir_all(&depot_iso_dir).expect("create depot iso dir");
        std::fs::create_dir_all(&cache_dir).expect("create cache dir");
        std::fs::create_dir_all(&bin_dir).expect("create bin dir");

        let image_tag: ImageTagSpecification =
            "ba6eafb7-6fd3-4fb9-8462-3d86b81835b3/professional/ja-jp/looking-glass-jp"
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
printf '\033[1;94mCreating ISO structure...\033[0m\n'
printf 'Creating ISO image...\n'
dd if=/dev/zero of=26300.9457_PRO_JA-JP.ISO bs=1 count=32769 2>/dev/null
printf 'CD001' >> 26300.9457_PRO_JA-JP.ISO
for f in "$UUP_DIR"/*; do
  printf 'FILE=%s\n' "$(basename "$f")" >> 26300.9457_PRO_JA-JP.ISO
  cat "$f" >> 26300.9457_PRO_JA-JP.ISO
done
printf '\033[1;92mDone.\033[0m\n'
"#,
        );

        Self {
            temporary_directory,
            depot_iso_dir,
            cache_dir,
            bin_dir,
            image_tag,
            curl_script,
            aria2c_script,
            converter_script,
        }
    }

    fn expected_iso_path(&self) -> PathBuf {
        self.depot_iso_dir
            .join("ba6eafb7-6fd3-4fb9-8462-3d86b81835b3-professional-ja-jp.iso")
    }

    fn fetcher<'a>(&self, storage: &'a QemuImgStorage) -> UupIsoFetcher<'a> {
        UupIsoFetcher::new(storage)
            .with_curl_binary(&self.curl_script)
            .with_aria2c_binary(&self.aria2c_script)
            .with_converter_binary(&self.converter_script)
            .with_cache_dir(&self.cache_dir)
    }
}

#[test]
fn test_build_uup_aria2_script_url_formats_canonical_release_tuple() {
    let tag: ImageTagSpecification =
        "ba6eafb7-6fd3-4fb9-8462-3d86b81835b3/professional/ja-jp/looking-glass-jp"
            .parse()
            .expect("valid tag");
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
        UupFetchError::InvalidAria2OutputFilename { .. }
    ));
}

#[test]
fn test_rewrite_aria2_block_output_filename_replaces_only_out_directive() {
    let block = format!(
        "http://example.invalid/pkg\n  out=Original.msu\n  checksum=sha-1={SHARED_SHA1}"
    );
    let rewritten = rewrite_aria2_block_output_filename(&block, SHARED_SHA1);
    assert_eq!(
        rewritten,
        format!("http://example.invalid/pkg\n  out={SHARED_SHA1}\n  checksum=sha-1={SHARED_SHA1}")
    );
}

#[test]
fn test_uup_fetcher_skips_download_when_iso_already_exists() {
    let fixture = UupFetcherFixture::new();
    let expected_iso = fixture.expected_iso_path();
    std::fs::write(&expected_iso, b"EXISTING_ISO_CONTENT").expect("write existing iso");

    let storage = QemuImgStorage::new();
    let fetcher = UupIsoFetcher::new(&storage)
        .with_curl_binary(fixture.bin_dir.join("nonexistent-curl"))
        .with_aria2c_binary(fixture.bin_dir.join("nonexistent-aria2c"))
        .with_converter_binary(fixture.bin_dir.join("nonexistent-converter"))
        .with_cache_dir(&fixture.cache_dir);

    let outcome = fetcher
        .ensure_iso(&fixture.depot_iso_dir, &fixture.image_tag)
        .expect("already exists succeeds without calling curl");

    assert_eq!(
        outcome,
        UupFetchOutcome::AlreadyExists {
            iso_path: expected_iso.clone(),
        }
    );
    assert_eq!(
        std::fs::read(&expected_iso).expect("read existing iso"),
        b"EXISTING_ISO_CONTENT"
    );
}

#[test]
fn test_uup_fetcher_downloads_caches_sha1_blobs_streams_progress_and_promotes_iso() {
    let fixture = UupFetcherFixture::new();
    let scratch_parent = fixture.temporary_directory.path().join("scratch-parent");
    std::fs::create_dir_all(&scratch_parent).expect("create scratch parent");

    let storage = QemuImgStorage::new();
    let fetcher = fixture
        .fetcher(&storage)
        .with_scratch_parent_dir(&scratch_parent);

    let mut progress_sink = Vec::new();
    let outcome = fetcher
        .ensure_iso_with_progress_sink(
            &fixture.depot_iso_dir,
            &fixture.image_tag,
            &mut progress_sink,
        )
        .expect("uup fetch succeeds");

    let expected_iso = fixture.expected_iso_path();
    assert_eq!(
        outcome,
        UupFetchOutcome::Fetched {
            iso_path: expected_iso.clone(),
        }
    );
    assert!(expected_iso.exists());

    // Live [uup] progress streamed with ANSI escape codes stripped
    let progress_text = String::from_utf8(progress_sink).expect("utf8 progress output");
    assert!(progress_text.contains("[uup] [#123456 500MiB/500MiB(100%) DL:25MiB]\n"));
    assert!(progress_text.contains("[uup] Creating ISO structure...\n"));
    assert!(progress_text.contains("[uup] Done.\n"));
    assert!(!progress_text.contains('\x1b'));

    // Converter received original filenames materialized from SHA-1 blobs
    let iso_bytes = std::fs::read(&expected_iso).expect("read promoted iso");
    let iso_text = String::from_utf8_lossy(&iso_bytes);
    assert!(iso_text.contains("CD001"));
    assert!(iso_text.contains("FILE=Shared-Base-Package.esd"));
    assert!(iso_text.contains("FILE=Professional_ja-jp.esd"));
    assert!(iso_text.contains(&format!("payload:{SHARED_SHA1}")));
    assert!(iso_text.contains(&format!("payload:{JA_JP_SHA1}")));

    // SHA-1 cache holds ONLY verified blobs (no staging/work subdirectories in cache_dir)
    let sha1_dir = fixture.cache_dir.join("sha1");
    assert!(sha1_dir.join(SHARED_SHA1).is_file());
    assert!(sha1_dir.join(JA_JP_SHA1).is_file());
    let cache_top_entries: Vec<PathBuf> = std::fs::read_dir(&fixture.cache_dir)
        .expect("read cache_dir")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert_eq!(cache_top_entries, vec![sha1_dir]);

    // Only final ISO remains in depot_iso_dir (no .tmp staging or cache files)
    let depot_entries: Vec<PathBuf> = std::fs::read_dir(&fixture.depot_iso_dir)
        .expect("read depot iso dir")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert_eq!(depot_entries, vec![expected_iso]);

    // Isolated /tmp scratch directory cleaned up completely
    let leftover_scratch: Vec<PathBuf> = std::fs::read_dir(&scratch_parent)
        .expect("read scratch parent")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert!(
        leftover_scratch.is_empty(),
        "scratch directory must be cleaned up, found: {leftover_scratch:?}"
    );
}

#[test]
fn test_uup_fetcher_full_sha1_cache_hit_skips_aria2c_completely() {
    let fixture = UupFetcherFixture::new();
    let sha1_dir = fixture.cache_dir.join("sha1");
    std::fs::create_dir_all(&sha1_dir).expect("create sha1 dir");
    std::fs::write(sha1_dir.join(SHARED_SHA1), b"CACHED_SHARED_BLOB").expect("seed shared");
    std::fs::write(sha1_dir.join(JA_JP_SHA1), b"CACHED_JA_JP_BLOB").expect("seed ja-jp");

    let storage = QemuImgStorage::new();
    let fetcher = fixture
        .fetcher(&storage)
        .with_aria2c_binary(fixture.bin_dir.join("must-not-run-aria2c"));

    let outcome = fetcher
        .ensure_iso(&fixture.depot_iso_dir, &fixture.image_tag)
        .expect("full SHA-1 cache hit must succeed without invoking aria2c");

    assert_eq!(
        outcome,
        UupFetchOutcome::Fetched {
            iso_path: fixture.expected_iso_path(),
        }
    );
    let iso_bytes = std::fs::read(fixture.expected_iso_path()).expect("read promoted iso");
    let iso_text = String::from_utf8_lossy(&iso_bytes);
    assert!(iso_text.contains("CACHED_SHARED_BLOB"));
    assert!(iso_text.contains("CACHED_JA_JP_BLOB"));
}

#[test]
fn test_uup_fetcher_reuses_shared_sha1_blobs_across_releases_and_isolates_uups_dir() {
    let fixture = UupFetcherFixture::new();
    let storage = QemuImgStorage::new();

    // 1. Seed cache by fetching release A (ja-jp)
    fixture
        .fetcher(&storage)
        .ensure_iso(&fixture.depot_iso_dir, &fixture.image_tag)
        .expect("first release fetch succeeds");

    // 2. Fetch a DIFFERENT uup_id release B (en-us) sharing SHARED_SHA1, plus a same-named file with a DIFFERENT sha1
    let release_b_tag: ImageTagSpecification =
        "bab760b5-2105-4bd9-ab02-ea89b4f03f2e/professional/en-us/looking-glass-en"
            .parse()
            .expect("valid release B tag");
    let release_b_curl = fixture.bin_dir.join("release-b-curl.sh");
    write_executable_script(
        &release_b_curl,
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

https://example.invalid/en-us.esd
  out=Professional_en-us.esd
  checksum=sha-1={EN_US_SHA1}
EOF
exit 0
"#
        ),
    );

    let aria2_log_path = fixture
        .temporary_directory
        .path()
        .join("release-b-aria2-requested.txt");
    let recording_aria2 = fixture.bin_dir.join("recording-aria2.sh");
    write_executable_script(
        &recording_aria2,
        &format!(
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
cp "$INPUT" "{}"
mkdir -p "$DEST"
grep '^  out=' "$INPUT" | sed 's/^  out=//' | while IFS= read -r NAME; do
  printf 'payload:%s\n' "$NAME" > "$DEST/$NAME"
done
exit 0
"#,
            aria2_log_path.display()
        ),
    );

    let outcome_b = fixture
        .fetcher(&storage)
        .with_curl_binary(&release_b_curl)
        .with_aria2c_binary(&recording_aria2)
        .ensure_iso(&fixture.depot_iso_dir, &release_b_tag)
        .expect("release B fetch succeeds");

    let expected_iso_b = fixture
        .depot_iso_dir
        .join("bab760b5-2105-4bd9-ab02-ea89b4f03f2e-professional-en-us.iso");
    assert_eq!(
        outcome_b,
        UupFetchOutcome::Fetched {
            iso_path: expected_iso_b.clone(),
        }
    );

    // aria2c MUST only request EN_US_SHA1 (SHARED_SHA1 reused from cache!)
    let requested_by_aria2 =
        std::fs::read_to_string(&aria2_log_path).expect("read aria2 request manifest");
    assert!(requested_by_aria2.contains(EN_US_SHA1));
    assert!(!requested_by_aria2.contains(SHARED_SHA1));

    // Release B ISO must contain ONLY release B's files (no ja-jp leakage from shared cache!)
    let iso_b_bytes = std::fs::read(&expected_iso_b).expect("read release B iso");
    let iso_b_text = String::from_utf8_lossy(&iso_b_bytes);
    assert!(iso_b_text.contains("FILE=Shared-Base-Package.esd"));
    assert!(iso_b_text.contains("FILE=Professional_en-us.esd"));
    assert!(!iso_b_text.contains("FILE=Professional_ja-jp.esd"));
}

#[test]
fn test_uup_fetcher_preserves_verified_blobs_on_partial_aria2_failure_and_ignores_partials() {
    let fixture = UupFetcherFixture::new();
    let scratch_parent = fixture.temporary_directory.path().join("scratch-parent");
    std::fs::create_dir_all(&scratch_parent).expect("create scratch parent");

    // Simulate aria2c completing SHARED_SHA1 cleanly, but failing mid-download on JA_JP_SHA1 (leaving .aria2 sidecar)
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
    let error = fixture
        .fetcher(&storage)
        .with_aria2c_binary(&partial_aria2)
        .with_scratch_parent_dir(&scratch_parent)
        .ensure_iso(&fixture.depot_iso_dir, &fixture.image_tag)
        .expect_err("partial aria2 failure must return Aria2DownloadFailed");

    assert!(matches!(
        error,
        UupFetchError::Aria2DownloadFailed {
            exit_code: Some(3),
            ref stderr,
        } if stderr.contains("transient CDN timeout")
    ));

    // Completed verified blob IS preserved in sha1/ cache; incomplete .aria2 blob is NOT
    let sha1_dir = fixture.cache_dir.join("sha1");
    assert_eq!(
        std::fs::read(sha1_dir.join(SHARED_SHA1)).expect("completed blob preserved"),
        b"verified-shared"
    );
    assert!(!sha1_dir.join(JA_JP_SHA1).exists());
    assert!(!sha1_dir.join(format!("{JA_JP_SHA1}.aria2")).exists());

    // Ephemeral /tmp scratch directory and depot_iso_dir are both completely clean
    let leftover_scratch: Vec<PathBuf> = std::fs::read_dir(&scratch_parent)
        .expect("read scratch parent")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert!(leftover_scratch.is_empty());

    let depot_entries: Vec<PathBuf> = std::fs::read_dir(&fixture.depot_iso_dir)
        .expect("read depot iso dir")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert!(depot_entries.is_empty());
}

#[test]
fn test_uup_fetcher_manifest_failure_cleans_up_scratch_and_leaves_depot_clean() {
    let fixture = UupFetcherFixture::new();
    let scratch_parent = fixture.temporary_directory.path().join("scratch-parent");
    std::fs::create_dir_all(&scratch_parent).expect("create scratch parent");

    let failing_curl = fixture.bin_dir.join("failing-curl.sh");
    write_executable_script(&failing_curl, "#!/bin/sh\necho 'HTTP 503' >&2\nexit 22\n");

    let storage = QemuImgStorage::new();
    let fetcher = fixture
        .fetcher(&storage)
        .with_curl_binary(&failing_curl)
        .with_scratch_parent_dir(&scratch_parent);

    let error = fetcher
        .ensure_iso(&fixture.depot_iso_dir, &fixture.image_tag)
        .expect_err("download failure must error");

    assert!(
        matches!(
            error,
            UupFetchError::ManifestFetchFailed {
                exit_code: Some(22),
                ref stderr,
                ..
            } if stderr.contains("HTTP 503")
        ),
        "expected ManifestFetchFailed with exit 22 and 'HTTP 503', got: {error:?}"
    );

    let depot_entries: Vec<PathBuf> = std::fs::read_dir(&fixture.depot_iso_dir)
        .expect("read depot iso dir")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert!(depot_entries.is_empty());

    let leftover_scratch: Vec<PathBuf> = std::fs::read_dir(&scratch_parent)
        .expect("read scratch parent")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert!(leftover_scratch.is_empty());
}

#[test]
fn test_uup_fetcher_upstream_error_directive_aborts_before_aria2c() {
    let fixture = UupFetcherFixture::new();
    let error_curl = fixture.bin_dir.join("upstream-error-curl.sh");
    write_executable_script(
        &error_curl,
        r#"#!/bin/sh
OUT=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) OUT="$2"; shift 2 ;;
    *) shift ;;
  esac
done
printf '#UUPDUMP_ERROR:EMPTY_FILELIST\n' > "$OUT"
exit 0
"#,
    );

    let storage = QemuImgStorage::new();
    let fetcher = fixture
        .fetcher(&storage)
        .with_curl_binary(&error_curl)
        .with_aria2c_binary(fixture.bin_dir.join("nonexistent-aria2c"));

    let error = fetcher
        .ensure_iso(&fixture.depot_iso_dir, &fixture.image_tag)
        .expect_err("upstream error must abort");

    assert!(matches!(
        error,
        UupFetchError::UpstreamUupError { ref reason, .. } if reason == "EMPTY_FILELIST"
    ));
}

#[test]
fn test_uup_fetcher_conversion_failure_captures_stdout_diagnostics_and_cleans_up() {
    let fixture = UupFetcherFixture::new();
    let scratch_parent = fixture.temporary_directory.path().join("scratch-parent");
    std::fs::create_dir_all(&scratch_parent).expect("create scratch parent");

    let failing_converter = fixture.bin_dir.join("failing-converter.sh");
    write_executable_script(
        &failing_converter,
        "#!/bin/sh\necho 'Failed to export install.wim'\nexit 1\n",
    );

    let storage = QemuImgStorage::new();
    let fetcher = fixture
        .fetcher(&storage)
        .with_converter_binary(&failing_converter)
        .with_scratch_parent_dir(&scratch_parent);

    let error = fetcher
        .ensure_iso(&fixture.depot_iso_dir, &fixture.image_tag)
        .expect_err("conversion failure must error");

    assert!(matches!(
        error,
        UupFetchError::ConversionFailed {
            exit_code: Some(1),
            ref stderr,
            ..
        } if stderr.contains("Failed to export install.wim")
    ));

    let depot_entries: Vec<PathBuf> = std::fs::read_dir(&fixture.depot_iso_dir)
        .expect("read depot iso dir")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert!(depot_entries.is_empty());

    let leftover_scratch: Vec<PathBuf> = std::fs::read_dir(&scratch_parent)
        .expect("read scratch parent")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert!(leftover_scratch.is_empty());
}

#[test]
fn test_image_builder_with_uup_fetcher_fetches_missing_iso_and_builds_master() {
    let fixture = UupFetcherFixture::new();
    let base = fixture.temporary_directory.path();

    let depot_store_dir = base.join("depot-store");
    let depot_backup_dir = base.join("depot-backup");
    let nvram_dir = base.join("nvram");
    let scratch_dir = base.join("build-scratch");
    let nvram_template = base.join("OVMF_VARS.fd");
    let ovmf_code = base.join("OVMF_CODE.fd");
    let oemdrv_path = base.join("oemdrv-jp.iso");

    std::fs::create_dir_all(&depot_store_dir).expect("create depot store");
    std::fs::create_dir_all(&depot_backup_dir).expect("create depot backup");
    std::fs::create_dir_all(&nvram_dir).expect("create nvram dir");
    std::fs::create_dir_all(&scratch_dir).expect("create build scratch");
    std::fs::write(&nvram_template, b"OVMF_VARS").expect("write nvram template");
    std::fs::write(&ovmf_code, b"OVMF_CODE").expect("write ovmf code");
    std::fs::write(&oemdrv_path, b"OEMDRV_JP").expect("write oemdrv");

    let swtpm_script = fixture.bin_dir.join("fake-swtpm.sh");
    let qemu_script = fixture.bin_dir.join("fake-qemu.sh");
    write_executable_script(&swtpm_script, FAKE_SWTPM_SCRIPT);
    write_executable_script(&qemu_script, "#!/bin/sh\nexit 0\n");

    let storage_config = StorageDirectoriesConfiguration::new(
        depot_store_dir,
        fixture.depot_iso_dir.clone(),
        depot_backup_dir,
        nvram_dir,
        nvram_template,
        ovmf_code,
    );
    let flavors = HashMap::from([(
        "looking-glass-jp".to_string(),
        FlavorConfiguration::new_simple(oemdrv_path),
    )]);
    let manifest = OnehostManifest::new("1.0", storage_config, flavors, HashMap::new())
        .expect("valid manifest");

    let storage = QemuImgStorage::new();
    let builder = ImageBuilder::new(&storage)
        .with_swtpm_binary(&swtpm_script)
        .with_qemu_binary(&qemu_script)
        .with_uup_fetcher(fixture.fetcher(&storage));

    let options = ImageBuildOptions {
        scratch_dir: Some(scratch_dir),
        ..Default::default()
    };

    let outcome = builder
        .build_image(&manifest, &fixture.image_tag, &options)
        .expect("builder should fetch missing ISO and build golden master");

    assert!(fixture.expected_iso_path().exists());
    assert!(matches!(outcome, ImageBuildOutcome::Built { .. }));
}

#[test]
fn test_uup_fetcher_rejects_corrupt_non_iso_file_and_leaves_depot_clean() {
    let fixture = UupFetcherFixture::new();
    let corrupt_converter = fixture.bin_dir.join("corrupt-converter.sh");
    write_executable_script(
        &corrupt_converter,
        "#!/bin/sh\nprintf 'not-a-valid-iso-file' > broken.iso\nexit 0\n",
    );

    let storage = QemuImgStorage::new();
    let fetcher = fixture
        .fetcher(&storage)
        .with_converter_binary(&corrupt_converter);

    let error = fetcher
        .ensure_iso(&fixture.depot_iso_dir, &fixture.image_tag)
        .expect_err("corrupt ISO without CD001 signature must be rejected");

    assert!(matches!(error, UupFetchError::InvalidIsoArchive { .. }));
    let depot_entries: Vec<PathBuf> = std::fs::read_dir(&fixture.depot_iso_dir)
        .expect("read depot iso dir")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert!(depot_entries.is_empty());
}
