use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;
use zeroize::Zeroizing;

use super::CALLBACK_URI;
use super::callback::CallbackNavigation;
use super::request::{AuthorizationUrl, RequestFailure};
use super::secret::AuthorizationState;
use crate::error::{FailureCode, LauncherError};

const IDENTITY_AUTHORIZE_URI: &str = "https://auth.riotgames.com/authorize";
const IDENTITY_CLIENT_ID: &str = "lol";
const IDENTITY_SCOPES: &str = "account lol_region openid lol summoner offline_access ban";
const EXPECTED_ISSUER: &str = "https://auth.riotgames.com";
const EXPECTED_AUDIENCE: &str = "lol";
const MAX_ACCOUNT_BYTES: u64 = 8 * 1024;

/// The launcher's knowledge of who is logged in. Display-only: it carries the Riot
/// account id (`sub`) and the game name/tagline rendered in the title bar.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AccountIdentity {
    pub account_id: String,
    pub game_name: String,
    pub tag_line: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccountRegionObservation {
    pub id_token_platform: Option<String>,
    pub userinfo_platform: Option<String>,
}

pub(crate) struct IdentityCredentials {
    identity: AccountIdentity,
    access_token: Zeroizing<String>,
    platform: Option<String>,
}

impl IdentityCredentials {
    pub(crate) fn identity(&self) -> &AccountIdentity {
        &self.identity
    }

    pub(crate) fn access_token(&self) -> &str {
        &self.access_token
    }

    pub(crate) fn platform(&self) -> Option<&str> {
        self.platform.as_deref()
    }

    pub(crate) fn into_identity(self) -> AccountIdentity {
        self.identity
    }
}

impl AccountIdentity {
    pub fn display_name(&self) -> String {
        format!("{}#{}", self.game_name, self.tag_line)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IdentityFailure {
    RandomnessUnavailable,
    InvalidAuthorizationEndpoint,
    InvalidUri,
    UnexpectedTarget,
    StateMismatch,
    NonceMismatch,
    AuthorizationDenied,
    UnexpectedIssuer,
    UnexpectedAudience,
    MissingIdToken,
    InvalidIdToken,
    MissingClaims,
}

pub struct IdentityRequest {
    authorization_url: AuthorizationUrl,
    state: AuthorizationState,
    nonce: AuthorizationState,
}

impl IdentityRequest {
    pub fn fresh() -> Result<Self, RequestFailure> {
        let mut state_bytes = Zeroizing::new([0_u8; 32]);
        let mut nonce_bytes = Zeroizing::new([0_u8; 32]);
        getrandom::fill(&mut *state_bytes)
            .and_then(|_| getrandom::fill(&mut *nonce_bytes))
            .map_err(|_| RequestFailure::RandomnessUnavailable)?;

        let state = AuthorizationState::new(URL_SAFE_NO_PAD.encode(*state_bytes));
        let nonce = AuthorizationState::new(URL_SAFE_NO_PAD.encode(*nonce_bytes));

        let mut url = Url::parse(IDENTITY_AUTHORIZE_URI)
            .map_err(|_| RequestFailure::InvalidAuthorizationEndpoint)?;
        url.query_pairs_mut()
            .append_pair("client_id", IDENTITY_CLIENT_ID)
            .append_pair("redirect_uri", CALLBACK_URI)
            .append_pair("response_type", "token id_token")
            .append_pair("scope", IDENTITY_SCOPES)
            .append_pair("nonce", nonce.expose())
            .append_pair("state", state.expose());
        Ok(Self {
            authorization_url: AuthorizationUrl::from_secret(url.into()),
            state,
            nonce,
        })
    }

    pub fn authorization_url(&self) -> &AuthorizationUrl {
        &self.authorization_url
    }

    pub fn complete(
        self,
        callback: CallbackNavigation,
    ) -> Result<AccountIdentity, IdentityFailure> {
        self.complete_inner(callback, false)
            .map(IdentityCredentials::into_identity)
    }

    pub(crate) fn complete_with_access(
        self,
        callback: CallbackNavigation,
    ) -> Result<IdentityCredentials, IdentityFailure> {
        self.complete_inner(callback, true)
    }

    fn complete_inner(
        self,
        callback: CallbackNavigation,
        require_access_token: bool,
    ) -> Result<IdentityCredentials, IdentityFailure> {
        let uri = callback.uri();
        let (target, fragment) = uri.split_once('#').ok_or(IdentityFailure::InvalidUri)?;
        if target != CALLBACK_URI {
            return Err(IdentityFailure::UnexpectedTarget);
        }
        let pairs = url::form_urlencoded::parse(fragment.as_bytes())
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect::<Vec<_>>();
        if pairs.iter().any(|(name, _)| name == "error") {
            return Err(IdentityFailure::AuthorizationDenied);
        }
        let state = exactly_one(&pairs, "state").ok_or(IdentityFailure::StateMismatch)?;
        if state != self.state.expose() {
            return Err(IdentityFailure::StateMismatch);
        }
        let token = exactly_one(&pairs, "id_token").ok_or(IdentityFailure::MissingIdToken)?;
        if token.is_empty() {
            return Err(IdentityFailure::MissingIdToken);
        }
        let claims = decode_id_token(token)?;
        if claims.iss != EXPECTED_ISSUER {
            return Err(IdentityFailure::UnexpectedIssuer);
        }
        if !audience_matches(&claims.aud, EXPECTED_AUDIENCE) {
            return Err(IdentityFailure::UnexpectedAudience);
        }
        if claims.nonce.as_deref() != Some(self.nonce.expose()) {
            return Err(IdentityFailure::NonceMismatch);
        }
        let game_name = claims
            .acct
            .as_ref()
            .and_then(|acct| acct.game_name.as_deref())
            .unwrap_or_default();
        let tag_line = claims
            .acct
            .as_ref()
            .and_then(|acct| acct.tag_line.as_deref())
            .unwrap_or_default();
        if claims.sub.is_empty() || game_name.is_empty() || tag_line.is_empty() {
            return Err(IdentityFailure::MissingClaims);
        }
        let access_token = exactly_one(&pairs, "access_token").filter(|token| !token.is_empty());
        if require_access_token && access_token.is_none() {
            return Err(IdentityFailure::MissingClaims);
        }
        let platform = platform_from_claims(&claims.raw)?;
        Ok(IdentityCredentials {
            identity: AccountIdentity {
                account_id: claims.sub,
                game_name: game_name.to_owned(),
                tag_line: tag_line.to_owned(),
            },
            access_token: Zeroizing::new(access_token.unwrap_or_default().to_owned()),
            platform,
        })
    }
}

fn exactly_one<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let mut found = pairs
        .iter()
        .filter(|(key, _)| key == name)
        .map(|(_, value)| value.as_str());
    let first = found.next()?;
    if found.next().is_some() {
        return None;
    }
    Some(first)
}

#[derive(Deserialize)]
struct IdTokenClaims {
    iss: String,
    aud: Value,
    nonce: Option<String>,
    sub: String,
    #[serde(default)]
    acct: Option<AcctClaims>,
    #[serde(flatten)]
    raw: serde_json::Map<String, Value>,
}

pub(crate) fn account_region_from_userinfo(
    bytes: &[u8],
    expected_subject: &str,
    id_token_platform: Option<&str>,
) -> Result<AccountRegionObservation, IdentityFailure> {
    let value: Value = if bytes.first() == Some(&b'{') {
        serde_json::from_slice(bytes).map_err(|_| IdentityFailure::InvalidIdToken)?
    } else {
        let token = std::str::from_utf8(bytes).map_err(|_| IdentityFailure::InvalidIdToken)?;
        let payload = token
            .trim()
            .split('.')
            .nth(1)
            .ok_or(IdentityFailure::InvalidIdToken)?;
        let decoded = URL_SAFE_NO_PAD
            .decode(payload)
            .map_err(|_| IdentityFailure::InvalidIdToken)?;
        serde_json::from_slice(&decoded).map_err(|_| IdentityFailure::InvalidIdToken)?
    };
    let object = value.as_object().ok_or(IdentityFailure::InvalidIdToken)?;
    if object.get("sub").and_then(Value::as_str) != Some(expected_subject) {
        return Err(IdentityFailure::MissingClaims);
    }
    let userinfo_platform = platform_from_claims(object)?;
    if let (Some(id_token), Some(userinfo)) = (id_token_platform, userinfo_platform.as_deref())
        && id_token != userinfo
    {
        return Err(IdentityFailure::MissingClaims);
    }
    Ok(AccountRegionObservation {
        id_token_platform: id_token_platform.map(str::to_owned),
        userinfo_platform,
    })
}

fn platform_from_claims(
    claims: &serde_json::Map<String, Value>,
) -> Result<Option<String>, IdentityFailure> {
    let mut candidates = Vec::new();
    if let Some(cpid) = claims
        .get("lol")
        .and_then(Value::as_object)
        .and_then(|lol| lol.get("cpid"))
        .and_then(Value::as_str)
    {
        candidates.push(cpid);
    }
    if let Some(regions) = claims.get("lol_region").and_then(Value::as_array) {
        for region in regions.iter().filter_map(Value::as_object) {
            if region.get("active").and_then(Value::as_bool) == Some(true)
                && let Some(cpid) = region.get("cpid").and_then(Value::as_str)
            {
                candidates.push(cpid);
            }
        }
    }
    let candidates = candidates
        .into_iter()
        .map(str::to_ascii_uppercase)
        .collect::<std::collections::BTreeSet<_>>();
    if candidates.len() > 1 {
        return Err(IdentityFailure::MissingClaims);
    }
    let platform = candidates.into_iter().next();
    if platform.as_deref().is_some_and(|value| {
        value.is_empty()
            || value.len() > 4
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
    }) {
        return Err(IdentityFailure::MissingClaims);
    }
    Ok(platform)
}

#[derive(Deserialize)]
struct AcctClaims {
    #[serde(default)]
    game_name: Option<String>,
    #[serde(default)]
    tag_line: Option<String>,
}

fn decode_id_token(token: &str) -> Result<IdTokenClaims, IdentityFailure> {
    let payload = token
        .split('.')
        .nth(1)
        .ok_or(IdentityFailure::InvalidIdToken)?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload)
        .map_err(|_| IdentityFailure::InvalidIdToken)?;
    serde_json::from_slice(&bytes).map_err(|_| IdentityFailure::InvalidIdToken)
}

fn audience_matches(aud: &Value, expected: &str) -> bool {
    match aud {
        Value::String(value) => value == expected,
        Value::Array(values) => values.iter().any(|value| value.as_str() == Some(expected)),
        _ => false,
    }
}

/// Small persisted record of the last observed identity, read at startup so the
/// title bar can render it before any operation runs.
pub struct AccountIdentityStore {
    path: PathBuf,
}

impl AccountIdentityStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Option<AccountIdentity> {
        let mut file = File::open(&self.path).ok()?;
        if file
            .metadata()
            .is_ok_and(|metadata| metadata.len() > MAX_ACCOUNT_BYTES)
        {
            return None;
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 > MAX_ACCOUNT_BYTES {
            return None;
        }
        serde_json::from_slice(&bytes).ok()
    }

    pub fn save(&self, identity: &AccountIdentity) -> Result<(), LauncherError> {
        let bytes = serde_json::to_vec(identity)
            .map_err(|source| LauncherError::of(FailureCode::Filesystem).caused_by(source))?;
        if bytes.len() as u64 > MAX_ACCOUNT_BYTES {
            return Err(LauncherError::of(FailureCode::Filesystem));
        }
        let parent = self
            .path
            .parent()
            .ok_or(LauncherError::of(FailureCode::UnsafePath))?;
        fs::create_dir_all(parent).map_err(|source| {
            LauncherError::of(FailureCode::Filesystem)
                .caused_by(source)
                .note(format!(
                    "creating account identity directory {}",
                    parent.display()
                ))
        })?;
        let temporary = parent.join(format!(".account-{}.tmp", std::process::id()));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary).map_err(|source| {
            LauncherError::of(FailureCode::Filesystem)
                .caused_by(source)
                .note(format!(
                    "creating account identity file {}",
                    temporary.display()
                ))
        })?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|source| {
                LauncherError::of(FailureCode::Filesystem)
                    .caused_by(source)
                    .note(format!(
                        "writing account identity file {}",
                        temporary.display()
                    ))
            })?;
        drop(file);
        fs::rename(&temporary, &self.path).map_err(|source| {
            LauncherError::of(FailureCode::Filesystem)
                .caused_by(source)
                .note(format!(
                    "promoting account identity file to {}",
                    self.path.display()
                ))
        })
    }

    pub fn delete(&self) -> Result<(), LauncherError> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(source) => Err(LauncherError::of(FailureCode::Filesystem)
                .caused_by(source)
                .note(format!(
                    "removing account identity file {}",
                    self.path.display()
                ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{IdentityFailure, account_region_from_userinfo};

    #[test]
    fn userinfo_reads_pbe_from_the_active_platform() {
        let bytes = br#"{"sub":"fixture","lol_region":[
            {"cpid":"BR1","active":false},{"cpid":"pbe1","active":true}
        ]}"#;
        let observation = account_region_from_userinfo(bytes, "fixture", Some("PBE1")).unwrap();
        assert_eq!(observation.userinfo_platform.as_deref(), Some("PBE1"));
    }

    #[test]
    fn userinfo_region_is_bound_to_the_id_token_subject_and_platform() {
        let bytes = br#"{"sub":"account-a","lol":{"cpid":"br1"}}"#;
        let observation = account_region_from_userinfo(bytes, "account-a", Some("BR1")).unwrap();
        assert_eq!(observation.id_token_platform.as_deref(), Some("BR1"));
        assert_eq!(observation.userinfo_platform.as_deref(), Some("BR1"));

        assert_eq!(
            account_region_from_userinfo(bytes, "account-b", Some("BR1")),
            Err(IdentityFailure::MissingClaims)
        );
        assert_eq!(
            account_region_from_userinfo(bytes, "account-a", Some("NA1")),
            Err(IdentityFailure::MissingClaims)
        );
    }
}
