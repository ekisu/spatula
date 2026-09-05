//! Direct TFT startup supervision.
//!
//! Owns the bounded, cancellable startup loop after preflight: start the
//! bootstrap, watch for the shipping client and the log-based readiness
//! signals, and on success hand the running client over to the user instead of
//! terminating it.
//!
//! The standalone client is split into a handoff stub and the real client:
//! `TFTClient.exe` (the bootstrap) spawns `TFTClient-Win64-Shipping.exe` and
//! exits while the shipping client keeps running and hosts the CEF frontend.
//! Once the shipping process has been observed, an exited bootstrap is a
//! normal handoff; a bootstrap that exits without ever producing a shipping
//! client gets [`BOOTSTRAP_HANDOFF_GRACE`] before failing with
//! [`ClientFailure::BootstrapExited`].
//!
//! Readiness requires all three signals together - the shipping process
//! running, `"loginState":"Authorized"` in the log, and entry into a known
//! ready frontend state (`Home` or `Lobby`) or an active-game reconnect - never
//! process creation alone.
//! On timeout, cancellation, startup failure, or explicit authorization
//! rejection the loop terminates only the process tree it started (through the
//! [`StartupPlatform::terminate_tree`] boundary). On success it hands off and
//! leaves the client under user control.
//!
//! Nothing here may log or persist launch arguments or authorization material;
//! failure reporting is the [`ClientFailure`] enum only.
//!
//! The platform boundary is [`StartupPlatform`], implemented per OS in
//! `crate::platform`. The default timeout and poll interval are wired in
//! `crate::services` (120 s / 250 ms).

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::operation::{CancellationToken, OperationProgress, ProgressStage};
use crate::updater::{HealthReport, InstallationHealth};

use super::LaunchArguments;

const BOOTSTRAP_PATH: &str = "TFTClient.exe";
const SHIPPING_PATH: &str = "TFT/Binaries/Win64/TFTClient-Win64-Shipping.exe";
const AUTHORIZED_SIGNAL: &str = "\"loginState\":\"Authorized\"";
const UNAUTHORIZED_SIGNAL: &str = "\"loginState\":\"Unauthorized\"";
// Builds may decorate the enum value before the closing bracket. These
// transition prefixes still uniquely identify entry into a ready TFT frontend.
// Reconnect bypasses the frontend states when an active game already exists.
const HOME_SIGNAL: &str = "Entering state [ETFTFrontendState::Home";
const LOBBY_SIGNAL: &str = "Entering state [ETFTFrontendState::Lobby";
const RECONNECT_SIGNAL: &str = "Reconnecting to GameId[";
const MAX_SIGNAL_LENGTH: usize = LOBBY_SIGNAL.len();
/// How long to keep waiting for the shipping client to appear after the
/// bootstrap has exited before declaring the startup a failure.
const BOOTSTRAP_HANDOFF_GRACE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlatformError;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BootstrapState {
    Running,
    Exited,
}

pub trait StartupPlatform {
    type Process;
    type EvidenceCursor;

    fn capture_log_cursor(&mut self) -> Result<Self::EvidenceCursor, PlatformError>;
    fn start(
        &mut self,
        executable: &Path,
        working_directory: &Path,
        arguments: &LaunchArguments,
    ) -> Result<Self::Process, PlatformError>;
    fn bootstrap_state(&mut self, process: &Self::Process)
        -> Result<BootstrapState, PlatformError>;
    fn shipping_running(&mut self, process: &Self::Process) -> Result<bool, PlatformError>;
    fn read_fresh_log(
        &mut self,
        cursor: &mut Self::EvidenceCursor,
    ) -> Result<String, PlatformError>;
    fn terminate_tree(&mut self, process: &Self::Process) -> Result<(), PlatformError>;
    fn handoff(&mut self, process: Self::Process) -> Result<(), PlatformError>;
    fn now(&self) -> Duration;
    fn wait(&mut self, duration: Duration);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ClientFailure {
    #[error("The client runtime is not available.")]
    RuntimeUnavailable,
    #[error("Another client is already using the managed runtime.")]
    ProcessConflict,
    #[error("The managed installation is not current.")]
    InstallationNotCurrent,
    #[error("An unfinished install transaction needs recovery.")]
    UnresolvedTransaction,
    #[error("A required client executable is missing.")]
    MissingBootstrap,
    #[error("A required client executable is missing.")]
    MissingShippingExecutable,
    #[error("The managed installation path is invalid.")]
    InvalidInstallPath,
    #[error("Fresh client startup evidence is unavailable.")]
    EvidenceUnavailable,
    #[error("The TFT client process could not be started.")]
    ProcessStart,
    #[error("The TFT bootstrap exited during startup.")]
    BootstrapExited,
    #[error("TFT rejected the browser authorization.")]
    AuthorizationRejected,
    #[error("The TFT frontend did not become ready in time.")]
    Timeout,
    #[error("Client startup was cancelled.")]
    Cancelled,
    #[error("TFT client startup could not be supervised.")]
    Supervision,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CleanupStatus {
    NotNeeded,
    Succeeded,
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{failure}")]
pub struct ClientError {
    #[source]
    pub failure: ClientFailure,
    pub cleanup: CleanupStatus,
}

impl ClientError {
    const fn before_start(failure: ClientFailure) -> Self {
        Self {
            failure,
            cleanup: CleanupStatus::NotNeeded,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn start_and_supervise<P: StartupPlatform>(
    platform: &mut P,
    root: &Path,
    health: &HealthReport,
    arguments: &LaunchArguments,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(OperationProgress),
    timeout: Duration,
    poll_interval: Duration,
) -> Result<(), ClientError> {
    let executable = preflight(root, health)?;
    if cancellation.is_cancelled() {
        return Err(ClientError::before_start(ClientFailure::Cancelled));
    }
    let mut cursor = platform
        .capture_log_cursor()
        .map_err(|_| ClientError::before_start(ClientFailure::EvidenceUnavailable))?;
    let process = platform
        .start(&executable, root, arguments)
        .map_err(|_| ClientError::before_start(ClientFailure::ProcessStart))?;
    progress(OperationProgress {
        stage: ProgressStage::Start,
        completed: 1,
        total: Some(2),
    });
    let started = platform.now();
    let mut shipping_seen = false;
    let mut authorized = false;
    let mut ready_state_seen = false;
    let mut evidence_tail = String::new();

    let mut bootstrap_exited_at = None;
    loop {
        if cancellation.is_cancelled() {
            return fail(platform, process, ClientFailure::Cancelled);
        }
        if platform.now().saturating_sub(started) >= timeout {
            log::error!(
                "TFT client readiness timed out: shipping={shipping_seen} authorized={authorized} ready_state={ready_state_seen}"
            );
            return fail(platform, process, ClientFailure::Timeout);
        }
        let shipping = match platform.shipping_running(&process) {
            Ok(running) => running,
            Err(_) => return fail(platform, process, ClientFailure::Supervision),
        };
        if shipping && !shipping_seen {
            log::info!("TFT shipping client observed; supervising until ready");
            progress(OperationProgress {
                stage: ProgressStage::Start,
                completed: 2,
                total: Some(2),
            });
        }
        shipping_seen |= shipping;
        match platform.bootstrap_state(&process) {
            Ok(BootstrapState::Running) => bootstrap_exited_at = None,
            Ok(BootstrapState::Exited) => {
                if shipping_seen {
                    // The standalone bootstrap hands off to the shipping client
                    // and then exits. Once the shipping client has been observed,
                    // an exited bootstrap is a normal handoff, not a failure.
                    if bootstrap_exited_at.is_none() {
                        bootstrap_exited_at = Some(platform.now());
                        log::info!("TFT bootstrap exited; supervising the shipping client");
                    }
                } else if let Some(exited_at) = bootstrap_exited_at {
                    if platform.now().saturating_sub(exited_at) > BOOTSTRAP_HANDOFF_GRACE {
                        return fail(platform, process, ClientFailure::BootstrapExited);
                    }
                } else {
                    bootstrap_exited_at = Some(platform.now());
                }
            }
            Err(_) => return fail(platform, process, ClientFailure::Supervision),
        }
        let fresh = match platform.read_fresh_log(&mut cursor) {
            Ok(fresh) => fresh,
            Err(_) => return fail(platform, process, ClientFailure::Supervision),
        };
        evidence_tail.push_str(&fresh);
        if evidence_tail.contains(UNAUTHORIZED_SIGNAL) {
            return fail(platform, process, ClientFailure::AuthorizationRejected);
        }
        if !authorized && evidence_tail.contains(AUTHORIZED_SIGNAL) {
            log::info!("TFT client authorized; waiting for a ready state");
            progress(OperationProgress {
                stage: ProgressStage::Supervise,
                completed: 1,
                total: Some(3),
            });
        }
        authorized |= evidence_tail.contains(AUTHORIZED_SIGNAL);
        let ready_state = evidence_tail.contains(HOME_SIGNAL)
            || evidence_tail.contains(LOBBY_SIGNAL)
            || evidence_tail.contains(RECONNECT_SIGNAL);
        if !ready_state_seen && ready_state {
            log::info!("TFT client reached a ready state");
            progress(OperationProgress {
                stage: ProgressStage::Supervise,
                completed: 2,
                total: Some(3),
            });
        }
        ready_state_seen |= ready_state;
        if shipping_seen && authorized && ready_state_seen {
            progress(OperationProgress {
                stage: ProgressStage::Supervise,
                completed: 3,
                total: Some(3),
            });
            platform
                .handoff(process)
                .map_err(|_| ClientError::before_start(ClientFailure::Supervision))?;
            return Ok(());
        }
        retain_signal_tail(&mut evidence_tail);

        let elapsed = platform.now().saturating_sub(started);
        let remaining = timeout.saturating_sub(elapsed);
        platform.wait(poll_interval.min(remaining));
    }
}

fn preflight(root: &Path, health: &HealthReport) -> Result<PathBuf, ClientError> {
    if health.classification != InstallationHealth::Current {
        return Err(ClientError::before_start(
            ClientFailure::InstallationNotCurrent,
        ));
    }
    let name = root
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| ClientError::before_start(ClientFailure::InvalidInstallPath))?;
    if root
        .with_file_name(format!(".{name}.tft-launcher-transaction.json"))
        .exists()
    {
        return Err(ClientError::before_start(
            ClientFailure::UnresolvedTransaction,
        ));
    }
    let bootstrap = root.join(BOOTSTRAP_PATH);
    if !bootstrap.is_file() {
        return Err(ClientError::before_start(ClientFailure::MissingBootstrap));
    }
    if !root.join(SHIPPING_PATH).is_file() {
        return Err(ClientError::before_start(
            ClientFailure::MissingShippingExecutable,
        ));
    }
    Ok(bootstrap)
}

fn fail<P: StartupPlatform>(
    platform: &mut P,
    process: P::Process,
    failure: ClientFailure,
) -> Result<(), ClientError> {
    log::error!("TFT client startup failed: {failure:?}");
    let cleanup = if platform.terminate_tree(&process).is_ok() {
        CleanupStatus::Succeeded
    } else {
        CleanupStatus::Failed
    };
    Err(ClientError { failure, cleanup })
}

fn retain_signal_tail(value: &mut String) {
    if value.len() <= MAX_SIGNAL_LENGTH {
        return;
    }
    let mut split = value.len() - MAX_SIGNAL_LENGTH;
    while !value.is_char_boundary(split) {
        split += 1;
    }
    value.drain(..split);
}
