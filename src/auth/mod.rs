mod broker;
mod callback;
mod identity;
mod profile;
mod request;
mod secret;

pub use broker::{
    AuthorizationBroker, AuthorizationFailure, BrokerFailure, BrokerRequest, acquire_authorization,
    acquire_identity,
};
pub use callback::{CallbackFailure, CallbackNavigation};
pub use identity::{AccountIdentity, AccountIdentityStore, IdentityFailure, IdentityRequest};
pub use profile::{OpaqueBrowserProfile, ProfileFailure};
pub use request::{AuthorizationKey, AuthorizationRequest, AuthorizationUrl, RequestFailure};

pub const CALLBACK_URI: &str = "http://localhost/redirect";
