use std::borrow::Cow;

use url::Url;

use super::CALLBACK_URI;
use super::secret::{AuthorizationCode, AuthorizationState, SecretString};

const EXPECTED_ISSUER: &str = "https://auth.riotgames.com";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CallbackFailure {
    InvalidUri,
    UnexpectedTarget,
    StateMismatch,
    AuthorizationDenied,
    UnexpectedIssuer,
    MissingCode,
    AmbiguousParameters,
    AuthorizationKeyEncoding,
}

pub struct CallbackNavigation {
    uri: SecretString,
    host: String,
}

impl CallbackNavigation {
    pub fn new(uri: String, host: String) -> Self {
        Self {
            uri: SecretString::new(uri),
            host,
        }
    }

    pub(crate) fn uri(&self) -> &str {
        self.uri.expose()
    }
}

pub(crate) fn validate_callback(
    callback: CallbackNavigation,
    expected_state: &AuthorizationState,
) -> Result<AuthorizationCode, CallbackFailure> {
    let target = callback
        .uri
        .expose()
        .split_once('?')
        .map_or(callback.uri.expose(), |(target, _)| target);
    if target != CALLBACK_URI {
        return Err(CallbackFailure::UnexpectedTarget);
    }
    let parsed = Url::parse(callback.uri.expose()).map_err(|_| CallbackFailure::InvalidUri)?;
    if parsed.scheme() != "http"
        || parsed.host_str() != Some("localhost")
        || parsed.path() != "/redirect"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
        || !callback.host.eq_ignore_ascii_case("localhost")
    {
        return Err(CallbackFailure::UnexpectedTarget);
    }

    let pairs = parsed.query_pairs().collect::<Vec<_>>();
    let state = exactly_one(&pairs, "state")?;
    if state != expected_state.expose() {
        return Err(CallbackFailure::StateMismatch);
    }
    if pairs.iter().any(|(name, _)| name == "error") {
        return Err(CallbackFailure::AuthorizationDenied);
    }

    let issuers = values(&pairs, "iss");
    if issuers.len() > 1 {
        return Err(CallbackFailure::AmbiguousParameters);
    }
    if issuers
        .first()
        .is_some_and(|issuer| *issuer != EXPECTED_ISSUER)
    {
        return Err(CallbackFailure::UnexpectedIssuer);
    }

    let codes = values(&pairs, "code");
    if codes.len() > 1 {
        return Err(CallbackFailure::AmbiguousParameters);
    }
    let code = codes.first().ok_or(CallbackFailure::MissingCode)?;
    if code.is_empty() {
        return Err(CallbackFailure::MissingCode);
    }
    Ok(AuthorizationCode::new(code.to_string()))
}

fn exactly_one<'a>(
    pairs: &'a [(Cow<'a, str>, Cow<'a, str>)],
    name: &str,
) -> Result<&'a str, CallbackFailure> {
    let found = values(pairs, name);
    if found.len() != 1 {
        return if found.is_empty() {
            Err(CallbackFailure::StateMismatch)
        } else {
            Err(CallbackFailure::AmbiguousParameters)
        };
    }
    Ok(found[0])
}

fn values<'a>(pairs: &'a [(Cow<'a, str>, Cow<'a, str>)], name: &str) -> Vec<&'a str> {
    pairs
        .iter()
        .filter_map(|(key, value)| (key == name).then_some(value.as_ref()))
        .collect()
}
