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

pub(crate) fn run_account_startup(
    config: RuntimeConfig,
    backend: &dyn SilentStartupBackend,
    cancellation: &CancellationToken,
    interactive: bool,
) -> SilentStartupOutcome {
    let observed = backend.probe_account_silent(&config, cancellation);
    if cancellation.is_cancelled() {
        return SilentStartupOutcome::Cancelled;
    }
    let (identity, observation) = match observed {
        Ok(value) => value,
        Err(error) => {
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
        return SilentStartupOutcome::Failed(
            "Could not determine whether this Riot account uses PBE or Live.".to_owned(),
        );
    };
    if let Some(notice) = live_region_mismatch(track, config.preferences.live_region()) {
        let root = config.launcher_paths_for(TftChannel::Live).managed_root;
        match inspect_local_install_for(&root, ReleaseTrack::live(notice.installed)) {
            Ok(local) if local.status == LocalInstallStatus::Absent => {}
            Ok(_) if config.source == ConfigurationSource::Environment => {
                return SilentStartupOutcome::Failed(
                    "This Live region needs another install location. Check the environment configuration."
                        .to_owned(),
                );
            }
            Ok(_) => return SilentStartupOutcome::RegionMismatch(notice),
            Err(failure) => {
                return SilentStartupOutcome::Failed(BootstrapFailure::Runtime(failure).message());
            }
        }
    }
    match prepare_account_runtime(config, track, identity, backend) {
        Ok((config, operation)) => SilentStartupOutcome::Ready(StartupReady {
            config,
            operation,
            inspect_operation_id: None,
        }),
        Err(failure) => SilentStartupOutcome::Failed(failure.message()),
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
