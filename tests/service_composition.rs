use std::time::Duration;

use spatula::config::{CapabilitySources, ConfigurationSource, LauncherPreferences, RuntimeConfig};
use spatula::error::{FailureCode, LauncherError};
use spatula::operation::{OperationPhase, OperationRequest};
use spatula::services::{build_operation_service, runtime_config_from_environment};
use tempfile::TempDir;

#[test]
fn service_composes_without_a_wine_runtime_and_creates_private_directories() {
    let temporary = TempDir::new().unwrap();
    let data_root = temporary.path().join("launcher-data");
    let config = RuntimeConfig::new(
        ConfigurationSource::Environment,
        LauncherPreferences::new(&data_root, "pt_BR").unwrap(),
        CapabilitySources::default(),
    )
    .unwrap();

    let service = build_operation_service(&config).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for directory in [
            config.storage.client(),
            config.storage.auth_profile(),
            config.storage.wine_prefix(),
        ] {
            assert_eq!(
                std::fs::metadata(directory).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    }
    let snapshots = service.subscribe();
    snapshots.recv().unwrap();
    assert!(data_root.join("client").is_dir());
    assert!(config.storage.auth_profile().is_dir());
    assert!(!config.storage.auth_profile_pending().exists());
    assert!(!config.storage.auth_profile_previous().exists());
    assert!(config.storage.wine_prefix().is_dir());
}

#[test]
fn service_composition_can_log_out_and_clear_saved_account_profiles() {
    let temporary = TempDir::new().unwrap();
    let data_root = temporary.path().join("launcher-data");
    let config = RuntimeConfig::new(
        ConfigurationSource::Environment,
        LauncherPreferences::new(&data_root, "en_US").unwrap(),
        CapabilitySources::default(),
    )
    .unwrap();
    let service = build_operation_service(&config).unwrap();
    std::fs::write(config.storage.account_identity(), b"{}").unwrap();
    for directory in [
        config.storage.auth_profile(),
        config.storage.auth_profile_pending(),
        config.storage.auth_profile_previous(),
    ] {
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("opaque"), b"data").unwrap();
    }
    let snapshots = service.subscribe();
    snapshots.recv().unwrap();
    service.request(OperationRequest::Logout).unwrap();

    loop {
        let snapshot = snapshots.recv_timeout(Duration::from_secs(1)).unwrap();
        if matches!(
            snapshot.phase,
            OperationPhase::Completed | OperationPhase::Failed
        ) {
            assert_eq!(snapshot.phase, OperationPhase::Completed);
            assert_eq!(snapshot.failure, None);
            break;
        }
    }
    assert!(!config.storage.account_identity().exists());
    assert!(!config.storage.auth_profile().exists());
    assert!(!config.storage.auth_profile_pending().exists());
    assert!(!config.storage.auth_profile_previous().exists());
    assert!(config.storage.client().is_dir());
    assert!(config.storage.wine_prefix().is_dir());
}

#[test]
fn environment_adapter_requires_the_explicit_marker_and_one_data_root() {
    let temporary = TempDir::new().unwrap();
    let data_root = temporary.path().join("environment-data");
    let names = [
        "SPATULA_CONFIGURATION_SOURCE",
        "SPATULA_DATA_ROOT",
        "SPATULA_INSTALL_ROOT",
        "SPATULA_LOCALE",
        "SPATULA_WINE_BINARY",
        "SPATULA_EVIDENCE_LOG",
        "SPATULA_MANAGED_ROOT",
        "SPATULA_CACHE_ROOT",
        "SPATULA_AUTH_PROFILE",
        "SPATULA_WINE_PREFIX",
    ];
    let saved = names.map(|name| (name, std::env::var_os(name)));

    unsafe {
        for name in names {
            std::env::remove_var(name);
        }
    }
    assert_eq!(
        runtime_config_from_environment().unwrap_err(),
        LauncherError::of(FailureCode::MissingPrerequisite)
    );

    unsafe {
        std::env::set_var("SPATULA_CONFIGURATION_SOURCE", "persisted");
        std::env::set_var("SPATULA_DATA_ROOT", &data_root);
    }
    assert_eq!(
        runtime_config_from_environment().unwrap_err(),
        LauncherError::of(FailureCode::MissingPrerequisite)
    );

    unsafe {
        std::env::set_var("SPATULA_CONFIGURATION_SOURCE", "environment");
        std::env::set_var("SPATULA_LOCALE", "pt_BR");
        std::env::set_var(
            "SPATULA_INSTALL_ROOT",
            temporary.path().join("shared-installs"),
        );
        for name in [
            "SPATULA_WINE_BINARY",
            "SPATULA_MANAGED_ROOT",
            "SPATULA_CACHE_ROOT",
            "SPATULA_AUTH_PROFILE",
            "SPATULA_WINE_PREFIX",
        ] {
            std::env::set_var(name, "ignored-relative-legacy-path");
        }
    }
    let config = runtime_config_from_environment().unwrap();
    assert_eq!(config.source, ConfigurationSource::Environment);
    assert_eq!(config.storage.data_root(), data_root);
    assert_eq!(
        config.storage.install_root(),
        temporary.path().join("shared-installs")
    );
    assert_eq!(config.preferences.locale(), "pt_BR");

    unsafe {
        std::env::remove_var("SPATULA_LOCALE");
    }
    assert_eq!(
        runtime_config_from_environment()
            .unwrap()
            .preferences
            .locale(),
        "en_US"
    );

    unsafe {
        for (name, value) in saved {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

#[test]
fn storage_layout_is_the_only_source_of_service_paths() {
    let temporary = TempDir::new().unwrap();
    let data_root = temporary.path().join("data");
    let config = RuntimeConfig::new(
        ConfigurationSource::Environment,
        LauncherPreferences::new(&data_root, "en_US").unwrap(),
        CapabilitySources::default(),
    )
    .unwrap();

    assert_eq!(
        config.launcher_paths().managed_root,
        data_root.join("installs/pbe")
    );
    assert_eq!(config.launcher_paths().cache_root, data_root.join("cache"));
    assert_eq!(
        config.launcher_paths().verification_cache,
        data_root.join("verification.sqlite3")
    );
    assert_eq!(
        config.storage.auth_profile(),
        data_root.join("auth-profile")
    );
    assert_eq!(
        config.storage.auth_profile_pending(),
        data_root.join("auth-profile.pending")
    );
    assert_eq!(
        config.storage.auth_profile_previous(),
        data_root.join("auth-profile.previous")
    );
    assert_eq!(config.storage.wine_prefix(), data_root.join("wine/prefix"));
    assert_eq!(config.preferences.locale(), "en_US");
}
