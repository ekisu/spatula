use std::fs;
use std::path::PathBuf;

use spatula::channel::{LiveRegion, ReleaseTrack, TftChannel};
use spatula::config::{
    CapabilitySources, CloseWindowAction, ConfigurationSource, FilePreferencesStore, LauncherPaths,
    LauncherPreferences, MAX_PREFERENCES_BYTES, OnGameLaunch, PREFERENCES_SCHEMA_VERSION,
    PreferencesFailure, PreferencesLoad, PreferencesStore, RuntimeConfig, StorageLayout,
};
use tempfile::TempDir;

fn selected_root(temporary: &TempDir) -> PathBuf {
    temporary.path().join("Données TFT")
}

#[test]
fn preferences_schema_is_strict_versioned_and_unicode() {
    let temporary = TempDir::new().unwrap();
    let root = selected_root(&temporary);
    let preferences = LauncherPreferences::new(&root, "pt_BR").unwrap();
    assert_eq!(preferences.schema_version(), PREFERENCES_SCHEMA_VERSION);
    assert_eq!(preferences.data_root(), root);
    assert_eq!(preferences.locale(), "pt_BR");
    assert_eq!(preferences.channel(), TftChannel::Pbe);
    assert_eq!(preferences.live_region(), None);

    let encoded = serde_json::to_vec(&preferences).unwrap();
    assert_eq!(LauncherPreferences::from_json(&encoded), Ok(preferences));
    assert_eq!(
        LauncherPreferences::from_json(
            format!(
                r#"{{"schema_version":2,"data_root":"{}","locale":"en_US","channel":"pbe","token":"secret"}}"#,
                root.display()
            )
            .as_bytes()
        ),
        Err(PreferencesFailure::Malformed)
    );
    assert_eq!(
        LauncherPreferences::from_json(
            format!(
                r#"{{"schema_version":3,"data_root":"{}","locale":"en_US","channel":"pbe"}}"#,
                root.display()
            )
            .as_bytes()
        ),
        Err(PreferencesFailure::UnsupportedSchema(3))
    );
}

#[test]
fn preferences_migrate_schema_one_to_pbe_and_pin_live_region() {
    let temporary = TempDir::new().unwrap();
    let root = selected_root(&temporary);
    let legacy = LauncherPreferences::from_json(
        format!(
            r#"{{"schema_version":1,"data_root":"{}","locale":"en_US"}}"#,
            root.display()
        )
        .as_bytes(),
    )
    .unwrap();
    assert_eq!(legacy.release_track(), ReleaseTrack::pbe());

    let live = legacy
        .with_selection(TftChannel::Live, Some(LiveRegion::Br1))
        .unwrap();
    assert_eq!(live.release_track(), ReleaseTrack::live(LiveRegion::Br1));
    assert_eq!(
        LauncherPreferences::from_json(&serde_json::to_vec(&live).unwrap()),
        Ok(live)
    );
}

#[test]
fn preferences_reject_live_without_an_account_region() {
    let temporary = TempDir::new().unwrap();
    let root = selected_root(&temporary);
    assert_eq!(
        LauncherPreferences::from_json(
            format!(
                r#"{{"schema_version":2,"data_root":"{}","locale":"en_US","channel":"live"}}"#,
                root.display()
            )
            .as_bytes()
        ),
        Err(PreferencesFailure::Malformed)
    );
}

#[test]
fn preferences_reject_invalid_roots_and_locales() {
    assert_eq!(
        LauncherPreferences::new("relative", "en_US"),
        Err(PreferencesFailure::UnsafePath)
    );
    assert_eq!(
        LauncherPreferences::new("/tmp/Riot Games/spatula", "en_US"),
        Err(PreferencesFailure::UnsafePath)
    );
    assert_eq!(
        LauncherPreferences::new("/tmp/spatula", "not a locale"),
        Err(PreferencesFailure::Malformed)
    );
}

#[cfg(unix)]
#[test]
fn preferences_reject_non_unicode_paths() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let path = PathBuf::from(OsString::from_vec(vec![b'/', b't', b'm', b'p', b'/', 0xff]));
    assert_eq!(
        LauncherPreferences::new(path, "en_US"),
        Err(PreferencesFailure::NonUnicodePath)
    );
}

#[test]
fn file_store_distinguishes_load_outcomes_and_bounds_input() {
    let temporary = TempDir::new().unwrap();
    let path = temporary.path().join("config").join("preferences.json");
    let store = FilePreferencesStore::at_path(&path);
    assert_eq!(store.load(), PreferencesLoad::Missing);

    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"not json").unwrap();
    assert_eq!(
        store.load(),
        PreferencesLoad::Invalid(PreferencesFailure::Malformed)
    );

    fs::write(&path, vec![b' '; MAX_PREFERENCES_BYTES as usize + 1]).unwrap();
    assert_eq!(
        store.load(),
        PreferencesLoad::Invalid(PreferencesFailure::Oversized)
    );

    fs::write(
        &path,
        br#"{"schema_version":3,"data_root":"/tmp/spatula","locale":"en_US","channel":"pbe"}"#,
    )
    .unwrap();
    assert_eq!(
        store.load(),
        PreferencesLoad::Invalid(PreferencesFailure::UnsupportedSchema(3))
    );
}

#[cfg(unix)]
#[test]
fn file_store_distinguishes_io_failures() {
    let temporary = TempDir::new().unwrap();
    let store = FilePreferencesStore::new(temporary.path());
    assert_eq!(
        store.load(),
        PreferencesLoad::Invalid(PreferencesFailure::Io)
    );
}

#[test]
fn file_store_atomically_replaces_and_round_trips() {
    let temporary = TempDir::new().unwrap();
    let path = temporary.path().join("config").join("preferences.json");
    let store = FilePreferencesStore::new(&path);
    let first = LauncherPreferences::new(selected_root(&temporary), "en_US").unwrap();
    let second = LauncherPreferences::new(temporary.path().join("second"), "ja_JP").unwrap();

    store.save(&first).unwrap();
    assert_eq!(store.load(), PreferencesLoad::Loaded(first));
    store.save(&second).unwrap();
    assert_eq!(store.load(), PreferencesLoad::Loaded(second));
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn file_store_and_sensitive_directories_are_private() {
    use std::os::unix::fs::PermissionsExt;

    let temporary = TempDir::new().unwrap();
    let path = temporary.path().join("config").join("preferences.json");
    let store = FilePreferencesStore::new(&path);
    let root = selected_root(&temporary);
    store
        .save(&LauncherPreferences::new(&root, "en_US").unwrap())
        .unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );

    let layout = StorageLayout::new(&root).unwrap();
    layout.prepare_sensitive_directories().unwrap();
    for directory in [layout.client(), layout.auth_profile(), layout.wine_prefix()] {
        assert_eq!(
            fs::metadata(directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
}

#[test]
fn storage_layout_derives_all_owned_paths_without_creating_layout() {
    let temporary = TempDir::new().unwrap();
    let root = selected_root(&temporary);
    let layout = StorageLayout::new(&root).unwrap();

    assert!(!root.exists());
    assert_eq!(layout.pbe_install(), root.join("installs/pbe"));
    assert_eq!(layout.live_install(), root.join("installs/live"));
    assert_eq!(layout.cache(), root.join("cache"));
    assert_eq!(
        layout.verification_cache(),
        root.join("verification.sqlite3")
    );
    assert_eq!(layout.client_persistence(), root.join("client/persistence"));
    assert_eq!(layout.client_integration(), root.join("client/integration"));
    assert_eq!(layout.client_sessions(), root.join("client/sessions"));
    assert_eq!(layout.live_cache(), root.join("cache/live"));
    assert_eq!(
        layout.live_verification_cache(),
        root.join("verification-live.sqlite3")
    );
    assert_eq!(layout.auth_profile(), root.join("auth-profile"));
    assert_eq!(
        layout.auth_profile_pending(),
        root.join("auth-profile.pending")
    );
    assert_eq!(
        layout.auth_profile_previous(),
        root.join("auth-profile.previous")
    );
    assert_eq!(layout.wine_runtime(), root.join("wine/runtime"));
    assert_eq!(layout.wine_prefix(), root.join("wine/prefix"));
    assert_eq!(
        layout.wine_runtime_state(),
        root.join("wine/.runtime-state.json")
    );
    assert_eq!(
        layout.launcher_paths(),
        LauncherPaths::new(
            root.join("installs/pbe"),
            root.join("cache"),
            root.join("verification.sqlite3")
        )
        .unwrap()
    );
    assert_eq!(
        layout.launcher_paths_for(TftChannel::Live),
        LauncherPaths::new(
            root.join("installs/live"),
            root.join("cache/live"),
            root.join("verification-live.sqlite3")
        )
        .unwrap()
    );
    assert_eq!(fs::read_dir(temporary.path()).unwrap().count(), 0);
}

#[test]
fn storage_layout_rejects_existing_files_in_directory_positions() {
    let temporary = TempDir::new().unwrap();
    let root = selected_root(&temporary);
    fs::create_dir(&root).unwrap();
    fs::write(root.join("cache"), b"not a directory").unwrap();
    assert_eq!(
        StorageLayout::new(root),
        Err(PreferencesFailure::UnsafePath)
    );
}

#[cfg(unix)]
#[test]
fn storage_layout_rejects_symlinked_components() {
    use std::os::unix::fs::symlink;

    let temporary = TempDir::new().unwrap();
    let actual = temporary.path().join("actual");
    let linked = temporary.path().join("linked");
    fs::create_dir(&actual).unwrap();
    symlink(&actual, &linked).unwrap();
    assert_eq!(
        StorageLayout::new(linked.join("data")),
        Err(PreferencesFailure::UnsafePath)
    );
}

#[test]
fn runtime_config_keeps_sources_inert_and_paths_consistent() {
    let temporary = TempDir::new().unwrap();
    let root = selected_root(&temporary);
    let preferences = LauncherPreferences::new(&root, "en_US").unwrap();
    let capabilities =
        CapabilitySources::new(Some(temporary.path().join("evidence/log.txt"))).unwrap();
    let config = RuntimeConfig::new(
        ConfigurationSource::Environment,
        preferences.clone(),
        capabilities.clone(),
    )
    .unwrap();

    assert_eq!(config.source, ConfigurationSource::Environment);
    assert_eq!(config.preferences, preferences);
    assert_eq!(config.capabilities, capabilities);
    assert_eq!(config.launcher_paths(), config.storage.launcher_paths());
    assert!(!root.exists());
}

#[test]
fn launcher_paths_no_longer_honors_a_riot_games_escape() {
    assert!(
        LauncherPaths::new(
            "/tmp/Riot Games/client",
            "/tmp/cache",
            "/tmp/verification.sqlite3"
        )
        .is_err()
    );
}

#[test]
fn tray_preferences_default_and_round_trip_without_breaking_existing_schema_two() {
    let temporary = TempDir::new().unwrap();
    let root = selected_root(&temporary);

    // Existing schema-2 JSON without tray fields still loads cleanly with defaults.
    let existing = LauncherPreferences::from_json(
        format!(
            r#"{{"schema_version":2,"data_root":"{}","locale":"en_US","channel":"pbe"}}"#,
            root.display()
        )
        .as_bytes(),
    )
    .unwrap();
    assert_eq!(existing.on_game_launch(), OnGameLaunch::MinimizeToTray);
    assert_eq!(existing.close_action(), CloseWindowAction::SendToTray);

    let customized = existing
        .with_on_game_launch(OnGameLaunch::KeepOpen)
        .with_close_action(CloseWindowAction::Quit);
    let encoded = serde_json::to_vec(&customized).unwrap();
    assert_eq!(LauncherPreferences::from_json(&encoded), Ok(customized));
}
