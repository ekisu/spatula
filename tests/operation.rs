use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use spatula::auth::{AuthorizationFailure, BrokerFailure};
use spatula::client::{CleanupStatus, ClientError, ClientFailure};
use spatula::error::{FailureCode, LauncherError};
use spatula::operation::{
    CancellationToken, ClientReadiness, OperationAuthorization, OperationAuthorizer,
    OperationPhase, OperationProgress, OperationRequest, OperationRequestError, OperationService,
    OperationSnapshot, OperationTarget, ProgressStage, TargetResolver,
};
use spatula::updater::{
    HealthReport, InstallationHealth, LocalInstallInspection, LocalInstallStatus, ReconcileTimings,
};

struct CancellableTarget;

impl OperationTarget for CancellableTarget {
    fn inspect(
        &self,
        _: &CancellationToken,
        _: &mut dyn FnMut(OperationProgress),
    ) -> Result<HealthReport, LauncherError> {
        unreachable!()
    }

    fn reconcile(
        &self,
        _: &CancellationToken,
        _: &mut dyn FnMut(OperationProgress),
        _: Option<&mut ReconcileTimings>,
    ) -> Result<HealthReport, LauncherError> {
        unreachable!()
    }

    fn verify(
        &self,
        cancellation: &CancellationToken,
        _: &mut dyn FnMut(OperationProgress),
    ) -> Result<HealthReport, LauncherError> {
        while !cancellation.is_cancelled() {
            thread::sleep(Duration::from_millis(5));
        }
        Err(LauncherError::of(FailureCode::Cancelled))
    }
}

struct CancellableResolver;

impl TargetResolver for CancellableResolver {
    fn resolve(
        &self,
        _: &CancellationToken,
        _: &mut dyn FnMut(OperationProgress),
    ) -> Result<Box<dyn OperationTarget>, LauncherError> {
        Ok(Box::new(CancellableTarget))
    }
}

#[test]
fn verify_publishes_progress_and_structured_health() {
    let (service, _, _, _) = service_with(InstallationHealth::Current, []);
    let snapshots = service.subscribe();
    assert_eq!(snapshots.recv().unwrap().phase, OperationPhase::Idle);
    service.request(OperationRequest::Verify).unwrap();

    let mut saw_progress = false;
    loop {
        let snapshot = snapshots.recv_timeout(Duration::from_secs(1)).unwrap();
        saw_progress |= snapshot.progress.is_some_and(|progress| {
            progress.stage == ProgressStage::Inspect
                && progress.total.is_some()
                && progress.total == Some(progress.completed)
        });
        if snapshot.phase == OperationPhase::Completed {
            assert!(!service.is_busy());
            assert_eq!(
                snapshot.health.unwrap().classification,
                InstallationHealth::Current
            );
            break;
        }
    }
    assert!(saw_progress);
}

#[test]
fn busy_request_does_not_replace_the_active_snapshot_and_cancel_propagates() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let authorizer = Arc::new(FakeAuthorizer {
        calls: Arc::clone(&calls),
        issued: Mutex::new(0),
        reveal: false,
    });
    let client = Arc::new(FakeClient {
        calls,
        authorizations: Mutex::new(Vec::new()),
        failures: Mutex::new(VecDeque::new()),
    });
    let service =
        OperationService::with_dependencies(Arc::new(CancellableResolver), authorizer, client);
    let snapshots = service.subscribe();
    snapshots.recv().unwrap();
    service.request(OperationRequest::Verify).unwrap();
    assert!(service.is_busy());

    let active = loop {
        let snapshot = snapshots.recv_timeout(Duration::from_secs(1)).unwrap();
        if snapshot.phase == OperationPhase::VerifyingInstallation {
            break snapshot;
        }
    };
    assert_eq!(active.phase, OperationPhase::VerifyingInstallation);
    assert_eq!(
        service.request(OperationRequest::Run),
        Err(OperationRequestError::Busy)
    );
    assert!(snapshots.try_recv().is_err());

    service.cancel().unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let snapshot = snapshots
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        if snapshot.phase == OperationPhase::Cancelled {
            assert!(!service.is_busy());
            break;
        }
    }
}

#[derive(Clone)]
struct FakeTarget {
    calls: Arc<Mutex<Vec<&'static str>>>,
    health: HealthReport,
}

impl OperationTarget for FakeTarget {
    fn current_release_version(&self) -> Option<&str> {
        Some("rls-current")
    }

    fn local_installation(&self) -> Result<Option<LocalInstallInspection>, LauncherError> {
        Ok(Some(LocalInstallInspection {
            status: LocalInstallStatus::Owned,
            installed_release_version: Some("rls-installed".to_owned()),
        }))
    }

    fn inspect(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<HealthReport, LauncherError> {
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        self.calls.lock().unwrap().push("inspect");
        progress(OperationProgress {
            stage: ProgressStage::Inspect,
            completed: 2,
            total: Some(2),
        });
        Ok(self.health.clone())
    }

    fn reconcile(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
        _timings: Option<&mut ReconcileTimings>,
    ) -> Result<HealthReport, LauncherError> {
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        self.calls.lock().unwrap().push("reconcile");
        progress(OperationProgress {
            stage: ProgressStage::Download,
            completed: 1,
            total: Some(1),
        });
        Ok(self.health.clone())
    }

    fn verify(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<HealthReport, LauncherError> {
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        self.calls.lock().unwrap().push("verify");
        progress(OperationProgress {
            stage: ProgressStage::Inspect,
            completed: 2,
            total: Some(2),
        });
        Ok(self.health.clone())
    }
}

struct FakeResolver(FakeTarget);

impl TargetResolver for FakeResolver {
    fn resolve(
        &self,
        cancellation: &CancellationToken,
        _progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<Box<dyn OperationTarget>, LauncherError> {
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        self.0.calls.lock().unwrap().push("resolve");
        Ok(Box::new(self.0.clone()))
    }
}

struct OfflineResolver;

impl TargetResolver for OfflineResolver {
    fn resolve(
        &self,
        _: &CancellationToken,
        _progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<Box<dyn OperationTarget>, LauncherError> {
        Err(LauncherError::of(FailureCode::RetryableNetwork))
    }
}

struct FakeAuthorizer {
    calls: Arc<Mutex<Vec<&'static str>>>,
    issued: Mutex<usize>,
    reveal: bool,
}

impl OperationAuthorizer for FakeAuthorizer {
    fn authorize(
        &self,
        cancellation: &CancellationToken,
        on_visible: Option<Box<dyn FnOnce() + Send>>,
    ) -> Result<OperationAuthorization, AuthorizationFailure> {
        if cancellation.is_cancelled() {
            return Err(AuthorizationFailure::Cancelled);
        }
        if self.reveal
            && let Some(on_visible) = on_visible
        {
            on_visible();
        }
        self.calls.lock().unwrap().push("authorize");
        let mut issued = self.issued.lock().unwrap();
        *issued += 1;
        Ok(Box::new(*issued))
    }

    fn clear_sign_in_data(&self) -> Result<(), LauncherError> {
        self.calls.lock().unwrap().push("clear_sign_in_data");
        Ok(())
    }
}

struct IdentityAuthorizer;

impl OperationAuthorizer for IdentityAuthorizer {
    fn authorize(
        &self,
        _cancellation: &CancellationToken,
        _on_visible: Option<Box<dyn FnOnce() + Send>>,
    ) -> Result<OperationAuthorization, AuthorizationFailure> {
        Ok(Box::new(1usize))
    }

    fn identity(
        &self,
        _cancellation: &CancellationToken,
    ) -> Result<spatula::auth::AccountIdentity, AuthorizationFailure> {
        Ok(spatula::auth::AccountIdentity {
            account_id: "00000000-0000-4000-8000-000000000001".to_owned(),
            game_name: "Test Player".to_owned(),
            tag_line: "PBE".to_owned(),
        })
    }
}

struct FakeClient {
    calls: Arc<Mutex<Vec<&'static str>>>,
    authorizations: Mutex<Vec<usize>>,
    failures: Mutex<VecDeque<ClientFailure>>,
}

impl ClientReadiness for FakeClient {
    fn launch_and_supervise(
        &self,
        authorization: OperationAuthorization,
        _: &HealthReport,
        cancellation: &CancellationToken,
        supervising: &mut dyn FnMut(OperationProgress),
    ) -> Result<(), ClientError> {
        if cancellation.is_cancelled() {
            return Err(client_error(ClientFailure::Cancelled));
        }
        self.calls.lock().unwrap().push("launch");
        self.authorizations
            .lock()
            .unwrap()
            .push(*authorization.downcast::<usize>().unwrap());
        supervising(OperationProgress {
            stage: ProgressStage::Start,
            completed: 1,
            total: Some(2),
        });
        supervising(OperationProgress {
            stage: ProgressStage::Supervise,
            completed: 3,
            total: Some(3),
        });
        match self.failures.lock().unwrap().pop_front() {
            Some(failure) => Err(client_error(failure)),
            None => Ok(()),
        }
    }
}

fn client_error(failure: ClientFailure) -> ClientError {
    ClientError {
        failure,
        cleanup: CleanupStatus::Succeeded,
    }
}

fn health(classification: InstallationHealth) -> HealthReport {
    HealthReport {
        classification,
        damaged: Vec::new(),
        missing: Vec::new(),
        obsolete: Vec::new(),
    }
}

type TestService = (
    OperationService,
    Arc<Mutex<Vec<&'static str>>>,
    Arc<FakeAuthorizer>,
    Arc<FakeClient>,
);

fn service_with(
    classification: InstallationHealth,
    failures: impl IntoIterator<Item = ClientFailure>,
) -> TestService {
    service_with_options(classification, failures, false)
}

fn service_with_reveal(
    classification: InstallationHealth,
    failures: impl IntoIterator<Item = ClientFailure>,
) -> TestService {
    service_with_options(classification, failures, true)
}

fn service_with_options(
    classification: InstallationHealth,
    failures: impl IntoIterator<Item = ClientFailure>,
    reveal: bool,
) -> TestService {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let resolver = Arc::new(FakeResolver(FakeTarget {
        calls: Arc::clone(&calls),
        health: health(classification),
    }));
    let authorizer = Arc::new(FakeAuthorizer {
        calls: Arc::clone(&calls),
        issued: Mutex::new(0),
        reveal,
    });
    let client = Arc::new(FakeClient {
        calls: Arc::clone(&calls),
        authorizations: Mutex::new(Vec::new()),
        failures: Mutex::new(failures.into_iter().collect()),
    });
    let service = OperationService::with_dependencies(resolver, authorizer.clone(), client.clone());
    (service, calls, authorizer, client)
}

#[test]
fn sign_in_publishes_the_logged_in_account() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let resolver = Arc::new(FakeResolver(FakeTarget {
        calls,
        health: health(InstallationHealth::Current),
    }));
    let client = Arc::new(FakeClient {
        calls: Arc::new(Mutex::new(Vec::new())),
        authorizations: Mutex::new(Vec::new()),
        failures: Mutex::new(VecDeque::new()),
    });
    let service =
        OperationService::with_dependencies(resolver, Arc::new(IdentityAuthorizer), client);

    let snapshots = run_to_terminal(&service, OperationRequest::SignIn);
    let account = snapshots
        .iter()
        .find_map(|snapshot| snapshot.account.clone())
        .expect("sign-in should publish the account identity");
    assert_eq!(account.display_name(), "Test Player#PBE");
}

#[test]
fn clear_sign_in_data_bypasses_target_and_client() {
    let (service, calls, _, _) = service_with(InstallationHealth::Current, []);
    let snapshots = run_to_terminal(&service, OperationRequest::ClearSignInData);

    assert_eq!(*calls.lock().unwrap(), ["clear_sign_in_data"]);
    assert_eq!(snapshots.last().unwrap().phase, OperationPhase::Completed);
    assert!(
        snapshots
            .iter()
            .any(|snapshot| { snapshot.phase == OperationPhase::ClearingSignInData })
    );
}

#[test]
fn sign_in_bypasses_target_and_discards_launch_authorization() {
    let (service, calls, _, client) = service_with(InstallationHealth::Current, []);

    let snapshots = run_to_terminal(&service, OperationRequest::SignIn);

    assert_eq!(*calls.lock().unwrap(), ["authorize"]);
    assert!(client.authorizations.lock().unwrap().is_empty());
    assert_eq!(snapshots.last().unwrap().phase, OperationPhase::Completed);
    assert!(
        snapshots
            .iter()
            .any(|snapshot| snapshot.phase == OperationPhase::AcquiringAuthorization)
    );
}

#[test]
fn sign_in_keeps_determinate_progress_when_the_browser_is_not_revealed() {
    let (service, _, _, _) = service_with(InstallationHealth::Current, []);

    let snapshots = run_to_terminal(&service, OperationRequest::SignIn);

    let authorization = snapshots
        .iter()
        .filter(|snapshot| snapshot.phase == OperationPhase::AcquiringAuthorization)
        .collect::<Vec<_>>();
    assert!(!authorization.is_empty());
    for snapshot in authorization {
        assert!(
            snapshot.progress.is_some(),
            "skipped webview must never show an indeterminate bar"
        );
    }
}

#[test]
fn sign_in_flips_to_indeterminate_when_the_browser_is_revealed() {
    let (service, _, _, _) = service_with_reveal(InstallationHealth::Current, []);

    let snapshots = run_to_terminal(&service, OperationRequest::SignIn);

    let progress = snapshots
        .iter()
        .filter(|snapshot| snapshot.phase == OperationPhase::AcquiringAuthorization)
        .map(|snapshot| snapshot.progress)
        .collect::<Vec<_>>();
    assert!(progress.len() >= 2);
    assert!(
        progress.iter().any(Option::is_some),
        "authorization must start determinate"
    );
    assert!(
        progress.iter().any(Option::is_none),
        "revealed webview must transition to an indeterminate bar"
    );
}

fn run_to_terminal(
    service: &OperationService,
    request: OperationRequest,
) -> Vec<OperationSnapshot> {
    let receiver = service.subscribe();
    receiver.recv().unwrap();
    service.request(request).unwrap();
    let mut snapshots = Vec::new();
    loop {
        let snapshot = receiver.recv_timeout(Duration::from_secs(1)).unwrap();
        let terminal = matches!(
            snapshot.phase,
            OperationPhase::Ready
                | OperationPhase::Completed
                | OperationPhase::Cancelled
                | OperationPhase::Failed
        );
        snapshots.push(snapshot);
        if terminal {
            return snapshots;
        }
    }
}

#[test]
fn run_uses_the_complete_route_and_publishes_phases_progress_and_health() {
    let (service, calls, _, _) = service_with(InstallationHealth::Current, []);
    let snapshots = run_to_terminal(&service, OperationRequest::Run);

    assert_eq!(
        *calls.lock().unwrap(),
        ["resolve", "reconcile", "inspect", "authorize", "launch"]
    );
    let phases = snapshots
        .iter()
        .map(|snapshot| snapshot.phase)
        .collect::<Vec<_>>();
    for phase in [
        OperationPhase::ResolvingTarget,
        OperationPhase::ReconcilingInstallation,
        OperationPhase::VerifyingInstallation,
        OperationPhase::AcquiringAuthorization,
        OperationPhase::StartingClient,
        OperationPhase::SupervisingStartup,
        OperationPhase::Ready,
    ] {
        assert!(phases.contains(&phase), "missing phase {phase:?}");
    }
    assert!(snapshots.iter().any(|snapshot| snapshot.progress.is_some()));
    assert_eq!(
        snapshots
            .last()
            .unwrap()
            .health
            .as_ref()
            .unwrap()
            .classification,
        InstallationHealth::Current
    );
}

#[test]
fn ensure_repair_and_update_share_the_reconcile_route() {
    for request in [
        OperationRequest::Ensure,
        OperationRequest::Repair,
        OperationRequest::Update,
    ] {
        let (service, calls, _, _) = service_with(InstallationHealth::Current, []);
        let snapshots = run_to_terminal(&service, request);
        assert_eq!(*calls.lock().unwrap(), ["resolve", "reconcile"]);
        assert_eq!(snapshots.last().unwrap().phase, OperationPhase::Completed);
    }
}

#[test]
fn verify_resolves_then_deep_verifies_without_reconciling_or_launching() {
    let (service, calls, _, _) = service_with(InstallationHealth::Damaged, []);
    let snapshots = run_to_terminal(&service, OperationRequest::Verify);
    assert_eq!(*calls.lock().unwrap(), ["resolve", "verify"]);
    assert_eq!(
        snapshots
            .last()
            .unwrap()
            .health
            .as_ref()
            .unwrap()
            .classification,
        InstallationHealth::Damaged
    );
}

#[test]
fn inspect_resolves_then_quick_inspects_and_propagates_versions() {
    let (service, calls, authorizer, client) = service_with(InstallationHealth::Outdated, []);
    let snapshots = run_to_terminal(&service, OperationRequest::Inspect);

    assert_eq!(*calls.lock().unwrap(), ["resolve", "inspect"]);
    assert_eq!(*authorizer.issued.lock().unwrap(), 0);
    assert!(client.authorizations.lock().unwrap().is_empty());
    let completed = snapshots.last().unwrap();
    assert_eq!(completed.phase, OperationPhase::Completed);
    assert_eq!(
        completed.current_release_version.as_deref(),
        Some("rls-current")
    );
    assert_eq!(
        completed
            .local_installation
            .as_ref()
            .and_then(|local| local.installed_release_version.as_deref()),
        Some("rls-installed")
    );
}

#[test]
fn failed_remote_inspection_preserves_bootstrapped_local_metadata() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let authorizer = Arc::new(FakeAuthorizer {
        calls: Arc::clone(&calls),
        issued: Mutex::new(0),
        reveal: false,
    });
    let client = Arc::new(FakeClient {
        calls,
        authorizations: Mutex::new(Vec::new()),
        failures: Mutex::new(VecDeque::new()),
    });
    let service = OperationService::with_dependencies_and_local_installation(
        Arc::new(OfflineResolver),
        authorizer,
        client,
        LocalInstallInspection {
            status: LocalInstallStatus::Owned,
            installed_release_version: Some("rls-installed".to_owned()),
        },
    );

    let snapshots = run_to_terminal(&service, OperationRequest::Inspect);
    let failed = snapshots.last().unwrap();
    assert_eq!(failed.phase, OperationPhase::Failed);
    assert_eq!(
        failed.failure,
        Some(LauncherError::of(FailureCode::RetryableNetwork))
    );
    assert_eq!(
        failed
            .local_installation
            .as_ref()
            .and_then(|local| local.installed_release_version.as_deref()),
        Some("rls-installed")
    );
}

#[test]
fn launch_refuses_a_non_current_install_before_authorization() {
    let (service, calls, authorizer, client) = service_with(InstallationHealth::Damaged, []);
    let snapshots = run_to_terminal(&service, OperationRequest::Launch);

    assert_eq!(*calls.lock().unwrap(), ["resolve", "inspect"]);
    assert_eq!(*authorizer.issued.lock().unwrap(), 0);
    assert!(client.authorizations.lock().unwrap().is_empty());
    assert_eq!(
        snapshots.last().unwrap().failure,
        Some(LauncherError::of(FailureCode::InstallationNotCurrent))
    );
}

#[test]
fn authorization_rejection_retries_once_with_fresh_authorization() {
    let (service, calls, authorizer, client) = service_with(
        InstallationHealth::Current,
        [ClientFailure::AuthorizationRejected],
    );
    let snapshots = run_to_terminal(&service, OperationRequest::Launch);

    assert_eq!(
        *calls.lock().unwrap(),
        [
            "resolve",
            "inspect",
            "authorize",
            "launch",
            "authorize",
            "launch"
        ]
    );
    assert_eq!(*authorizer.issued.lock().unwrap(), 2);
    assert_eq!(*client.authorizations.lock().unwrap(), [1, 2]);
    assert_eq!(snapshots.last().unwrap().phase, OperationPhase::Ready);
}

#[test]
fn account_refresh_overlaps_startup_and_closes_before_authorization_retry() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;

    struct ConcurrentLogin {
        identity_started: mpsc::Sender<()>,
        identity_receiver: Mutex<mpsc::Receiver<()>>,
        launch_started: mpsc::Sender<()>,
        launch_receiver: Mutex<mpsc::Receiver<()>>,
        active: AtomicBool,
        overlaps: AtomicUsize,
        issued: AtomicUsize,
        identity_fails: bool,
        cancel_startup: bool,
        cancel_presentation: bool,
    }

    impl OperationAuthorizer for ConcurrentLogin {
        fn authorize(
            &self,
            _: &CancellationToken,
            _: Option<Box<dyn FnOnce() + Send>>,
        ) -> Result<OperationAuthorization, AuthorizationFailure> {
            assert!(!self.active.load(Ordering::SeqCst));
            Ok(Box::new(self.issued.fetch_add(1, Ordering::SeqCst) + 1))
        }

        fn identity(
            &self,
            cancellation: &CancellationToken,
        ) -> Result<spatula::auth::AccountIdentity, AuthorizationFailure> {
            self.active.store(true, Ordering::SeqCst);
            self.identity_started.send(()).unwrap();
            self.launch_receiver
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(2))
                .unwrap();
            self.overlaps.fetch_add(1, Ordering::SeqCst);
            self.active.store(false, Ordering::SeqCst);
            if self.cancel_presentation && self.issued.load(Ordering::SeqCst) == 2 {
                cancellation.cancel();
            }
            if cancellation.is_cancelled() {
                Err(AuthorizationFailure::Cancelled)
            } else if self.identity_fails {
                Err(AuthorizationFailure::TimedOut)
            } else {
                Ok(spatula::auth::AccountIdentity {
                    account_id: "test-account".to_owned(),
                    game_name: "test-player".to_owned(),
                    tag_line: "PBE".to_owned(),
                })
            }
        }
    }

    impl ClientReadiness for ConcurrentLogin {
        fn launch_and_supervise(
            &self,
            authorization: OperationAuthorization,
            _: &HealthReport,
            cancellation: &CancellationToken,
            _: &mut dyn FnMut(OperationProgress),
        ) -> Result<(), ClientError> {
            self.identity_receiver
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(2))
                .unwrap();
            let attempt = *authorization.downcast::<usize>().unwrap();
            if self.cancel_startup && attempt == 2 {
                cancellation.cancel();
            }
            self.launch_started.send(()).unwrap();
            if self.cancel_startup && attempt == 2 {
                Err(ClientError {
                    failure: ClientFailure::Cancelled,
                    cleanup: CleanupStatus::Succeeded,
                })
            } else if attempt == 1 {
                Err(ClientError {
                    failure: ClientFailure::AuthorizationRejected,
                    cleanup: CleanupStatus::NotNeeded,
                })
            } else {
                Ok(())
            }
        }
    }

    for (identity_fails, cancel_startup, cancel_presentation) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let (identity_started, identity_receiver) = mpsc::channel();
        let (launch_started, launch_receiver) = mpsc::channel();
        let login = Arc::new(ConcurrentLogin {
            identity_started,
            identity_receiver: Mutex::new(identity_receiver),
            launch_started,
            launch_receiver: Mutex::new(launch_receiver),
            active: AtomicBool::new(false),
            overlaps: AtomicUsize::new(0),
            issued: AtomicUsize::new(0),
            identity_fails,
            cancel_startup,
            cancel_presentation,
        });
        let resolver = FakeResolver(FakeTarget {
            calls: Arc::default(),
            health: health(InstallationHealth::Current),
        });
        let service =
            OperationService::with_dependencies(Arc::new(resolver), login.clone(), login.clone());
        let snapshots = run_to_terminal(&service, OperationRequest::Run);
        let ready = snapshots.last().unwrap();
        assert_eq!(
            ready.phase,
            if cancel_startup {
                OperationPhase::Cancelled
            } else {
                OperationPhase::Ready
            }
        );
        assert_eq!(ready.account.is_some(), !identity_fails);
        assert_eq!(login.overlaps.load(Ordering::SeqCst), 2);
        assert!(!login.active.load(Ordering::SeqCst));
    }
}

#[test]
fn authorization_rejection_is_retried_only_once() {
    let (service, _, authorizer, client) = service_with(
        InstallationHealth::Current,
        [
            ClientFailure::AuthorizationRejected,
            ClientFailure::AuthorizationRejected,
        ],
    );
    let snapshots = run_to_terminal(&service, OperationRequest::Launch);

    assert_eq!(*authorizer.issued.lock().unwrap(), 2);
    assert_eq!(*client.authorizations.lock().unwrap(), [1, 2]);
    assert_eq!(
        snapshots.last().unwrap().failure,
        Some(LauncherError::of(FailureCode::Authentication))
    );
}

#[test]
fn other_startup_failures_are_not_retried() {
    let (service, _, authorizer, client) =
        service_with(InstallationHealth::Current, [ClientFailure::Timeout]);
    let snapshots = run_to_terminal(&service, OperationRequest::Launch);

    assert_eq!(*authorizer.issued.lock().unwrap(), 1);
    assert_eq!(*client.authorizations.lock().unwrap(), [1]);
    assert_eq!(
        snapshots.last().unwrap().failure,
        Some(LauncherError::of(FailureCode::Startup))
    );
}

struct BlockingAuthorizer;

impl OperationAuthorizer for BlockingAuthorizer {
    fn authorize(
        &self,
        cancellation: &CancellationToken,
        _on_visible: Option<Box<dyn FnOnce() + Send>>,
    ) -> Result<OperationAuthorization, AuthorizationFailure> {
        while !cancellation.is_cancelled() {
            thread::sleep(Duration::from_millis(5));
        }
        Err(AuthorizationFailure::Broker(BrokerFailure::Cancelled))
    }
}

#[test]
fn cancellation_propagates_through_authorization() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let resolver = Arc::new(FakeResolver(FakeTarget {
        calls,
        health: health(InstallationHealth::Current),
    }));
    let client = Arc::new(FakeClient {
        calls: Arc::new(Mutex::new(Vec::new())),
        authorizations: Mutex::new(Vec::new()),
        failures: Mutex::new(VecDeque::new()),
    });
    let service =
        OperationService::with_dependencies(resolver, Arc::new(BlockingAuthorizer), client.clone());
    let receiver = service.subscribe();
    receiver.recv().unwrap();
    service.request(OperationRequest::Launch).unwrap();
    loop {
        if receiver.recv_timeout(Duration::from_secs(1)).unwrap().phase
            == OperationPhase::AcquiringAuthorization
        {
            break;
        }
    }
    service.cancel().unwrap();
    loop {
        let snapshot = receiver.recv_timeout(Duration::from_secs(1)).unwrap();
        if snapshot.phase == OperationPhase::Cancelled {
            break;
        }
    }
    assert!(client.authorizations.lock().unwrap().is_empty());
}
