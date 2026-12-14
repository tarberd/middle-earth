use std::collections::HashMap;
use std::path::{Path, PathBuf};

use onehost::config::model::{
    FlavorConfiguration, OnehostManifest, StorageDirectoriesConfiguration,
};
use onehost::image::builder::{ImageBuildOptions, ImageBuildOutcome, ImageBuilder};
use onehost::image::tag::ImageTagSpecification;
use onehost::image::uup::{UupFetchError, UupFetchOutcome, UupIsoFetcher, build_uup_download_url};
use onehost::storage::QemuImgStorage;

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
    bin_dir: PathBuf,
    image_tag: ImageTagSpecification,
    curl_script: PathBuf,
    unzip_script: PathBuf,
}

impl UupFetcherFixture {
    fn new() -> Self {
        let temporary_directory = tempfile::tempdir().expect("create tempdir");
        let base = temporary_directory.path();
        let depot_iso_dir = base.join("depot-iso");
        let bin_dir = base.join("bin");
        std::fs::create_dir_all(&depot_iso_dir).expect("create depot iso dir");
        std::fs::create_dir_all(&bin_dir).expect("create bin dir");

        let image_tag: ImageTagSpecification =
            "ba6eafb7-6fd3-4fb9-8462-3d86b81835b3/professional/ja-jp/looking-glass-jp"
                .parse()
                .expect("valid image tag");

        // Stub toolchain binaries orchestrated by uup_download_linux.sh
        write_executable_script(
            &bin_dir.join("aria2c"),
            "#!/bin/sh\necho \"aria2c downloaded packages\" > uup-packages.dat\nexit 0\n",
        );
        write_executable_script(
            &bin_dir.join("cabextract"),
            "#!/bin/sh\necho \"cabextract unpacked\" > cab-extracted.dat\nexit 0\n",
        );
        write_executable_script(
            &bin_dir.join("wimlib-imagex"),
            "#!/bin/sh\necho \"wimlib built install.wim\" > install.wim\nexit 0\n",
        );

        let curl_script = bin_dir.join("fake-curl.sh");
        write_executable_script(
            &curl_script,
            r#"#!/bin/sh
OUT=""
METHOD="GET"
DATA=""
URL=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) OUT="$2"; shift 2 ;;
    -X) METHOD="$2"; shift 2 ;;
    -d) DATA="$2"; shift 2 ;;
    -*) shift ;;
    *) URL="$1"; shift ;;
  esac
done
if [ "$METHOD" != "POST" ]; then
  echo "Expected HTTP POST for uupdump get.php, got $METHOD" >&2
  exit 1
fi
printf '%s %s %s\n' "$METHOD" "$URL" "$DATA" > "$OUT"
exit 0
"#,
        );

        let unzip_script = bin_dir.join("fake-unzip.sh");
        write_executable_script(
            &unzip_script,
            r#"#!/bin/sh
DEST=""
while [ $# -gt 0 ]; do
  case "$1" in
    -d) DEST="$2"; shift 2 ;;
    *) shift ;;
  esac
done
cat <<'EOF' > "$DEST/uup_download_linux.sh"
#!/bin/sh
set -e
aria2c -x16 -s16
cabextract package.cab
wimlib-imagex capture
dd if=/dev/zero of=26300.9457_PRO_JA-JP.ISO bs=1 count=32769 2>/dev/null
printf 'CD001' >> 26300.9457_PRO_JA-JP.ISO
cat uup-packages.dat cab-extracted.dat install.wim >> 26300.9457_PRO_JA-JP.ISO
EOF
chmod +x "$DEST/uup_download_linux.sh"
exit 0
"#,
        );

        Self {
            temporary_directory,
            depot_iso_dir,
            bin_dir,
            image_tag,
            curl_script,
            unzip_script,
        }
    }

    fn expected_iso_path(&self) -> PathBuf {
        self.depot_iso_dir
            .join("ba6eafb7-6fd3-4fb9-8462-3d86b81835b3-professional-ja-jp.iso")
    }

    fn fetcher<'a>(&self, storage: &'a QemuImgStorage) -> UupIsoFetcher<'a> {
        UupIsoFetcher::new(storage)
            .with_curl_binary(&self.curl_script)
            .with_unzip_binary(&self.unzip_script)
            .with_toolchain_bin_dir(&self.bin_dir)
    }
}

#[test]
fn test_build_uup_download_url_formats_canonical_release_tuple() {
    let tag: ImageTagSpecification =
        "ba6eafb7-6fd3-4fb9-8462-3d86b81835b3/professional/ja-jp/looking-glass-jp"
            .parse()
            .expect("valid tag");
    assert_eq!(
        build_uup_download_url(&tag),
        "https://uupdump.net/get.php?id=ba6eafb7-6fd3-4fb9-8462-3d86b81835b3&pack=ja-jp&edition=professional"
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
        .with_unzip_binary(fixture.bin_dir.join("nonexistent-unzip"));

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
fn test_uup_fetcher_downloads_converts_and_atomically_promotes_missing_iso() {
    let fixture = UupFetcherFixture::new();
    let scratch_parent = fixture.temporary_directory.path().join("scratch-parent");
    std::fs::create_dir_all(&scratch_parent).expect("create scratch parent");

    let storage = QemuImgStorage::new();
    let fetcher = fixture
        .fetcher(&storage)
        .with_scratch_parent_dir(&scratch_parent);

    let outcome = fetcher
        .ensure_iso(&fixture.depot_iso_dir, &fixture.image_tag)
        .expect("uup fetch succeeds");

    let expected_iso = fixture.expected_iso_path();
    assert_eq!(
        outcome,
        UupFetchOutcome::Fetched {
            iso_path: expected_iso.clone(),
        }
    );
    assert!(expected_iso.exists());

    let iso_bytes = std::fs::read(&expected_iso).expect("read promoted iso");
    let iso_text = String::from_utf8_lossy(&iso_bytes);
    assert!(iso_text.contains("CD001"));
    assert!(iso_text.contains("aria2c downloaded packages"));
    assert!(iso_text.contains("cabextract unpacked"));
    assert!(iso_text.contains("wimlib built install.wim"));

    // Only final ISO remains in depot_iso_dir (no .tmp staging files)
    let depot_entries: Vec<PathBuf> = std::fs::read_dir(&fixture.depot_iso_dir)
        .expect("read depot iso dir")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert_eq!(depot_entries, vec![expected_iso]);

    // Isolated scratch directory cleaned up completely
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
fn test_uup_fetcher_download_failure_cleans_up_scratch_and_leaves_depot_clean() {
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
            UupFetchError::DownloadFailed {
                exit_code: Some(22),
                ref stderr,
                ..
            } if stderr.contains("HTTP 503")
        ),
        "expected DownloadFailed with exit 22 and 'HTTP 503', got: {error:?}"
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
fn test_uup_fetcher_conversion_failure_cleans_up_scratch_and_leaves_depot_clean() {
    let fixture = UupFetcherFixture::new();
    let scratch_parent = fixture.temporary_directory.path().join("scratch-parent");
    std::fs::create_dir_all(&scratch_parent).expect("create scratch parent");

    write_executable_script(
        &fixture.bin_dir.join("wimlib-imagex"),
        "#!/bin/sh\necho 'wimlib checksum mismatch' >&2\nexit 1\n",
    );

    let storage = QemuImgStorage::new();
    let fetcher = fixture
        .fetcher(&storage)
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
        } if stderr.contains("wimlib checksum mismatch")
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
    write_executable_script(&swtpm_script, "#!/bin/sh\nexec sleep 60\n");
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
    let corrupt_unzip = fixture.bin_dir.join("corrupt-unzip.sh");
    write_executable_script(
        &corrupt_unzip,
        r#"#!/bin/sh
DEST=""
while [ $# -gt 0 ]; do
  case "$1" in
    -d) DEST="$2"; shift 2 ;;
    *) shift ;;
  esac
done
cat <<'EOF' > "$DEST/uup_download_linux.sh"
#!/bin/sh
printf 'not-a-valid-iso-file' > broken.iso
EOF
chmod +x "$DEST/uup_download_linux.sh"
exit 0
"#,
    );

    let storage = QemuImgStorage::new();
    let fetcher = fixture
        .fetcher(&storage)
        .with_unzip_binary(&corrupt_unzip);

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
