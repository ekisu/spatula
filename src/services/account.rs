use std::sync::Arc;
use std::time::Duration;

use super::{HttpTimeouts, UreqSource, map_preferences_error};
use crate::auth::{
    AccountIdentity, AccountIdentityStore, AccountRegionObservation, AuthorizationBroker,
    AuthorizationFailure, OpaqueBrowserProfile, account_region_from_userinfo,
    acquire_authorization, acquire_identity_credentials,
};
use crate::channel::ReleaseTrack;
use crate::config::{RuntimeConfig, StorageLayout};
use crate::error::{FailureCode, LauncherError};
use crate::operation::{CancellationToken, OperationAuthorization, OperationAuthorizer};
use crate::platform::EmbeddedBrowserBroker;

pub(super) fn authorizer(
    storage: &StorageLayout,
    expected: Option<(&AccountIdentity, ReleaseTrack)>,
) -> Result<Arc<dyn OperationAuthorizer>, LauncherError> {
    Ok(Arc::new(BrokerOperationAuthorizer {
        broker: Arc::new(EmbeddedBrowserBroker),
        profile: account_profile(storage)?,
        timeout: Duration::from_secs(300),
        store: AccountIdentityStore::new(storage.account_identity()),
        expected_account: expected.map(|(identity, track)| (identity.account_id.clone(), track)),
    }))
}

struct BrokerOperationAuthorizer {
    broker: Arc<dyn AuthorizationBroker>,
    profile: OpaqueBrowserProfile,
    timeout: Duration,
    store: AccountIdentityStore,
    expected_account: Option<(String, ReleaseTrack)>,
}

impl OperationAuthorizer for BrokerOperationAuthorizer {
    fn authorize(
        &self,
        cancellation: &CancellationToken,
        on_visible: Option<Box<dyn FnOnce() + Send>>,
    ) -> Result<OperationAuthorization, AuthorizationFailure> {
        // Speculative inspection and account setup have no confirmed identity.
        let (expected, track) =
            self.expected_account
                .as_ref()
                .ok_or(AuthorizationFailure::Identity(
                    crate::auth::IdentityFailure::MissingClaims,
                ))?;
        let key = acquire_authorization(
            self.broker.as_ref(),
            &self.profile,
            self.timeout,
            cancellation,
            on_visible,
        )?;
        // The launch browser may have asked the user to sign in again.
        // Check its resulting session before handing the code to TFTClient.
        let (identity, observation) = observe_account(
            self.broker.as_ref(),
            &self.profile,
            self.timeout.min(Duration::from_secs(60)),
            cancellation,
            false,
        )
        .map_err(|_| AuthorizationFailure::Identity(crate::auth::IdentityFailure::MissingClaims))?;
        if &identity.account_id != expected
            || release_track_from_observation(&observation).ok() != Some(*track)
        {
            return Err(AuthorizationFailure::Identity(
                crate::auth::IdentityFailure::MissingClaims,
            ));
        }
        Ok(Box::new(key))
    }

    fn clear_sign_in_data(&self) -> Result<(), LauncherError> {
        self.store.delete()?;
        self.profile
            .clear_after_close()
            .map_err(|failure| match failure {
                crate::auth::ProfileFailure::UnsafePath => {
                    LauncherError::of(FailureCode::UnsafePath)
                }
                crate::auth::ProfileFailure::InUse => {
                    LauncherError::of(FailureCode::ProcessConflict)
                }
                crate::auth::ProfileFailure::Filesystem => {
                    LauncherError::of(FailureCode::Filesystem)
                }
            })
    }
}

pub fn has_saved_session(storage: &StorageLayout) -> bool {
    let profile = storage.auth_profile();
    let has_profile_entries = std::fs::read_dir(&profile)
        .ok()
        .is_some_and(|mut entries| entries.next().is_some());
    has_profile_entries || storage.account_identity().is_file()
}

pub(crate) fn probe_account(
    config: &RuntimeConfig,
    cancellation: &CancellationToken,
) -> Result<(AccountIdentity, AccountRegionObservation), LauncherError> {
    probe_account_with_mode(config, cancellation, true)
}

pub(crate) fn probe_account_silent(
    config: &RuntimeConfig,
    cancellation: &CancellationToken,
) -> Result<(AccountIdentity, AccountRegionObservation), LauncherError> {
    probe_account_with_mode(config, cancellation, false)
}

fn probe_account_with_mode(
    config: &RuntimeConfig,
    cancellation: &CancellationToken,
    interactive: bool,
) -> Result<(AccountIdentity, AccountRegionObservation), LauncherError> {
    let storage = &config.storage;
    storage
        .prepare_sensitive_directories()
        .map_err(map_preferences_error)?;
    let profile = account_profile(storage)?;
    let timeout = if interactive {
        Duration::from_secs(300)
    } else {
        Duration::from_secs(20)
    };
    observe_account(
        &EmbeddedBrowserBroker,
        &profile,
        timeout,
        cancellation,
        interactive,
    )
}

fn account_profile(storage: &StorageLayout) -> Result<OpaqueBrowserProfile, LauncherError> {
    OpaqueBrowserProfile::new(
        storage.auth_profile(),
        &[
            storage.installs(),
            storage.cache(),
            storage.client(),
            storage.wine(),
        ],
    )
    .map_err(|_| LauncherError::of(FailureCode::UnsafePath))
}

fn observe_account(
    broker: &dyn AuthorizationBroker,
    profile: &OpaqueBrowserProfile,
    timeout: Duration,
    cancellation: &CancellationToken,
    interactive: bool,
) -> Result<(AccountIdentity, AccountRegionObservation), LauncherError> {
    let credentials =
        acquire_identity_credentials(broker, profile, timeout, cancellation, interactive).map_err(
            |failure| {
                log::warn!("account region probe authorization failed: {failure:?}");
                LauncherError::of(FailureCode::Authentication)
            },
        )?;
    let source = UreqSource::new(HttpTimeouts::default())?;
    let bytes = source.userinfo(credentials.access_token())?;
    let observation = account_region_from_userinfo(
        &bytes,
        &credentials.identity().account_id,
        credentials.platform(),
    )
    .map_err(|_| LauncherError::of(FailureCode::Authentication))?;
    Ok((credentials.into_identity(), observation))
}

pub(crate) fn release_track_from_observation(
    observation: &AccountRegionObservation,
) -> Result<ReleaseTrack, LauncherError> {
    if let (Some(id_token), Some(userinfo)) = (
        &observation.id_token_platform,
        &observation.userinfo_platform,
    ) && id_token != userinfo
    {
        return Err(LauncherError::of(FailureCode::Authentication));
    }
    observation
        .userinfo_platform
        .as_deref()
        .and_then(|platform| match platform {
            "PBE1" => Some(ReleaseTrack::pbe()),
            other => other.parse().ok().map(ReleaseTrack::live),
        })
        .ok_or(LauncherError::of(FailureCode::Authentication))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unconfirmed_service_cannot_open_a_launch_browser() {
        struct UnexpectedBrowser;
        impl AuthorizationBroker for UnexpectedBrowser {
            fn authorize(
                &self,
                _: crate::auth::BrokerRequest<'_>,
                _: &CancellationToken,
            ) -> Result<crate::auth::CallbackNavigation, crate::auth::BrokerFailure> {
                panic!("launch needs an account confirmed by the current session");
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let authorizer = BrokerOperationAuthorizer {
            broker: Arc::new(UnexpectedBrowser),
            profile: OpaqueBrowserProfile::new(temp.path().join("profile"), &[]).unwrap(),
            timeout: Duration::from_secs(1),
            store: AccountIdentityStore::new(temp.path().join("account.json")),
            expected_account: None,
        };
        assert!(matches!(
            authorizer.authorize(&CancellationToken::new(), None),
            Err(AuthorizationFailure::Identity(_))
        ));
    }

    #[test]
    fn account_track_uses_userinfo_and_rejects_unresolved_or_conflicting_claims() {
        let resolve = |id_token: Option<&str>, userinfo: Option<&str>| {
            release_track_from_observation(&AccountRegionObservation {
                id_token_platform: id_token.map(str::to_owned),
                userinfo_platform: userinfo.map(str::to_owned),
            })
        };
        assert_eq!(resolve(Some("PBE1"), Some("PBE1")), Ok(ReleaseTrack::pbe()));
        assert_eq!(
            resolve(None, Some("BR1")),
            Ok(ReleaseTrack::live(crate::channel::LiveRegion::Br1))
        );
        assert_eq!(
            resolve(Some("BR1"), Some("BR1")),
            Ok(ReleaseTrack::live(crate::channel::LiveRegion::Br1))
        );
        assert!(resolve(Some("BR1"), None).is_err());
        assert!(resolve(Some("PBE1"), None).is_err());
        assert!(resolve(None, Some("ZZZ1")).is_err());
        assert!(resolve(Some("BR1"), Some("PBE1")).is_err());
    }
}
