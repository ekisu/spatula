use std::time::{Duration, Instant};

use crate::auth::{AccountIdentity, AccountRegionObservation};
use crate::channel::{LiveRegion, ReleaseTrack, TftChannel};
use crate::config::{
    ConfigurationSource, FilePreferencesStore, PreferencesFailure, PreferencesStore, RuntimeConfig,
};
use crate::error::LauncherError;
use crate::operation::{
    CancellationToken, OperationId, OperationPhase, OperationRequest, OperationService,
    OperationSnapshot,
};
use crate::services::{
    build_account_operation_service, probe_account, probe_account_silent,
    release_track_from_observation,
};
use crate::updater::{LocalInstallStatus, inspect_local_install_for};

use super::model::{AppModel, ClientStatus};
use super::state::{BootstrapFailure, RegionNotice};

pub trait SilentStartupBackend: Send + Sync {
    fn probe_account_silent(
        &self,
        config: &RuntimeConfig,
        cancellation: &CancellationToken,
    ) -> Result<(AccountIdentity, AccountRegionObservation), LauncherError>;

    fn build_operation_service(
        &self,
        config: &RuntimeConfig,
        track: ReleaseTrack,
        confirmed_account: Option<AccountIdentity>,
    ) -> Result<OperationService, LauncherError>;

    fn save_preferences(&self, config: &RuntimeConfig) -> Result<(), PreferencesFailure>;
}

pub(crate) struct ProductionStartupBackend {
    pub(crate) interactive: bool,
}

impl SilentStartupBackend for ProductionStartupBackend {
    fn probe_account_silent(
        &self,
        config: &RuntimeConfig,
        cancellation: &CancellationToken,
    ) -> Result<(AccountIdentity, AccountRegionObservation), LauncherError> {
        if self.interactive {
            probe_account(config, cancellation)
        } else {
            probe_account_silent(config, cancellation)
        }
    }

    fn build_operation_service(
        &self,
        config: &RuntimeConfig,
        track: ReleaseTrack,
        confirmed_account: Option<AccountIdentity>,
    ) -> Result<OperationService, LauncherError> {
        match confirmed_account {
            Some(identity) => build_account_operation_service(config, track, identity),
            None => crate::services::build_operation_service_for_track(config, track),
        }
    }

    fn save_preferences(&self, config: &RuntimeConfig) -> Result<(), PreferencesFailure> {
        if config.source == ConfigurationSource::PersistedPreferences {
            FilePreferencesStore::production()?.save(&config.preferences)?;
        }
        Ok(())
    }
}

pub struct StartupReady {
    pub config: RuntimeConfig,
    pub operation: OperationService,
    pub inspect_operation_id: Option<OperationId>,
}

pub enum SilentStartupOutcome {
    Ready(StartupReady),
    RegionMismatch(RegionNotice),
    Cancelled,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct StartupReadyTimings {
    pub total: Duration,
    pub account_setup: Duration,
    pub inspect_wait: Duration,
    pub resolving_elapsed: Option<Duration>,
    pub verifying_elapsed: Option<Duration>,
    pub final_snapshot: OperationSnapshot,
    pub client_status: ClientStatus,
}

pub(crate) fn live_region_mismatch(
    track: ReleaseTrack,
    installed: Option<LiveRegion>,
) -> Option<RegionNotice> {
    let account = track.live_region()?;
    let installed = installed?;
    (account != installed).then_some(RegionNotice { account, installed })
}

pub fn run_silent_startup(
    config: RuntimeConfig,
    backend: &dyn SilentStartupBackend,
    cancellation: &CancellationToken,
) -> SilentStartupOutcome {
    run_account_startup(config, backend, cancellation, false)
}

struct SpeculativeInspect {
    service: OperationService,
    snapshots: std::sync::mpsc::Receiver<OperationSnapshot>,
    op_id: OperationId,
}

impl SpeculativeInspect {
    fn abort(self) {
        let _ = self.service.cancel();
        drop(self.snapshots);
        drop(self.service);
    }

    fn wait_completed(
        self,
        cancellation: &CancellationToken,
    ) -> Result<Option<OperationSnapshot>, ()> {
        loop {
            if cancellation.is_cancelled() {
                self.abort();
                return Err(());
            }
            match self.snapshots.recv_timeout(Duration::from_millis(15)) {
                Ok(snapshot) => {
                    if snapshot.operation_id != Some(self.op_id) {
                        continue;
                    }
                    match snapshot.phase {
                        OperationPhase::Completed if snapshot.health.is_some() => {
                            drop(self.snapshots);
                            drop(self.service);
                            return Ok(Some(snapshot));
                        }
                        OperationPhase::Completed
                        | OperationPhase::Ready
                        | OperationPhase::Failed
                        | OperationPhase::Cancelled => {
                            drop(self.snapshots);
                            drop(self.service);
                            return Ok(None);
                        }
                        _ => {}
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    drop(self.snapshots);
                    drop(self.service);
                    return Ok(None);
                }
            }
        }
    }
}

fn speculative_track_for(config: &RuntimeConfig) -> Option<ReleaseTrack> {
    match (
        config.preferences.channel(),
        config.preferences.live_region(),
    ) {
        (TftChannel::Pbe, _) => Some(ReleaseTrack::pbe()),
        (TftChannel::Live, Some(region)) => Some(ReleaseTrack::live(region)),
        (TftChannel::Live, None) => None,
    }
}

pub(crate) fn run_account_startup(
    config: RuntimeConfig,
    backend: &dyn SilentStartupBackend,
    cancellation: &CancellationToken,
    interactive: bool,
) -> SilentStartupOutcome {
    let persisted_track = (!interactive)
        .then(|| speculative_track_for(&config))
        .flatten();
    let (observed, speculative) = std::thread::scope(|scope| {
        let spec_handle = persisted_track.map(|track| {
            let config_ref = &config;
            scope.spawn(move || {
                if cancellation.is_cancelled() {
                    return None;
                }
                let service = backend
                    .build_operation_service(config_ref, track, None)
                    .ok()?;
                if cancellation.is_cancelled() {
                    return None;
                }
                let snapshots = service.subscribe();
                let op_id = service.request(OperationRequest::Inspect).ok()?;
                Some(SpeculativeInspect {
                    service,
                    snapshots,
                    op_id,
                })
            })
        });
        let observed = backend.probe_account_silent(&config, cancellation);
        let speculative = spec_handle.and_then(|handle| handle.join().ok().flatten());
        (observed, speculative)
    });

    let abort_speculative = |spec: Option<SpeculativeInspect>| {
        if let Some(spec) = spec {
            spec.abort();
        }
    };

    if cancellation.is_cancelled() {
        abort_speculative(speculative);
        return SilentStartupOutcome::Cancelled;
    }
    let (identity, observation) = match observed {
        Ok(value) => value,
        Err(error) => {
            abort_speculative(speculative);
            log::debug!(
                "account probe (interactive={interactive}) failed: {}",
                error.code()
            );
            return SilentStartupOutcome::Failed(
                "Could not confirm your Riot account. Try again or switch accounts.".to_owned(),
            );
        }
    };
    let Ok(track) = release_track_from_observation(&observation) else {
        abort_speculative(speculative);
        return SilentStartupOutcome::Failed(
            "Could not determine whether this Riot account uses PBE or Live.".to_owned(),
        );
    };
    if let Some(notice) = live_region_mismatch(track, config.preferences.live_region()) {
        let root = config.launcher_paths_for(TftChannel::Live).managed_root;
        match inspect_local_install_for(&root, ReleaseTrack::live(notice.installed)) {
            Ok(local) if local.status == LocalInstallStatus::Absent => {}
            Ok(_) if config.source == ConfigurationSource::Environment => {
                abort_speculative(speculative);
                return SilentStartupOutcome::Failed(
                    "This Live region needs another install location. Check the environment configuration."
                        .to_owned(),
                );
            }
            Ok(_) => {
                abort_speculative(speculative);
                return SilentStartupOutcome::RegionMismatch(notice);
            }
            Err(failure) => {
                abort_speculative(speculative);
                return SilentStartupOutcome::Failed(BootstrapFailure::Runtime(failure).message());
            }
        }
    }
    let matching_speculative = if persisted_track == Some(track) {
        speculative
    } else {
        abort_speculative(speculative);
        None
    };
    match prepare_account_runtime(config, track, identity.clone(), backend) {
        Ok((config, operation)) => {
            if let Some(spec) = matching_speculative {
                match spec.wait_completed(cancellation) {
                    Ok(Some(mut completed)) => {
                        completed.operation_id = None;
                        completed.account = Some(identity);
                        operation.seed_completed_snapshot(completed);
                    }
                    Ok(None) => {}
                    Err(()) => return SilentStartupOutcome::Cancelled,
                }
            }
            SilentStartupOutcome::Ready(StartupReady {
                config,
                operation,
                inspect_operation_id: None,
            })
        }
        Err(failure) => {
            abort_speculative(matching_speculative);
            SilentStartupOutcome::Failed(failure.message())
        }
    }
}

fn prepare_account_runtime(
    current: RuntimeConfig,
    track: ReleaseTrack,
    identity: AccountIdentity,
    backend: &dyn SilentStartupBackend,
) -> Result<(RuntimeConfig, OperationService), BootstrapFailure> {
    let preferences = current
        .preferences
        .clone()
        .with_selection(
            track.channel(),
            track.live_region().or(current.preferences.live_region()),
        )
        .map_err(BootstrapFailure::Preferences)?;
    let config = RuntimeConfig::new(current.source, preferences, current.capabilities)
        .map_err(BootstrapFailure::Preferences)?;
    let operation = backend
        .build_operation_service(&config, track, Some(identity))
        .map_err(BootstrapFailure::Runtime)?;
    backend
        .save_preferences(&config)
        .map_err(BootstrapFailure::Preferences)?;
    Ok((config, operation))
}

/// Drives the full desktop silent-startup flow through `OperationRequest::Inspect`
/// until the launcher reaches a terminal snapshot (expected `ClientStatus::Ready`
/// for a current warm installation).
pub fn run_silent_startup_to_ready(
    config: RuntimeConfig,
    backend: &dyn SilentStartupBackend,
    cancellation: &CancellationToken,
) -> Result<StartupReadyTimings, String> {
    let started = Instant::now();
    let ready = match run_silent_startup(config, backend, cancellation) {
        SilentStartupOutcome::Ready(ready) => ready,
        SilentStartupOutcome::RegionMismatch(_) => return Err("region mismatch".to_owned()),
        SilentStartupOutcome::Cancelled => return Err("cancelled".to_owned()),
        SilentStartupOutcome::Failed(message) => return Err(message),
    };
    let account_setup = started.elapsed();
    let inspect_started = Instant::now();
    let track = ready.config.preferences.release_track();
    let snapshots = ready.operation.subscribe();
    let initial = snapshots
        .recv()
        .map_err(|_| "operation service closed before initial snapshot".to_owned())?;

    if initial.phase == OperationPhase::Completed && initial.health.is_some() {
        let model = AppModel::from_snapshot_for(initial.clone(), track);
        return Ok(StartupReadyTimings {
            total: started.elapsed(),
            account_setup,
            inspect_wait: inspect_started.elapsed(),
            resolving_elapsed: None,
            verifying_elapsed: None,
            final_snapshot: initial,
            client_status: model.client_status,
        });
    }

    let op_id = match ready.inspect_operation_id {
        Some(id) => id,
        None => ready
            .operation
            .request(OperationRequest::Inspect)
            .map_err(|err| format!("failed to start Inspect: {err:?}"))?,
    };

    let mut resolving_started: Option<Instant> = None;
    let mut verifying_started: Option<Instant> = None;
    let mut resolving_elapsed: Option<Duration> = None;
    let mut verifying_elapsed: Option<Duration> = None;

    loop {
        let snapshot = snapshots
            .recv()
            .map_err(|_| "operation service closed before Inspect completed".to_owned())?;
        if snapshot.operation_id != Some(op_id) {
            continue;
        }
        match snapshot.phase {
            OperationPhase::ResolvingTarget => {
                resolving_started.get_or_insert_with(Instant::now);
            }
            OperationPhase::VerifyingInstallation => {
                if let Some(t) = resolving_started.take() {
                    resolving_elapsed = Some(t.elapsed());
                }
                verifying_started.get_or_insert_with(Instant::now);
            }
            OperationPhase::Completed | OperationPhase::Ready => {
                if let Some(t) = verifying_started.take() {
                    verifying_elapsed = Some(t.elapsed());
                }
                let model = AppModel::from_snapshot_for(snapshot.clone(), track);
                return Ok(StartupReadyTimings {
                    total: started.elapsed(),
                    account_setup,
                    inspect_wait: inspect_started.elapsed(),
                    resolving_elapsed,
                    verifying_elapsed,
                    final_snapshot: snapshot,
                    client_status: model.client_status,
                });
            }
            OperationPhase::Cancelled => return Err("Inspect cancelled".to_owned()),
            OperationPhase::Failed => {
                return Err(format!("Inspect failed: {:?}", snapshot.failure));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::thread;

    use crate::auth::AuthorizationFailure;
    use crate::client::ClientError;
    use crate::config::{CapabilitySources, LauncherPreferences};
    use crate::error::FailureCode;
    use crate::operation::{
        ClientReadiness, OperationAuthorization, OperationAuthorizer, OperationProgress,
        OperationTarget, TargetResolver,
    };
    use crate::updater::{
        HealthReport, InstallationHealth, LocalInstallInspection, ReconcileTimings,
    };

    use super::*;

    struct TestTarget {
        version: String,
    }

    impl OperationTarget for TestTarget {
        fn current_release_version(&self) -> Option<&str> {
            Some(&self.version)
        }

        fn local_installation(&self) -> Result<Option<LocalInstallInspection>, LauncherError> {
            Ok(Some(LocalInstallInspection {
                status: LocalInstallStatus::Owned,
                installed_release_version: Some(self.version.clone()),
            }))
        }

        fn inspect(
            &self,
            _cancellation: &CancellationToken,
            _progress: &mut dyn FnMut(OperationProgress),
        ) -> Result<HealthReport, LauncherError> {
            Ok(HealthReport {
                classification: InstallationHealth::Current,
                damaged: Vec::new(),
                missing: Vec::new(),
                obsolete: Vec::new(),
            })
        }

        fn reconcile(
            &self,
            _download_workers: usize,
            _cancellation: &CancellationToken,
            _progress: &mut dyn FnMut(OperationProgress),
            _timings: Option<&mut ReconcileTimings>,
        ) -> Result<HealthReport, LauncherError> {
            Err(LauncherError::of(FailureCode::MissingPrerequisite))
        }
    }

    struct CountingResolver {
        track: ReleaseTrack,
        delay: Duration,
        resolves: Arc<AtomicUsize>,
    }

    impl TargetResolver for CountingResolver {
        fn resolve(
            &self,
            cancellation: &CancellationToken,
            _progress: &mut dyn FnMut(OperationProgress),
        ) -> Result<Box<dyn OperationTarget>, LauncherError> {
            self.resolves.fetch_add(1, Ordering::SeqCst);
            if !self.delay.is_zero() {
                let step = Duration::from_millis(5);
                let mut waited = Duration::ZERO;
                while waited < self.delay {
                    if cancellation.is_cancelled() {
                        return Err(LauncherError::of(FailureCode::Cancelled));
                    }
                    thread::sleep(step);
                    waited += step;
                }
            }
            if cancellation.is_cancelled() {
                return Err(LauncherError::of(FailureCode::Cancelled));
            }
            Ok(Box::new(TestTarget {
                version: format!("ver-{}", self.track.version_set()),
            }))
        }
    }

    struct StubAuthorizer;
    impl OperationAuthorizer for StubAuthorizer {
        fn authorize(
            &self,
            _cancellation: &CancellationToken,
            _on_visible: Option<Box<dyn FnOnce() + Send>>,
        ) -> Result<OperationAuthorization, AuthorizationFailure> {
            Err(AuthorizationFailure::Broker(
                crate::auth::BrokerFailure::Unavailable,
            ))
        }
    }

    struct StubClient;
    impl ClientReadiness for StubClient {
        fn launch_and_supervise(
            &self,
            _authorization: OperationAuthorization,
            _health: &HealthReport,
            _cancellation: &CancellationToken,
            _supervising: &mut dyn FnMut(OperationProgress),
        ) -> Result<(), ClientError> {
            unreachable!()
        }
    }

    struct FakeStartupBackend {
        probe_delay: Duration,
        probe_result: Result<(AccountIdentity, AccountRegionObservation), FailureCode>,
        inspect_delay: Duration,
        pbe_resolves: Arc<AtomicUsize>,
        live_resolves: Arc<AtomicUsize>,
    }

    impl SilentStartupBackend for FakeStartupBackend {
        fn probe_account_silent(
            &self,
            _config: &RuntimeConfig,
            cancellation: &CancellationToken,
        ) -> Result<(AccountIdentity, AccountRegionObservation), LauncherError> {
            if !self.probe_delay.is_zero() {
                thread::sleep(self.probe_delay);
            }
            if cancellation.is_cancelled() {
                return Err(LauncherError::of(FailureCode::Cancelled));
            }
            self.probe_result.clone().map_err(LauncherError::of)
        }

        fn build_operation_service(
            &self,
            _config: &RuntimeConfig,
            track: ReleaseTrack,
            confirmed_account: Option<AccountIdentity>,
        ) -> Result<OperationService, LauncherError> {
            let counter = if track == ReleaseTrack::pbe() {
                Arc::clone(&self.pbe_resolves)
            } else {
                Arc::clone(&self.live_resolves)
            };
            let resolver: Arc<dyn TargetResolver> = Arc::new(CountingResolver {
                track,
                delay: self.inspect_delay,
                resolves: counter,
            });
            Ok(
                OperationService::with_dependencies_and_local_installation_and_account(
                    resolver,
                    Arc::new(StubAuthorizer),
                    Arc::new(StubClient),
                    LocalInstallInspection {
                        status: LocalInstallStatus::Owned,
                        installed_release_version: None,
                    },
                    confirmed_account,
                ),
            )
        }

        fn save_preferences(&self, _config: &RuntimeConfig) -> Result<(), PreferencesFailure> {
            Ok(())
        }
    }

    fn test_config() -> (tempfile::TempDir, RuntimeConfig) {
        let temp = tempfile::TempDir::new().unwrap();
        let data_root = temp.path().join("data");
        std::fs::create_dir_all(&data_root).unwrap();
        let prefs = LauncherPreferences::new(&data_root, "en_US").unwrap();
        let config = RuntimeConfig::new(
            ConfigurationSource::Environment,
            prefs,
            CapabilitySources::default(),
        )
        .unwrap();
        (temp, config)
    }

    fn test_identity(name: &str) -> AccountIdentity {
        AccountIdentity {
            account_id: format!("sub-{name}"),
            game_name: name.to_owned(),
            tag_line: "TEST".to_owned(),
        }
    }

    #[test]
    fn matching_track_reuses_overlapped_speculative_inspect_with_confirmed_account() {
        let (_temp, config) = test_config();
        let pbe_resolves = Arc::new(AtomicUsize::new(0));
        let live_resolves = Arc::new(AtomicUsize::new(0));
        let backend = FakeStartupBackend {
            probe_delay: Duration::from_millis(80),
            probe_result: Ok((
                test_identity("PbeUser"),
                AccountRegionObservation {
                    id_token_platform: Some("PBE1".to_owned()),
                    userinfo_platform: Some("PBE1".to_owned()),
                },
            )),
            inspect_delay: Duration::from_millis(60),
            pbe_resolves: Arc::clone(&pbe_resolves),
            live_resolves: Arc::clone(&live_resolves),
        };

        let timings =
            run_silent_startup_to_ready(config, &backend, &CancellationToken::new()).unwrap();
        assert_eq!(timings.client_status, ClientStatus::Ready);
        assert_eq!(pbe_resolves.load(Ordering::SeqCst), 1);
        assert_eq!(live_resolves.load(Ordering::SeqCst), 0);
        assert_eq!(
            timings
                .final_snapshot
                .account
                .as_ref()
                .map(|a| a.game_name.as_str()),
            Some("PbeUser")
        );
        assert_eq!(
            timings.final_snapshot.current_release_version.as_deref(),
            Some("ver-pbe-global")
        );
        assert!(
            timings.inspect_wait < Duration::from_millis(20),
            "expected speculative inspect to complete before inspect_wait, got {:?}",
            timings.inspect_wait
        );
    }

    #[test]
    fn mismatched_track_discards_speculative_inspect_and_inspects_confirmed_track() {
        let (_temp, config) = test_config(); // persisted PBE
        let pbe_resolves = Arc::new(AtomicUsize::new(0));
        let live_resolves = Arc::new(AtomicUsize::new(0));
        let backend = FakeStartupBackend {
            probe_delay: Duration::from_millis(20),
            probe_result: Ok((
                test_identity("LiveUser"),
                AccountRegionObservation {
                    id_token_platform: Some("NA1".to_owned()),
                    userinfo_platform: Some("NA1".to_owned()),
                },
            )),
            inspect_delay: Duration::from_millis(10),
            pbe_resolves: Arc::clone(&pbe_resolves),
            live_resolves: Arc::clone(&live_resolves),
        };

        let timings =
            run_silent_startup_to_ready(config, &backend, &CancellationToken::new()).unwrap();
        assert_eq!(timings.client_status, ClientStatus::Ready);
        assert_eq!(live_resolves.load(Ordering::SeqCst), 1);
        assert_eq!(
            timings
                .final_snapshot
                .account
                .as_ref()
                .map(|a| a.game_name.as_str()),
            Some("LiveUser")
        );
        assert_eq!(
            timings.final_snapshot.current_release_version.as_deref(),
            Some("ver-live-NA1")
        );
    }

    #[test]
    fn failed_or_cancelled_silent_resume_aborts_speculative_inspect_without_leaking_ready() {
        let (_temp, config) = test_config();
        let backend = FakeStartupBackend {
            probe_delay: Duration::from_millis(10),
            probe_result: Err(FailureCode::Authentication),
            inspect_delay: Duration::from_millis(5),
            pbe_resolves: Arc::new(AtomicUsize::new(0)),
            live_resolves: Arc::new(AtomicUsize::new(0)),
        };

        let outcome = run_silent_startup(config.clone(), &backend, &CancellationToken::new());
        assert!(matches!(outcome, SilentStartupOutcome::Failed(_)));

        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let outcome = run_silent_startup(config, &backend, &cancelled);
        assert!(matches!(outcome, SilentStartupOutcome::Cancelled));
    }
}
