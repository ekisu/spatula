//! Compose desktop services from a runtime configuration and confirmed account.

mod account;
mod http;
mod launch;
mod release;
mod session;

use std::path::PathBuf;
use std::sync::Arc;

use crate::auth::{AccountIdentity, AccountIdentityStore};
use crate::channel::ReleaseTrack;
use crate::config::{LauncherPreferences, PreferencesFailure, RuntimeConfig};
use crate::error::{FailureCode, LauncherError};
use crate::operation::{ClientReadiness, OperationAuthorizer, OperationService, TargetResolver};
use crate::updater::inspect_local_install_for;

pub use account::has_saved_session;
pub(crate) use account::{
    discard_pending_account_profile, finalize_account_profile_promotion, probe_account,
    probe_account_pending, probe_account_silent, promote_pending_account_profile,
    recover_account_profiles, release_track_from_observation, rollback_account_profile_promotion,
};
pub use http::{HttpTimeouts, UreqSource};
pub use launch::NativeClientAdapter;
pub use release::AuthenticatedReleaseResolver;
pub use session::{
    client_log_directory, has_game_window_opened_in_log, is_managed_game_running,
    is_managed_game_session_drained, is_managed_game_window_visible, stop_managed_game,
};

pub fn runtime_config_from_environment() -> Result<RuntimeConfig, LauncherError> {
    match std::env::var("SPATULA_CONFIGURATION_SOURCE").as_deref() {
        Ok("environment") => {}
        Ok(_) | Err(_) => return Err(LauncherError::of(FailureCode::MissingPrerequisite)),
    }
    let data_root = std::env::var_os("SPATULA_DATA_ROOT")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or(LauncherError::of(FailureCode::MissingPrerequisite))?;
    let locale = match std::env::var("SPATULA_LOCALE") {
        Ok(locale) => locale,
        Err(std::env::VarError::NotPresent) => "en_US".to_owned(),
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(LauncherError::of(FailureCode::MissingPrerequisite));
        }
    };
    let preferences = LauncherPreferences::new(data_root, locale).map_err(map_preferences_error)?;
    RuntimeConfig::from_environment(preferences).map_err(map_preferences_error)
}

pub fn build_operation_service(config: &RuntimeConfig) -> Result<OperationService, LauncherError> {
    build_operation_service_for_track(config, config.preferences.release_track())
}

pub(crate) fn build_account_setup_service(
    config: &RuntimeConfig,
) -> Result<OperationService, LauncherError> {
    let storage = &config.storage;
    recover_account_profiles(storage)?;
    storage
        .prepare_sensitive_directories()
        .map_err(map_preferences_error)?;
    let store = AccountIdentityStore::new(storage.account_identity());
    let presentation = store.load();
    Ok(OperationService::for_account_setup(
        account::authorizer(storage, None)?,
        presentation,
    ))
}

pub fn build_operation_service_for_track(
    config: &RuntimeConfig,
    track: ReleaseTrack,
) -> Result<OperationService, LauncherError> {
    build_operation_service_inner(config, track, None, true)
}

pub(crate) fn build_account_operation_service(
    config: &RuntimeConfig,
    track: ReleaseTrack,
    identity: AccountIdentity,
) -> Result<OperationService, LauncherError> {
    build_operation_service_inner(config, track, Some(identity), true)
}

pub(crate) fn build_switching_operation_service(
    config: &RuntimeConfig,
    track: ReleaseTrack,
    identity: AccountIdentity,
) -> Result<OperationService, LauncherError> {
    build_operation_service_inner(config, track, Some(identity), false)
}

pub fn build_operation_service_with_components(
    config: &RuntimeConfig,
    track: ReleaseTrack,
    confirmed_account: Option<AccountIdentity>,
    resolver: Arc<dyn TargetResolver>,
    authorizer: Arc<dyn OperationAuthorizer>,
    client: Arc<dyn ClientReadiness>,
) -> Result<OperationService, LauncherError> {
    build_operation_service_with_components_inner(
        config,
        track,
        confirmed_account,
        resolver,
        authorizer,
        client,
        true,
    )
}

fn build_operation_service_with_components_inner(
    config: &RuntimeConfig,
    track: ReleaseTrack,
    confirmed_account: Option<AccountIdentity>,
    resolver: Arc<dyn TargetResolver>,
    authorizer: Arc<dyn OperationAuthorizer>,
    client: Arc<dyn ClientReadiness>,
    persist_account: bool,
) -> Result<OperationService, LauncherError> {
    let storage = &config.storage;
    storage
        .prepare_sensitive_directories()
        .map_err(map_preferences_error)?;
    let paths = config.launcher_paths_for(track.channel());
    let local_installation = inspect_local_install_for(&paths.managed_root, track)?;
    let account_store = AccountIdentityStore::new(storage.account_identity());
    if persist_account
        && let Some(identity) = &confirmed_account
        && let Err(failure) = account_store.save(identity)
    {
        log::warn!(
            "validated account presentation could not be saved: {}",
            failure.code()
        );
    }
    let account = confirmed_account.or_else(|| account_store.load());
    Ok(
        OperationService::with_dependencies_and_local_installation_and_account(
            resolver,
            authorizer,
            client,
            local_installation,
            account,
        ),
    )
}

fn build_operation_service_inner(
    config: &RuntimeConfig,
    track: ReleaseTrack,
    confirmed_account: Option<AccountIdentity>,
    persist_account: bool,
) -> Result<OperationService, LauncherError> {
    let storage = &config.storage;
    let paths = config.launcher_paths_for(track.channel());
    let source = Arc::new(UreqSource::new(HttpTimeouts::default())?);
    let resolver: Arc<dyn TargetResolver> = Arc::new(AuthenticatedReleaseResolver::for_track(
        paths,
        Arc::clone(&source),
        config.preferences.locale(),
        track,
    ));
    let client: Arc<dyn ClientReadiness> =
        Arc::new(NativeClientAdapter::for_track(config, source, track));
    let authorizer = account::authorizer(
        storage,
        confirmed_account.as_ref().map(|identity| (identity, track)),
    )?;
    build_operation_service_with_components_inner(
        config,
        track,
        confirmed_account,
        resolver,
        authorizer,
        client,
        persist_account,
    )
}

fn map_preferences_error(failure: PreferencesFailure) -> LauncherError {
    match failure {
        PreferencesFailure::UnsafePath | PreferencesFailure::NonUnicodePath => {
            LauncherError::of(FailureCode::UnsafePath)
        }
        PreferencesFailure::Permission | PreferencesFailure::Io => {
            LauncherError::of(FailureCode::Filesystem)
        }
        PreferencesFailure::Malformed
        | PreferencesFailure::UnsupportedSchema(_)
        | PreferencesFailure::Oversized => LauncherError::of(FailureCode::MissingPrerequisite),
    }
}
