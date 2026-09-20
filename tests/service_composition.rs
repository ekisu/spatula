use std::time::Duration;

use spatula::auth::AccountRegionObservation;
use spatula::channel::LiveRegion;
use spatula::config::{CapabilitySources, ConfigurationSource, LauncherPreferences, RuntimeConfig};
use spatula::error::{FailureCode, LauncherError};
use spatula::operation::{OperationPhase, OperationRequest};
use spatula::services::{
    build_operation_service, live_region_from_observation, runtime_config_from_environment,
};
use tempfile::TempDir;

#[test]
fn service_composes_without_a_wine_runtime_and_can_clear_an_absent_profile() {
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
    service.request(OperationRequest::ClearSignInData).unwrap();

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
    assert!(data_root.join("client").is_dir());
    assert!(!config.storage.auth_profile().exists());
    assert!(config.storage.wine_prefix().is_dir());
}

#[test]
fn clear_sign_in_data_fails_when_account_identity_cannot_be_deleted() {
    let temporary = TempDir::new().unwrap();
    let data_root = temporary.path().join("launcher-data");
    let config = RuntimeConfig::new(
        ConfigurationSource::Environment,
        LauncherPreferences::new(&data_root, "en_US").unwrap(),
        CapabilitySources::default(),
    )
    .unwrap();
    let service = build_operation_service(&config).unwrap();
    std::fs::create_dir(config.storage.account_identity()).unwrap();
    let snapshots = service.subscribe();
    snapshots.recv().unwrap();

    service.request(OperationRequest::ClearSignInData).unwrap();

    loop {
        let snapshot = snapshots.recv_timeout(Duration::from_secs(1)).unwrap();
        if snapshot.phase == OperationPhase::Failed {
            assert_eq!(
                snapshot.failure.unwrap().classification(),
                FailureCode::Filesystem
            );
            break;
        }
    }
    assert!(config.storage.auth_profile().is_dir());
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
        std::env::set_var(
            "SPATULA_WINE_BINARY",
            temporary.path().join("external-wine/bin/wine"),
        );
        for name in [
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
    assert_eq!(
        config.capabilities.external_wine_binary(),
        Some(temporary.path().join("external-wine/bin/wine").as_path())
    );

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
    assert_eq!(config.storage.wine_prefix(), data_root.join("wine/prefix"));
    assert_eq!(config.preferences.locale(), "en_US");
}

#[test]
fn live_region_requires_supported_authenticated_userinfo() {
    let observation = AccountRegionObservation {
        id_token_platform: Some("BR1".to_owned()),
        userinfo_platform: Some("BR1".to_owned()),
    };
    assert_eq!(
        live_region_from_observation(&observation),
        Ok(LiveRegion::Br1)
    );

    for rejected in [
        AccountRegionObservation {
            id_token_platform: Some("BR1".to_owned()),
            userinfo_platform: None,
        },
        AccountRegionObservation {
            id_token_platform: Some("PBE1".to_owned()),
            userinfo_platform: Some("BR1".to_owned()),
        },
        AccountRegionObservation {
            id_token_platform: None,
            userinfo_platform: Some("PBE1".to_owned()),
        },
    ] {
        assert_eq!(
            live_region_from_observation(&rejected).unwrap_err(),
            LauncherError::of(FailureCode::Authentication)
        );
    }
}
