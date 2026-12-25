use tempfile::tempdir;

use onehost::backup::archive::{BackupAbsent, BackupArchiveState, observe_backup_archive};
use onehost::backup::model::{BackupConsistencyLevel, BackupManifest};
use onehost::config::model::InstanceUuid;
use onehost::image::artifact::{
    BaseImageStoreState, IsoArtifactState, PoolBaseCacheState, ensure_pool_base_cached,
    observe_base_image_in_store, observe_iso_artifact, observe_pool_base_cache,
};
use onehost::storage::{QemuImgStorage, StorageError};

#[test]
fn test_observe_iso_artifact_absent_and_present() {
    let temp = tempdir().expect("create tempdir");
    let iso_path = temp.path().join("win11-r1.iso");

    assert!(matches!(
        observe_iso_artifact(&iso_path),
        IsoArtifactState::Absent(ref state) if state.iso_path == iso_path
    ));

    // Empty 0-byte file still counts as Absent
    std::fs::write(&iso_path, b"").expect("write empty iso");
    assert!(matches!(
        observe_iso_artifact(&iso_path),
        IsoArtifactState::Absent(_)
    ));

    // Non-empty file counts as Present
    std::fs::write(&iso_path, b"ISO_DATA").expect("write iso");
    assert!(matches!(
        observe_iso_artifact(&iso_path),
        IsoArtifactState::Present(ref state) if state.iso_path == iso_path
    ));
}

#[test]
fn test_base_image_store_and_pool_cache_typed_transition() {
    let temp = tempdir().expect("create tempdir");
    let store_path = temp.path().join("store").join("base-r1.qcow2");
    let pool_cache_path = temp.path().join("pool").join("base-r1.qcow2");
    let storage = QemuImgStorage::new();

    // 1. Both Absent
    assert!(matches!(
        observe_base_image_in_store(&storage, &store_path),
        BaseImageStoreState::Absent(_)
    ));
    assert!(matches!(
        observe_pool_base_cache(&storage, &pool_cache_path),
        PoolBaseCacheState::Absent(_)
    ));
    let missing_err = ensure_pool_base_cached(&storage, &store_path, &pool_cache_path)
        .expect_err("missing store base must fail");
    assert!(matches!(
        missing_err,
        StorageError::SourceFileNotFound { ref path } if path == &store_path
    ));

    // 2. BaseInStore + PoolBaseAbsent -> PoolBaseCached
    storage
        .create_empty_disk(&store_path, 20 * 1024 * 1024)
        .expect("create store base");

    let store_base = match observe_base_image_in_store(&storage, &store_path) {
        BaseImageStoreState::InStore(base) => base,
        BaseImageStoreState::Absent(_) => unreachable!("expected BaseInStore"),
    };
    let absent_pool = match observe_pool_base_cache(&storage, &pool_cache_path) {
        PoolBaseCacheState::Absent(absent) => absent,
        PoolBaseCacheState::Cached(_) => unreachable!("expected PoolBaseAbsent"),
    };

    let cached = store_base
        .cache_in_pool(&storage, absent_pool)
        .expect("(BaseInStore, PoolBaseAbsent) -> PoolBaseCached");
    assert_eq!(cached.pool_cache_path, pool_cache_path);
    assert!(matches!(
        observe_pool_base_cache(&storage, &pool_cache_path),
        PoolBaseCacheState::Cached(_)
    ));

    // 3. Idempotent ensure_pool_base_cached reuses cached entry
    let reused = ensure_pool_base_cached(&storage, &store_path, &pool_cache_path)
        .expect("reuse cached base");
    assert_eq!(reused.pool_cache_path, pool_cache_path);
}

#[test]
fn test_backup_archive_absent_to_committed_transition() {
    let temp = tempdir().expect("create tempdir");
    let backup_dir = temp.path().join("backup-2026");
    std::fs::create_dir_all(&backup_dir).expect("create backup dir");
    let storage = QemuImgStorage::new();

    // 1. Absent when manifest.json is missing
    let absent = match observe_backup_archive(&storage, &backup_dir).expect("observe absent") {
        BackupArchiveState::Absent(state) => state,
        BackupArchiveState::Committed(_) => unreachable!("expected BackupAbsent"),
    };
    assert_eq!(
        absent,
        BackupAbsent {
            backup_dir: backup_dir.clone()
        }
    );

    // 2. BackupAbsent -> BackupCommitted via commit_manifest
    let manifest = BackupManifest {
        instance_name: "gollum".to_string(),
        instance_uuid: InstanceUuid::parse("e5a7d620-8931-4bf6-98ec-7e44a30e8c45")
            .expect("valid uuid"),
        timestamp: "2026-12-25T12:00:00Z".to_string(),
        consistency_level: BackupConsistencyLevel::VssQuiesced,
        storage_pool: Some("onehost".to_string()),
        base_image_tag: None,
        golden_master_filename: Some("base-r1.qcow2".to_string()),
        golden_master_sha256: Some("abc123".to_string()),
        disks: Vec::new(),
        domain_xml_filename: "domain.xml".to_string(),
        nvram_filename: "nvram.fd".to_string(),
    };
    let committed = absent
        .commit_manifest(&storage, manifest.clone())
        .expect("commit manifest");
    assert_eq!(committed.manifest, manifest);

    // 3. Re-observing returns BackupCommitted
    match observe_backup_archive(&storage, &backup_dir).expect("observe committed") {
        BackupArchiveState::Committed(observed) => {
            assert_eq!(observed.backup_dir, backup_dir);
            assert_eq!(observed.manifest, manifest);
        }
        BackupArchiveState::Absent(_) => unreachable!("expected BackupCommitted"),
    }
}
