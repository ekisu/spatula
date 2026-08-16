use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde::Serialize;
use sha2::{Digest, Sha256};
use url::Url;
use zeroize::Zeroizing;

use super::CALLBACK_URI;
use super::callback::{CallbackFailure, CallbackNavigation, validate_callback};
use super::secret::{AuthorizationState, PkceVerifier, SecretString};

const AUTHORIZE_URI: &str = "https://auth.riotgames.com/authorize";
const CLIENT_ID: &str = "teamfighttactics-client";
const SCOPES: &str = "openid offline_access lol ban profile email phone account";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestFailure {
    RandomnessUnavailable,
    InvalidAuthorizationEndpoint,
}

pub struct AuthorizationUrl(SecretString);

impl AuthorizationUrl {
    pub(crate) fn from_secret(value: String) -> Self {
        Self(SecretString::new(value))
    }

    pub fn as_str(&self) -> &str {
        self.0.expose()
    }
}

pub struct AuthorizationKey(SecretString);

impl AuthorizationKey {
    /// Exposes the key only for immediate transfer into the client launch settings.
    pub fn expose_secret(&self) -> &str {
        self.0.expose()
    }
}

pub struct AuthorizationRequest {
    authorization_url: AuthorizationUrl,
    state: AuthorizationState,
    verifier: PkceVerifier,
}

impl AuthorizationRequest {
    pub fn fresh() -> Result<Self, RequestFailure> {
        let mut verifier_bytes = Zeroizing::new([0_u8; 64]);
        let mut state_bytes = Zeroizing::new([0_u8; 32]);
        getrandom::fill(&mut *verifier_bytes)
            .and_then(|_| getrandom::fill(&mut *state_bytes))
            .map_err(|_| RequestFailure::RandomnessUnavailable)?;

        let verifier = PkceVerifier::new(URL_SAFE_NO_PAD.encode(*verifier_bytes));
        let state = AuthorizationState::new(URL_SAFE_NO_PAD.encode(*state_bytes));
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.expose().as_bytes()));

        let mut url =
            Url::parse(AUTHORIZE_URI).map_err(|_| RequestFailure::InvalidAuthorizationEndpoint)?;
        url.query_pairs_mut()
            .append_pair("client_id", CLIENT_ID)
            .append_pair("redirect_uri", CALLBACK_URI)
            .append_pair("response_type", "code")
            .append_pair("scope", SCOPES)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", state.expose());

        Ok(Self {
            authorization_url: AuthorizationUrl(SecretString::new(url.into())),
            state,
            verifier,
        })
    }

    pub fn authorization_url(&self) -> &AuthorizationUrl {
        &self.authorization_url
    }

    pub fn complete(
        self,
        callback: CallbackNavigation,
    ) -> Result<AuthorizationKey, CallbackFailure> {
        let code = validate_callback(callback, &self.state)?;
        let payload = AuthorizationKeyPayload {
            code: code.expose(),
            code_verifier: self.verifier.expose(),
        };
        let encoded = Zeroizing::new(
            serde_json::to_vec(&payload).map_err(|_| CallbackFailure::AuthorizationKeyEncoding)?,
        );

        Ok(AuthorizationKey(SecretString::new(
            STANDARD.encode(&*encoded),
        )))
    }
}

#[derive(Serialize)]
struct AuthorizationKeyPayload<'a> {
    code: &'a str,
    code_verifier: &'a str,
}
