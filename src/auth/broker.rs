use std::path::Path;
use std::time::{Duration, Instant};

use crate::operation::CancellationToken;

use super::CALLBACK_URI;
use super::callback::{CallbackFailure, CallbackNavigation};
use super::identity::{IdentityCredentials, IdentityRequest};
use super::profile::{OpaqueBrowserProfile, ProfileFailure};
use super::request::{AuthorizationKey, AuthorizationRequest, AuthorizationUrl, RequestFailure};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrokerFailure {
    Cancelled,
    TimedOut,
    Unavailable,
    Browser,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthorizationFailure {
    Cancelled,
    TimedOut,
    Request(RequestFailure),
    Profile(ProfileFailure),
    Broker(BrokerFailure),
    Callback(CallbackFailure),
    Identity(crate::auth::IdentityFailure),
}

pub struct BrokerRequest<'a> {
    authorization_url: &'a AuthorizationUrl,
    profile_path: &'a Path,
    deadline: Instant,
    on_visible: Option<Box<dyn FnOnce() + Send>>,
    interactive: bool,
}

impl BrokerRequest<'_> {
    pub fn authorization_url(&self) -> &AuthorizationUrl {
        self.authorization_url
    }

    pub fn callback_uri(&self) -> &'static str {
        CALLBACK_URI
    }

    pub fn profile_path(&self) -> &Path {
        self.profile_path
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    pub fn is_interactive(&self) -> bool {
        self.interactive
    }

    /// Consumes the notification hook, fired once the embedded browser reveals its window and
    /// the user is actively prompted. Ownership is transferred so a broker thread may invoke it.
    pub fn take_on_visible(&mut self) -> Option<Box<dyn FnOnce() + Send>> {
        self.on_visible.take()
    }
}

/// Platform implementations must poll cancellation, enforce the deadline, treat the profile
/// contents as opaque, and close their browser view before returning.
pub trait AuthorizationBroker: Send + Sync {
    fn authorize(
        &self,
        request: BrokerRequest<'_>,
        cancellation: &CancellationToken,
    ) -> Result<CallbackNavigation, BrokerFailure>;
}

pub fn acquire_authorization(
    broker: &dyn AuthorizationBroker,
    profile: &OpaqueBrowserProfile,
    timeout: Duration,
    cancellation: &CancellationToken,
    on_visible: Option<Box<dyn FnOnce() + Send>>,
) -> Result<AuthorizationKey, AuthorizationFailure> {
    let deadline = deadline(timeout, cancellation)?;
    let request = AuthorizationRequest::fresh().map_err(AuthorizationFailure::Request)?;
    let callback = navigate(
        broker,
        profile,
        cancellation,
        deadline,
        request.authorization_url(),
        true,
        on_visible,
    )?;
    request
        .complete(callback)
        .map_err(AuthorizationFailure::Callback)
}

pub(crate) fn acquire_identity_credentials(
    broker: &dyn AuthorizationBroker,
    profile: &OpaqueBrowserProfile,
    timeout: Duration,
    cancellation: &CancellationToken,
    interactive: bool,
) -> Result<IdentityCredentials, AuthorizationFailure> {
    let deadline = deadline(timeout, cancellation)?;
    let request = IdentityRequest::fresh().map_err(AuthorizationFailure::Request)?;
    let callback = navigate(
        broker,
        profile,
        cancellation,
        deadline,
        request.authorization_url(),
        interactive,
        None,
    )?;
    request
        .complete(callback)
        .map_err(AuthorizationFailure::Identity)
}

fn deadline(
    timeout: Duration,
    cancellation: &CancellationToken,
) -> Result<Instant, AuthorizationFailure> {
    if cancellation.is_cancelled() {
        return Err(AuthorizationFailure::Cancelled);
    }
    if timeout.is_zero() {
        return Err(AuthorizationFailure::TimedOut);
    }
    Instant::now()
        .checked_add(timeout)
        .ok_or(AuthorizationFailure::TimedOut)
}

fn navigate(
    broker: &dyn AuthorizationBroker,
    profile: &OpaqueBrowserProfile,
    cancellation: &CancellationToken,
    deadline: Instant,
    authorization_url: &AuthorizationUrl,
    interactive: bool,
    on_visible: Option<Box<dyn FnOnce() + Send>>,
) -> Result<CallbackNavigation, AuthorizationFailure> {
    let _session = profile
        .begin_session()
        .map_err(AuthorizationFailure::Profile)?;
    let callback = broker
        .authorize(
            BrokerRequest {
                authorization_url,
                profile_path: profile.path(),
                deadline,
                on_visible,
                interactive,
            },
            cancellation,
        )
        .map_err(|failure| match failure {
            BrokerFailure::Cancelled => AuthorizationFailure::Cancelled,
            BrokerFailure::TimedOut => AuthorizationFailure::TimedOut,
            other => AuthorizationFailure::Broker(other),
        })?;

    if cancellation.is_cancelled() {
        return Err(AuthorizationFailure::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(AuthorizationFailure::TimedOut);
    }
    Ok(callback)
}
