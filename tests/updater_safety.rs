use std::fs;

use serde_json::json;
use spatula::channel::{LiveRegion, ReleaseTrack, TftChannel};
use spatula::config::LauncherPaths;
use spatula::error::{FailureCode, LauncherError};
use spatula::operation::{CancellationToken, OperationProgress};
use spatula::updater::{
    Chunk, InstallationHealth, LocalInstallStatus, ManagedFile, TrustedTarget, Updater,
    inspect_local_install, inspect_local_install_for,
};
use tempfile::TempDir;

fn chunk(data: &[u8]) -> Chunk {
    let digest = blake3::hash(data);
    Chunk {
        id: u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap()),
        size: data.len() as u64,
    }
}

fn target(data: &[u8]) -> TrustedTarget {
    TrustedTarget {
        channel: spatula::channel::TftChannel::Pbe,
        version_set: "pbe-global".to_owned(),
        release_id: 0x10,
        release_version: "test-release".to_string(),
        manifest_sha256: "1".repeat(64),
        rman_version: [2, 1],
        locale: "en_US".to_string(),
        components: Vec::new(),
        files: vec![ManagedFile::new("TFT/content.bin", vec![chunk(data)])],
    }
}

fn state(target: &TrustedTarget) -> serde_json::Value {
    let file = &target.files[0];
    json!({
        "schema": 1,
        "product": "teamfighttactics",
        "patchline": "pbe",
        "release_id": format!("{:016X}", target.release_id),
        "release_version": target.release_version,
        "manifest_sha256": target.manifest_sha256,
        "rman_version": target.rman_version,
        "selectors": {"locale": target.locale, "components": target.components},
        "excluded_paths": ["Engine/Saved", "TFT/.sentry-native", "TFT/Saved"],
        "generation": "2".repeat(32),
        "managed_files": [{
            "path": file.path,
            "chunks": file.chunks.iter().map(|chunk| format!("{:016X}", chunk.id)).collect::<Vec<_>>(),
            "flags": [],
            "link": null
        }]
    })
}

fn live_state(target: &TrustedTarget) -> serde_json::Value {
    let file = &target.files[0];
    json!({
        "schema": 3,
        "product": "teamfighttactics",
        "patchline": "live",
        "version_set": target.version_set,
        "release_id": format!("{:016X}", target.release_id),
        "release_version": target.release_version,
        "manifest_sha256": target.manifest_sha256,
        "rman_version": target.rman_version,
        "selectors": {"locale": target.locale, "components": target.components},
        "excluded_paths": ["Engine/Saved", "TFT/.sentry-native", "TFT/Saved"],
        "generation": "2".repeat(32),
        "managed_files": [{
            "path": file.path,
            "chunks": file.chunks.iter().map(|chunk| format!("{:016X}", chunk.id)).collect::<Vec<_>>(),
            "chunk_sizes": file.chunks.iter().map(|chunk| chunk.size).collect::<Vec<_>>(),
            "flags": [],
            "link": null
        }]
    })
}

fn verifier(temporary: &TempDir, target: TrustedTarget) -> Updater {
    let root = temporary.path().join("managed");
    let cache = temporary.path().join("cache");
    let verification_cache = temporary.path().join("verification.sqlite3");
    Updater::new(
        LauncherPaths::new(root, cache, verification_cache).unwrap(),
        target,
    )
    .unwrap()
}

fn verify(updater: &Updater) -> Result<spatula::updater::HealthReport, LauncherError> {
    let token = CancellationToken::new();
    updater.verify(&token, &mut |_: OperationProgress| {})
}

fn inspect(updater: &Updater) -> Result<spatula::updater::HealthReport, LauncherError> {
    updater.inspect(&CancellationToken::new(), &mut |_| {})
}

#[test]
fn classifies_absent_foreign_and_interrupted_roots() {
    let temporary = TempDir::new().unwrap();
    let updater = verifier(&temporary, target(b"owned content"));
    assert_eq!(
        verify(&updater).unwrap().classification,
        InstallationHealth::Absent
    );

    let root = temporary.path().join("managed");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("foreign.bin"), b"foreign").unwrap();
    assert_eq!(
        verify(&updater).unwrap().classification,
        InstallationHealth::Foreign
    );

    fs::write(
        temporary
            .path()
            .join(".managed.tft-launcher-transaction.json"),
        b"{}",
    )
    .unwrap();
    assert_eq!(
        verify(&updater).unwrap().classification,
        InstallationHealth::Interrupted
    );
}

#[test]
fn local_inspection_reports_only_validated_ownership_metadata() {
    let temporary = TempDir::new().unwrap();
    let root = temporary.path().join("managed");
    assert_eq!(
        inspect_local_install(&root).unwrap().status,
        LocalInstallStatus::Absent
    );

    fs::create_dir(&root).unwrap();
    fs::write(root.join("foreign.bin"), b"foreign").unwrap();
    let foreign = inspect_local_install(&root).unwrap();
    assert_eq!(foreign.status, LocalInstallStatus::Foreign);
    assert_eq!(foreign.installed_release_version, None);

    let target = target(b"owned content");
    fs::write(
        root.join(".tft-launcher-state.json"),
        state(&target).to_string(),
    )
    .unwrap();
    let owned = inspect_local_install(&root).unwrap();
    assert_eq!(owned.status, LocalInstallStatus::Owned);
    assert_eq!(
        owned.installed_release_version.as_deref(),
        Some("test-release")
    );

    fs::write(
        temporary
            .path()
            .join(".managed.tft-launcher-transaction.json"),
        b"{}",
    )
    .unwrap();
    let interrupted = inspect_local_install(&root).unwrap();
    assert_eq!(interrupted.status, LocalInstallStatus::Interrupted);
    assert_eq!(
        interrupted.installed_release_version.as_deref(),
        Some("test-release")
    );
}

#[test]
fn verifies_chunks_and_reports_damage_missing_and_obsolete_files() {
    let temporary = TempDir::new().unwrap();
    let expected = b"owned content";
    let target = target(expected);
    let updater = verifier(&temporary, target.clone());
    let root = temporary.path().join("managed");
    fs::create_dir_all(root.join("TFT")).unwrap();
    fs::write(
        root.join(".tft-launcher-state.json"),
        state(&target).to_string(),
    )
    .unwrap();
    fs::write(root.join("TFT/content.bin"), expected).unwrap();

    assert_eq!(
        verify(&updater).unwrap().classification,
        InstallationHealth::Current
    );

    fs::write(root.join("TFT/content.bin"), b"broken content").unwrap();
    fs::write(root.join("obsolete.bin"), b"old").unwrap();
    let report = verify(&updater).unwrap();
    assert_eq!(report.classification, InstallationHealth::Damaged);
    assert_eq!(report.damaged, ["TFT/content.bin"]);
    assert_eq!(report.obsolete, ["obsolete.bin"]);

    fs::remove_file(root.join("TFT/content.bin")).unwrap();
    let report = verify(&updater).unwrap();
    assert_eq!(report.missing, ["TFT/content.bin"]);
}

#[test]
fn another_live_region_is_foreign_not_outdated() {
    let temporary = TempDir::new().unwrap();
    let data = b"region-bound";
    let mut installed = target(data);
    installed.channel = TftChannel::Live;
    installed.version_set = ReleaseTrack::live(LiveRegion::Br1).version_set();
    let mut requested = installed.clone();
    requested.version_set = ReleaseTrack::live(LiveRegion::Na1).version_set();
    requested.release_id += 1;

    let updater = verifier(&temporary, requested);
    let root = temporary.path().join("managed");
    fs::create_dir_all(root.join("TFT")).unwrap();
    fs::write(
        root.join(".tft-launcher-state.json"),
        live_state(&installed).to_string(),
    )
    .unwrap();
    fs::write(root.join("TFT/content.bin"), data).unwrap();

    assert_eq!(
        inspect(&updater).unwrap().classification,
        InstallationHealth::Foreign
    );

    fs::write(
        temporary
            .path()
            .join(".managed.tft-launcher-transaction.json"),
        serde_json::to_vec(&json!({
            "schema": 2,
            "phase": "prepare",
            "staging": temporary.path().join(".managed.staging-22222222222222222222222222222222"),
            "backup": temporary.path().join(".managed.backup-22222222222222222222222222222222"),
            "generation": "2".repeat(32),
            "channel": "live",
            "version_set": "live-NA1"
        }))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        inspect(&updater).unwrap().classification,
        InstallationHealth::Foreign
    );
    assert_eq!(
        inspect_local_install_for(&root, ReleaseTrack::live(LiveRegion::Na1))
            .unwrap()
            .status,
        LocalInstallStatus::Foreign
    );
}

#[test]
fn persistent_cache_is_refreshed_and_invalidated_by_file_metadata() {
    let temporary = TempDir::new().unwrap();
    let expected = b"owned content";
    let target = target(expected);
    let updater = verifier(&temporary, target.clone());
    let root = temporary.path().join("managed");
    fs::create_dir_all(root.join("TFT")).unwrap();
    fs::write(
        root.join(".tft-launcher-state.json"),
        state(&target).to_string(),
    )
    .unwrap();
    fs::write(root.join("TFT/content.bin"), expected).unwrap();

    assert_eq!(
        verify(&updater).unwrap().classification,
        InstallationHealth::Current
    );
    let database = temporary.path().join("verification.sqlite3");
    let count = || {
        rusqlite::Connection::open(&database)
            .unwrap()
            .query_row("SELECT count(*) FROM verified_files", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
    };
    assert_eq!(count(), 1);
    assert_eq!(
        inspect(&updater).unwrap().classification,
        InstallationHealth::Current
    );

    fs::write(root.join("TFT/content.bin"), b"other content").unwrap();
    assert_eq!(
        inspect(&updater).unwrap().classification,
        InstallationHealth::Damaged
    );
    assert_eq!(count(), 0);

    fs::write(root.join("TFT/content.bin"), expected).unwrap();
    assert_eq!(
        inspect(&updater).unwrap().classification,
        InstallationHealth::Current
    );
    assert_eq!(count(), 1);
}

#[test]
fn corrupt_cache_falls_back_to_content_verification() {
    let temporary = TempDir::new().unwrap();
    let expected = b"owned content";
    let target = target(expected);
    let updater = verifier(&temporary, target.clone());
    let root = temporary.path().join("managed");
    fs::create_dir_all(root.join("TFT")).unwrap();
    fs::write(
        root.join(".tft-launcher-state.json"),
        state(&target).to_string(),
    )
    .unwrap();
    fs::write(root.join("TFT/content.bin"), expected).unwrap();
    verify(&updater).unwrap();

    let database = temporary.path().join("verification.sqlite3");
    fs::remove_file(&database).unwrap();
    fs::write(database, b"not sqlite").unwrap();

    assert_eq!(
        inspect(&updater).unwrap().classification,
        InstallationHealth::Current
    );
}

#[test]
fn malformed_or_unknown_state_fails_closed_as_foreign() {
    let temporary = TempDir::new().unwrap();
    let target = target(b"owned content");
    let updater = verifier(&temporary, target.clone());
    let root = temporary.path().join("managed");
    fs::create_dir(&root).unwrap();
    let mut payload = state(&target);
    payload["schema"] = json!(999);
    fs::write(root.join(".tft-launcher-state.json"), payload.to_string()).unwrap();

    assert_eq!(
        verify(&updater).unwrap().classification,
        InstallationHealth::Foreign
    );
}

#[test]
fn refuses_roots_inside_riot_games_trees() {
    let temporary = TempDir::new().unwrap();
    assert_eq!(
        LauncherPaths::new(
            temporary.path().join("Riot Games/managed"),
            temporary.path().join("cache"),
            temporary.path().join("verification.sqlite3"),
        ),
        Err(LauncherError::of(FailureCode::UnsafePath))
    );
}

#[cfg(unix)]
#[test]
fn refuses_symlinks_in_a_managed_tree() {
    use std::os::unix::fs::symlink;

    let temporary = TempDir::new().unwrap();
    let target = target(b"owned content");
    let updater = verifier(&temporary, target.clone());
    let root = temporary.path().join("managed");
    fs::create_dir_all(root.join("TFT")).unwrap();
    fs::write(
        root.join(".tft-launcher-state.json"),
        state(&target).to_string(),
    )
    .unwrap();
    symlink(temporary.path(), root.join("TFT/content.bin")).unwrap();

    assert_eq!(
        verify(&updater),
        Err(LauncherError::of(FailureCode::UnsafePath))
    );
}
