use std::fs::File;
use std::io::Write;
use std::process::Command;
use tempfile::tempdir;

use onehost::storage::{QemuImgStorage, StorageError};

fn create_real_qcow2_image(path: &std::path::Path, size_megabytes: u64) {
    let size_argument = format!("{size_megabytes}M");
    let output = Command::new("qemu-img")
        .args([
            "create",
            "-f",
            "qcow2",
            path.to_str().expect("valid utf8 path"),
            &size_argument,
        ])
        .output()
        .expect("qemu-img must be available in test environment");

    assert!(
        output.status.success(),
        "failed to create test qcow2 image: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn test_real_qemu_img_inspect_base_image() {
    let temporary_directory = tempdir().expect("temporary directory creation succeeds");
    let base_image_path = temporary_directory.path().join("golden_master.qcow2");

    create_real_qcow2_image(&base_image_path, 10);

    let storage = QemuImgStorage::new();
    let inspection_info = storage
        .inspect_image(&base_image_path)
        .expect("inspection of real qcow2 image must succeed");

    assert_eq!(inspection_info.format, "qcow2");
    assert_eq!(inspection_info.virtual_size_bytes, 10 * 1024 * 1024);
    assert_eq!(inspection_info.backing_file, None);

    let check_result = storage.check_image(&base_image_path);
    assert!(check_result.is_ok());
}

#[test]
fn test_real_qemu_img_create_overlay_and_inspect_backing_file() {
    let temporary_directory = tempdir().expect("temporary directory creation succeeds");
    let base_image_path = temporary_directory.path().join("base.qcow2");
    let overlay_disk_path = temporary_directory.path().join("instance_overlay.qcow2");

    create_real_qcow2_image(&base_image_path, 20);

    let storage = QemuImgStorage::new();
    storage
        .create_cow_overlay(&base_image_path, &overlay_disk_path)
        .expect("overlay creation via real qemu-img must succeed");

    let overlay_inspection = storage
        .inspect_image(&overlay_disk_path)
        .expect("inspection of overlay image must succeed");

    assert_eq!(overlay_inspection.format, "qcow2");
    assert_eq!(overlay_inspection.virtual_size_bytes, 20 * 1024 * 1024);
    assert_eq!(
        overlay_inspection.backing_file,
        Some(base_image_path.clone())
    );

    let check_result = storage.check_image(&overlay_disk_path);
    assert!(check_result.is_ok());
}

#[test]
fn test_real_qemu_img_copy_base_image_and_rebase_overlay() {
    let temporary_directory = tempdir().expect("temporary directory creation succeeds");
    let depot_directory = temporary_directory.path().join("depot");
    let pool_directory = temporary_directory.path().join("pool");
    std::fs::create_dir_all(&depot_directory).expect("create depot dir");
    std::fs::create_dir_all(&pool_directory).expect("create pool dir");

    let original_master_path = depot_directory.join("master.qcow2");
    let cached_base_path = pool_directory.join("cached_base.qcow2");
    let overlay_disk_path = pool_directory.join("instance.qcow2");

    create_real_qcow2_image(&original_master_path, 15);

    let storage = QemuImgStorage::new();

    // 1. Copy base image to local pool cache and verify 0444 read-only permissions
    storage
        .copy_base_image(&original_master_path, &cached_base_path)
        .expect("copying base image must succeed");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = std::fs::metadata(&cached_base_path).expect("read metadata");
        let permissions_mode = metadata.permissions().mode() & 0o777;
        assert_eq!(permissions_mode, 0o444);
    }

    // 2. Create overlay pointing to depot master
    storage
        .create_cow_overlay(&original_master_path, &overlay_disk_path)
        .expect("create overlay pointing to depot master");

    let initial_inspection = storage
        .inspect_image(&overlay_disk_path)
        .expect("inspect initial overlay");
    assert_eq!(
        initial_inspection.backing_file,
        Some(original_master_path.clone())
    );

    // 3. Unsafe rebase pointing to local pool cached base
    storage
        .rebase_overlay(&overlay_disk_path, &cached_base_path, true)
        .expect("metadata rebase must succeed");

    let rebased_inspection = storage
        .inspect_image(&overlay_disk_path)
        .expect("inspect rebased overlay");
    assert_eq!(
        rebased_inspection.backing_file,
        Some(cached_base_path.clone())
    );
}

#[test]
fn test_real_qemu_img_convert_thin_backup_compressed() {
    let temporary_directory = tempdir().expect("temporary directory creation succeeds");
    let base_image_path = temporary_directory.path().join("base.qcow2");
    let overlay_disk_path = temporary_directory.path().join("instance.qcow2");
    let backup_archive_path = temporary_directory.path().join("backup_disk.qcow2");

    create_real_qcow2_image(&base_image_path, 10);

    let storage = QemuImgStorage::new();
    storage
        .create_cow_overlay(&base_image_path, &overlay_disk_path)
        .expect("create overlay");

    // Convert thin backup with compression and backing file reference
    storage
        .convert_thin_backup(
            &overlay_disk_path,
            &backup_archive_path,
            Some(&base_image_path),
            true,
        )
        .expect("convert thin backup must succeed");

    let backup_inspection = storage
        .inspect_image(&backup_archive_path)
        .expect("inspect backup archive");

    assert_eq!(backup_inspection.format, "qcow2");
    assert_eq!(backup_inspection.virtual_size_bytes, 10 * 1024 * 1024);
    assert_eq!(backup_inspection.backing_file, Some(base_image_path));
}

#[test]
fn test_real_qemu_img_check_image_detects_corruption() {
    let temporary_directory = tempdir().expect("temporary directory creation succeeds");
    let corrupt_image_path = temporary_directory.path().join("corrupted.qcow2");

    create_real_qcow2_image(&corrupt_image_path, 10);

    // Corrupt the QCOW2 image by overwriting internal header bytes
    let mut file = File::options()
        .write(true)
        .open(&corrupt_image_path)
        .expect("open file for corruption");
    let corrupt_payload = [0xFFu8; 1024];
    file.write_all(&corrupt_payload)
        .expect("write corruption bytes");
    drop(file);

    let storage = QemuImgStorage::new();
    let check_result = storage.check_image(&corrupt_image_path);

    assert!(check_result.is_err());
    match check_result.expect_err("check_image must detect corruption") {
        StorageError::ImageCorruptionDetected { path, details } => {
            assert_eq!(path, corrupt_image_path);
            assert!(!details.is_empty());
        }
        other_error => unreachable!(
            "expected ImageCorruptionDetected, but got: {:?}",
            other_error
        ),
    }
}

#[test]
fn test_real_qemu_img_cross_pool_restore_when_source_pool_deleted() {
    let temp = tempdir().expect("create tempdir");
    let pool_a = temp.path().join("pool_a");
    let pool_b = temp.path().join("pool_b");
    let backup_dir = temp.path().join("backup");
    std::fs::create_dir_all(&pool_a).expect("create pool_a");
    std::fs::create_dir_all(&pool_b).expect("create pool_b");
    std::fs::create_dir_all(&backup_dir).expect("create backup");

    let base_a = pool_a.join("base-r1.qcow2");
    let overlay_a = pool_a.join("gollum.qcow2");
    let archive_path = backup_dir.join("vda.qcow2");
    let base_b = pool_b.join("base-r1.qcow2");
    let overlay_b = pool_b.join("gollum.qcow2");

    create_real_qcow2_image(&base_a, 10);
    let storage = QemuImgStorage::new();
    storage
        .copy_base_image(&base_a, &base_b)
        .expect("copy base to pool_b");
    storage
        .create_cow_overlay(&base_a, &overlay_a)
        .expect("create overlay in pool_a");
    storage
        .convert_thin_backup(&overlay_a, &archive_path, Some(&base_a), true)
        .expect("create compressed thin backup");

    // Simulate catastrophic loss of original pool_a (archive header still references pool_a/base-r1.qcow2)
    std::fs::remove_dir_all(&pool_a).expect("delete pool_a");
    assert!(!base_a.exists());

    // Restore into pool_b must succeed without mutating the backup archive
    storage
        .restore_thin_backup(&archive_path, &overlay_b, Some(&base_b))
        .expect("cross-pool restore must override stale archive backing path");

    let restored_info = storage
        .inspect_image(&overlay_b)
        .expect("inspect restored overlay");
    assert_eq!(restored_info.format, "qcow2");
    assert_eq!(restored_info.backing_file, Some(base_b));
    assert!(storage.check_image(&overlay_b).is_ok());

    // Archive itself remains untouched
    let archive_info = storage
        .inspect_image(&archive_path)
        .expect("inspect original archive");
    assert_eq!(archive_info.backing_file, Some(base_a));
}

#[test]
fn test_real_qemu_img_atomic_restore_copy_and_nvram_preserve_existing_on_failure() {
    let temp = tempdir().expect("create tempdir");
    let storage = QemuImgStorage::new();

    // 1. Failed restore_thin_backup onto existing overlay preserves existing file untouched
    let existing_overlay = temp.path().join("existing.qcow2");
    create_real_qcow2_image(&existing_overlay, 10);
    let original_sha = storage
        .compute_file_sha256(&existing_overlay)
        .expect("hash original overlay");

    let corrupt_archive = temp.path().join("corrupt.qcow2");
    std::fs::write(&corrupt_archive, b"NOT_A_QCOW2_IMAGE").expect("write corrupt archive");
    let restore_err = storage
        .restore_thin_backup(&corrupt_archive, &existing_overlay, None)
        .expect_err("corrupt archive must fail restore");
    assert!(matches!(
        restore_err,
        StorageError::CommandExecutionFailed { .. }
    ));
    assert_eq!(
        storage
            .compute_file_sha256(&existing_overlay)
            .expect("rehash existing overlay"),
        original_sha,
        "failed restore must not overwrite or corrupt existing overlay"
    );

    // 2. Atomic copy_base_image can replace an existing 0444 read-only file cleanly
    let src_base = temp.path().join("src_base.qcow2");
    let dst_base = temp.path().join("dst_base.qcow2");
    create_real_qcow2_image(&src_base, 12);
    storage
        .copy_base_image(&src_base, &dst_base)
        .expect("first base copy");
    storage
        .copy_base_image(&src_base, &dst_base)
        .expect("atomic second base copy must succeed even when destination is 0444");

    // 3. Failed initialize_nvram preserves existing NVRAM untouched
    let existing_nvram = temp.path().join("vm_VARS.fd");
    std::fs::write(&existing_nvram, b"EXISTING_NVRAM").expect("write existing nvram");
    let missing_template = temp.path().join("missing_template.fd");
    assert!(
        storage
            .initialize_nvram(&missing_template, &existing_nvram)
            .is_err()
    );
    assert_eq!(
        std::fs::read(&existing_nvram).expect("read existing nvram"),
        b"EXISTING_NVRAM"
    );
}

#[test]
fn test_real_qemu_img_commit_snapshot_merges_delta_into_overlay() {
    let temp = tempdir().expect("create tempdir");
    let base_path = temp.path().join("base.qcow2");
    let overlay_path = temp.path().join("vm.qcow2");
    let snap_path = temp.path().join("vm.vda.snap");
    let storage = QemuImgStorage::new();

    create_real_qcow2_image(&base_path, 10);
    storage
        .create_cow_overlay(&base_path, &overlay_path)
        .expect("create overlay");
    storage
        .create_cow_overlay(&overlay_path, &snap_path)
        .expect("create dangling snap");

    storage
        .commit_snapshot(&snap_path)
        .expect("offline qemu-img commit must succeed");
    assert!(storage.check_image(&overlay_path).is_ok());
    let overlay_info = storage
        .inspect_image(&overlay_path)
        .expect("inspect overlay");
    assert_eq!(overlay_info.backing_file, Some(base_path));
}
