use super::identity::IdentityRequest;
use super::{
    AuthorizationBroker, BrokerFailure, BrokerRequest, CallbackNavigation, IdentityFailure,
    OpaqueBrowserProfile, acquire_identity_credentials,
};
use crate::operation::CancellationToken;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use std::collections::HashMap;
use std::time::Duration;
use tempfile::TempDir;
use url::Url;

fn query(url: &str) -> HashMap<String, String> {
    Url::parse(url)
        .unwrap()
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect()
}

fn id_token(nonce: &str, sub: &str) -> String {
    let payload = serde_json::json!({
        "iss": "https://auth.riotgames.com",
        "aud": "lol",
        "nonce": nonce,
        "sub": sub,
        "acct": {
            "game_name": "Test Player",
            "tag_line": "PBE",
        },
    });
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
    format!("{header}.{payload}.unused-signature")
}

fn fragment_callback(request: &IdentityRequest, id_token: &str) -> CallbackNavigation {
    let state = query(request.authorization_url().as_str())["state"].clone();
    CallbackNavigation::new(
        format!("http://localhost/redirect#id_token={id_token}&state={state}&access_token=fixture"),
        "localhost".to_string(),
    )
}

#[test]
fn identity_request_uses_the_lol_client_implicit_flow() {
    let request = IdentityRequest::fresh().unwrap();
    let url = Url::parse(request.authorization_url().as_str()).unwrap();
    let params = query(request.authorization_url().as_str());
    assert_eq!(url.scheme(), "https");
    assert_eq!(url.host_str(), Some("auth.riotgames.com"));
    assert_eq!(url.path(), "/authorize");
    assert_eq!(params["client_id"], "lol");
    assert_eq!(params["redirect_uri"], "http://localhost/redirect");
    assert_eq!(params["response_type"], "token id_token");
    assert_eq!(
        params["scope"],
        "account lol_region openid lol summoner offline_access ban"
    );
    assert!(!params["nonce"].is_empty());
    assert!(!params["state"].is_empty());
}

#[test]
fn identity_completes_from_the_fragment_id_token() {
    let request = IdentityRequest::fresh().unwrap();
    let nonce = query(request.authorization_url().as_str())["nonce"].clone();
    let callback = fragment_callback(
        &request,
        &id_token(&nonce, "00000000-0000-4000-8000-000000000001"),
    );
    let identity = request.complete(callback).unwrap().into_identity();
    assert_eq!(identity.account_id, "00000000-0000-4000-8000-000000000001");
    assert_eq!(identity.game_name, "Test Player");
    assert_eq!(identity.tag_line, "PBE");
    assert_eq!(identity.display_name(), "Test Player#PBE");
}

#[test]
fn identity_rejects_every_untrusted_or_ambiguous_callback() {
    let cases: Vec<(String, IdentityFailure)> = vec![
        (
            "http://localhost/redirect#id_token=x".to_owned(),
            IdentityFailure::StateMismatch,
        ),
        (
            "http://localhost/redirect?code=x#id_token=x&state={state}".to_owned(),
            IdentityFailure::UnexpectedTarget,
        ),
        (
            "http://localhost/redirect#error=denied&state={state}".to_owned(),
            IdentityFailure::AuthorizationDenied,
        ),
        (
            "http://localhost/redirect#state={state}".to_owned(),
            IdentityFailure::MissingIdToken,
        ),
        (
            "http://localhost/redirect#id_token={id_token}&state={state}".to_owned(),
            IdentityFailure::NonceMismatch,
        ),
        (
            "http://localhost/redirect#id_token=not-a-jwt&state={state}".to_owned(),
            IdentityFailure::InvalidIdToken,
        ),
    ];
    for (template, expected) in cases {
        let request = IdentityRequest::fresh().unwrap();
        let state = query(request.authorization_url().as_str())["state"].clone();
        let nonce = query(request.authorization_url().as_str())["nonce"].clone();
        let uri = template
            .replace("{state}", &state)
            .replace("{id_token}", &id_token("wrong-nonce", "sub"));
        let callback = CallbackNavigation::new(uri.clone(), "localhost".to_string());
        let actual = request.complete(callback).err();
        assert!(
            actual == Some(expected),
            "case {uri:?} produced {actual:?}, expected {expected:?} (nonce {nonce})"
        );
    }
}

#[test]
fn identity_requires_exactly_one_nonempty_access_token() {
    for suffix in ["", "&access_token=", "&access_token=a&access_token=b"] {
        let request = IdentityRequest::fresh().unwrap();
        let params = query(request.authorization_url().as_str());
        let token = id_token(&params["nonce"], "fixture");
        let state = &params["state"];
        let callback = CallbackNavigation::new(
            format!("http://localhost/redirect#id_token={token}&state={state}{suffix}"),
            "localhost".to_owned(),
        );
        assert!(matches!(
            request.complete(callback),
            Err(IdentityFailure::MissingClaims)
        ));
    }
}

struct IdentityBroker(bool);

impl AuthorizationBroker for IdentityBroker {
    fn authorize(
        &self,
        request: BrokerRequest<'_>,
        cancellation: &CancellationToken,
    ) -> Result<CallbackNavigation, BrokerFailure> {
        assert!(!cancellation.is_cancelled());
        assert_eq!(request.is_interactive(), self.0);
        let state = query(request.authorization_url().as_str())["state"].clone();
        let nonce = query(request.authorization_url().as_str())["nonce"].clone();
        let token = id_token(&nonce, "00000000-0000-4000-8000-000000000001");
        Ok(CallbackNavigation::new(
            format!(
                "http://localhost/redirect#id_token={token}&state={state}&access_token=fixture"
            ),
            "localhost".to_string(),
        ))
    }
}

#[test]
fn identity_probe_respects_interactive_and_silent_modes() {
    let temporary = TempDir::new().unwrap();
    let profile = OpaqueBrowserProfile::new(temporary.path().join("profile"), &[]).unwrap();
    let cancellation = CancellationToken::new();
    for interactive in [false, true] {
        let credentials = acquire_identity_credentials(
            &IdentityBroker(interactive),
            &profile,
            Duration::from_secs(1),
            &cancellation,
            interactive,
        )
        .unwrap();
        assert_eq!(credentials.identity().display_name(), "Test Player#PBE");
        assert_eq!(credentials.access_token(), "fixture");
    }
}
