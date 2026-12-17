use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::Value;
use sha2::{Digest, Sha256};
use spatula::auth::{
    AccountIdentity, AccountIdentityStore, AuthorizationBroker, AuthorizationFailure,
    AuthorizationRequest, BrokerFailure, BrokerRequest, BrowserProfileTransaction, CallbackFailure,
    CallbackNavigation, OpaqueBrowserProfile, ProfileFailure, acquire_authorization,
};
use spatula::operation::CancellationToken;
use tempfile::TempDir;
use url::Url;

fn query(url: &str) -> HashMap<String, String> {
    Url::parse(url)
        .unwrap()
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect()
}

fn valid_callback(request: &AuthorizationRequest, code: &str) -> CallbackNavigation {
    let state = query(request.authorization_url().as_str())["state"].clone();
    CallbackNavigation::new(
        format!(
            "http://localhost/redirect?code={code}&state={state}&iss=https%3A%2F%2Fauth.riotgames.com"
        ),
        "localhost".to_string(),
    )
}

#[test]
fn fresh_request_uses_the_exact_client_callback_scope_and_s256() {
    let first = AuthorizationRequest::fresh().unwrap();
    let second = AuthorizationRequest::fresh().unwrap();
    let first_query = query(first.authorization_url().as_str());
    let second_query = query(second.authorization_url().as_str());

    let authorization_url = Url::parse(first.authorization_url().as_str()).unwrap();
    assert_eq!(authorization_url.scheme(), "https");
    assert_eq!(authorization_url.host_str(), Some("auth.riotgames.com"));
    assert_eq!(authorization_url.path(), "/authorize");
    assert_eq!(first_query["client_id"], "teamfighttactics-client");
    assert_eq!(first_query["redirect_uri"], "http://localhost/redirect");
    assert_eq!(first_query["response_type"], "code");
    assert_eq!(
        first_query["scope"],
        "openid offline_access lol ban profile email phone account"
    );
    assert_eq!(first_query["code_challenge_method"], "S256");
    assert_eq!(first_query["code_challenge"].len(), 43);
    assert_ne!(first_query["state"], second_query["state"]);
    assert_ne!(
        first_query["code_challenge"],
        second_query["code_challenge"]
    );
}

#[test]
fn callback_produces_a_padded_standard_base64_one_use_key() {
    let request = AuthorizationRequest::fresh().unwrap();
    let challenge = query(request.authorization_url().as_str())["code_challenge"].clone();
    let callback = valid_callback(&request, "one-use-code");
    let key = request.complete(callback).unwrap();
    let decoded = STANDARD.decode(key.expose_secret()).unwrap();
    let payload: Value = serde_json::from_slice(&decoded).unwrap();
    let verifier = payload["code_verifier"].as_str().unwrap();

    assert_eq!(payload["code"], "one-use-code");
    assert_eq!(key.expose_secret().len() % 4, 0);
    assert_eq!(
        URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())),
        challenge
    );
}

#[test]
fn callback_rejects_every_untrusted_or_ambiguous_input() {
    let cases = [
        (
            "https://localhost/redirect?state={state}&code=x",
            "localhost",
            CallbackFailure::UnexpectedTarget,
        ),
        (
            "http://localhost:80/redirect?state={state}&code=x",
            "localhost",
            CallbackFailure::UnexpectedTarget,
        ),
        (
            "http://localhost/wrong?state={state}&code=x",
            "localhost",
            CallbackFailure::UnexpectedTarget,
        ),
        (
            "http://localhost/redirect?state={state}&code=x",
            "127.0.0.1",
            CallbackFailure::UnexpectedTarget,
        ),
        (
            "http://localhost/redirect?state=wrong&code=x",
            "localhost",
            CallbackFailure::StateMismatch,
        ),
        (
            "http://localhost/redirect?state={state}&error=denied&code=x",
            "localhost",
            CallbackFailure::AuthorizationDenied,
        ),
        (
            "http://localhost/redirect?state={state}&iss=https%3A%2F%2Fevil.invalid&code=x",
            "localhost",
            CallbackFailure::UnexpectedIssuer,
        ),
        (
            "http://localhost/redirect?state={state}",
            "localhost",
            CallbackFailure::MissingCode,
        ),
        (
            "http://localhost/redirect?state={state}&code=",
            "localhost",
            CallbackFailure::MissingCode,
        ),
        (
            "http://localhost/redirect?state={state}&state={state}&code=x",
            "localhost",
            CallbackFailure::AmbiguousParameters,
        ),
        (
            "http://localhost/redirect?state={state}&code=x&code=y",
            "localhost",
            CallbackFailure::AmbiguousParameters,
        ),
    ];

    for (uri, host, expected) in cases {
        let request = AuthorizationRequest::fresh().unwrap();
        let state = query(request.authorization_url().as_str())["state"].clone();
        let callback = CallbackNavigation::new(uri.replace("{state}", &state), host.to_string());
        assert!(matches!(request.complete(callback), Err(failure) if failure == expected));
    }
}

struct SuccessfulBroker;

impl AuthorizationBroker for SuccessfulBroker {
    fn authorize(
        &self,
        request: BrokerRequest<'_>,
        cancellation: &CancellationToken,
    ) -> Result<CallbackNavigation, BrokerFailure> {
        assert!(!cancellation.is_cancelled());
        assert_eq!(request.callback_uri(), "http://localhost/redirect");
        assert!(request.deadline() > std::time::Instant::now());
        let state = query(request.authorization_url().as_str())["state"].clone();
        Ok(CallbackNavigation::new(
            format!("http://localhost/redirect?state={state}&code=fresh"),
            "localhost".to_string(),
        ))
    }
}

#[test]
fn broker_flow_is_composable_and_profile_data_is_cleared_whole() {
    let temporary = TempDir::new().unwrap();
    let profile_path = temporary.path().join("browser-profile");
    let profile =
        OpaqueBrowserProfile::new(&profile_path, &[temporary.path().join("config")]).unwrap();
    let cancellation = CancellationToken::new();

    let key = acquire_authorization(
        &SuccessfulBroker,
        &profile,
        Duration::from_secs(1),
        &cancellation,
        None,
    )
    .unwrap();
    assert!(!key.expose_secret().is_empty());
    assert!(profile_path.is_dir());
    std::fs::write(profile_path.join("opaque-browser-data"), b"do not inspect").unwrap();
    profile.clear_after_close().unwrap();
    assert!(!profile_path.exists());
}

struct BlockingBroker(Arc<(Mutex<bool>, Condvar)>);

impl AuthorizationBroker for BlockingBroker {
    fn authorize(
        &self,
        _: BrokerRequest<'_>,
        cancellation: &CancellationToken,
    ) -> Result<CallbackNavigation, BrokerFailure> {
        let (lock, condition) = &*self.0;
        *lock.lock().unwrap() = true;
        condition.notify_all();
        while !cancellation.is_cancelled() {
            thread::sleep(Duration::from_millis(2));
        }
        Err(BrokerFailure::Cancelled)
    }
}

#[test]
fn profile_cannot_be_cleared_until_the_browser_has_closed() {
    let temporary = TempDir::new().unwrap();
    let profile =
        Arc::new(OpaqueBrowserProfile::new(temporary.path().join("profile"), &[]).unwrap());
    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let cancellation = CancellationToken::new();
    let worker_profile = Arc::clone(&profile);
    let worker_entered = Arc::clone(&entered);
    let worker_cancellation = cancellation.clone();
    let worker = thread::spawn(move || {
        acquire_authorization(
            &BlockingBroker(worker_entered),
            &worker_profile,
            Duration::from_secs(1),
            &worker_cancellation,
            None,
        )
    });

    let (lock, condition) = &*entered;
    let _ready = condition
        .wait_while(lock.lock().unwrap(), |ready| !*ready)
        .unwrap();
    assert_eq!(profile.clear_after_close(), Err(ProfileFailure::InUse));
    cancellation.cancel();
    assert!(matches!(
        worker.join().unwrap(),
        Err(AuthorizationFailure::Cancelled)
    ));
    profile.clear_after_close().unwrap();
}

#[test]
fn broker_flow_honors_preflight_cancellation_and_a_bounded_deadline() {
    let temporary = TempDir::new().unwrap();
    let profile = OpaqueBrowserProfile::new(temporary.path().join("profile"), &[]).unwrap();
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    assert!(matches!(
        acquire_authorization(
            &SuccessfulBroker,
            &profile,
            Duration::from_secs(1),
            &cancellation,
            None,
        ),
        Err(AuthorizationFailure::Cancelled)
    ));
    assert!(matches!(
        acquire_authorization(
            &SuccessfulBroker,
            &profile,
            Duration::ZERO,
            &CancellationToken::new(),
            None,
        ),
        Err(AuthorizationFailure::TimedOut)
    ));
}

#[test]
fn profile_must_be_absolute_and_isolated_from_other_launcher_state() {
    let temporary = TempDir::new().unwrap();
    let config = temporary.path().join("config");
    assert!(matches!(
        OpaqueBrowserProfile::new("relative", std::slice::from_ref(&config)),
        Err(ProfileFailure::UnsafePath)
    ));
    assert!(matches!(
        OpaqueBrowserProfile::new(config.join("browser"), std::slice::from_ref(&config)),
        Err(ProfileFailure::UnsafePath)
    ));
}

#[cfg(unix)]
#[test]
fn persisted_account_identity_is_private_and_deletable() {
    use std::os::unix::fs::PermissionsExt;

    let temporary = TempDir::new().unwrap();
    let path = temporary.path().join("account.json");
    let store = AccountIdentityStore::new(&path);
    let identity = AccountIdentity {
        account_id: "00000000-0000-4000-8000-000000000001".to_owned(),
        game_name: "Test Player".to_owned(),
        tag_line: "PBE".to_owned(),
    };

    store.save(&identity).unwrap();

    assert_eq!(store.load(), Some(identity));
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    store.delete().unwrap();
    assert!(!path.exists());
}

fn transaction_fixture() -> (TempDir, BrowserProfileTransaction) {
    let temporary = TempDir::new().unwrap();
    let root = temporary.path().join("data");
    let transaction = BrowserProfileTransaction::new(
        root.join("auth-profile"),
        root.join("auth-profile.pending"),
        root.join("auth-profile.previous"),
        &[root.join("config")],
    )
    .unwrap();
    (temporary, transaction)
}

#[test]
fn pending_profile_discard_leaves_the_active_profile_untouched() {
    let (_temporary, transaction) = transaction_fixture();
    std::fs::create_dir_all(transaction.active_path()).unwrap();
    std::fs::create_dir_all(transaction.pending_path()).unwrap();
    std::fs::write(transaction.active_path().join("active"), b"old").unwrap();
    std::fs::write(transaction.pending_path().join("pending"), b"new").unwrap();

    transaction.discard_pending().unwrap();

    assert!(!transaction.pending_path().exists());
    assert!(transaction.active_path().join("active").is_file());
    assert!(!transaction.active_path().join("pending").exists());
}

#[test]
fn logout_clears_active_pending_and_previous_profiles_together() {
    let (_temporary, transaction) = transaction_fixture();
    for path in [
        transaction.active_path(),
        transaction.pending_path(),
        transaction.previous_path(),
    ] {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join("opaque"), b"data").unwrap();
    }

    transaction.clear_all().unwrap();

    assert!(!transaction.active_path().exists());
    assert!(!transaction.pending_path().exists());
    assert!(!transaction.previous_path().exists());
}

#[test]
fn profile_promotion_swaps_directories_and_rolls_back_before_finalize() {
    let (_temporary, transaction) = transaction_fixture();
    std::fs::create_dir_all(transaction.active_path()).unwrap();
    std::fs::create_dir_all(transaction.pending_path()).unwrap();
    std::fs::write(transaction.active_path().join("old"), b"old").unwrap();
    std::fs::write(transaction.pending_path().join("new"), b"new").unwrap();

    transaction.promote_pending().unwrap();
    assert!(transaction.active_path().join("new").is_file());
    assert!(transaction.previous_path().join("old").is_file());
    assert!(!transaction.pending_path().exists());

    transaction.rollback_promotion().unwrap();
    assert!(transaction.active_path().join("old").is_file());
    assert!(!transaction.previous_path().exists());
    assert!(!transaction.pending_path().exists());

    std::fs::create_dir_all(transaction.pending_path()).unwrap();
    std::fs::write(transaction.pending_path().join("new"), b"new").unwrap();
    transaction.promote_pending().unwrap();
    transaction.finalize_promotion().unwrap();
    assert!(transaction.active_path().join("new").is_file());
    assert!(!transaction.previous_path().exists());
}

#[test]
fn recovery_restores_parked_profile_or_cleans_committed_leftovers() {
    let (_temporary, transaction) = transaction_fixture();
    std::fs::create_dir_all(transaction.previous_path()).unwrap();
    std::fs::create_dir_all(transaction.pending_path()).unwrap();
    std::fs::write(transaction.previous_path().join("old"), b"old").unwrap();
    std::fs::write(transaction.pending_path().join("new"), b"new").unwrap();

    transaction.recover().unwrap();
    assert!(transaction.active_path().join("old").is_file());
    assert!(!transaction.previous_path().exists());
    assert!(!transaction.pending_path().exists());

    std::fs::create_dir_all(transaction.active_path()).unwrap();
    std::fs::write(transaction.active_path().join("new"), b"new").unwrap();
    std::fs::create_dir_all(transaction.previous_path()).unwrap();
    std::fs::write(transaction.previous_path().join("old"), b"old").unwrap();
    std::fs::create_dir_all(transaction.pending_path()).unwrap();
    transaction.recover().unwrap();
    assert!(transaction.active_path().join("new").is_file());
    assert!(!transaction.previous_path().exists());
    assert!(!transaction.pending_path().exists());
}

#[cfg(unix)]
#[test]
fn profile_transaction_rejects_overlapping_or_symlinked_directories() {
    let temporary = TempDir::new().unwrap();
    let active = temporary.path().join("auth-profile");
    assert!(matches!(
        BrowserProfileTransaction::new(
            &active,
            &active,
            temporary.path().join("auth-profile.previous"),
            &[]
        ),
        Err(ProfileFailure::UnsafePath)
    ));
    std::fs::create_dir_all(&active).unwrap();
    let pending = temporary.path().join("auth-profile.pending");
    std::os::unix::fs::symlink(&active, &pending).unwrap();
    let transaction = BrowserProfileTransaction::new(
        &active,
        &pending,
        temporary.path().join("auth-profile.previous"),
        &[],
    )
    .unwrap();
    assert!(matches!(
        transaction.recover(),
        Err(ProfileFailure::UnsafePath)
    ));
}
