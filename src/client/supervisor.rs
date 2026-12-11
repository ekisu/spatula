//! Direct TFT startup supervision.
//!
//! Owns the bounded, cancellable startup loop after preflight: start the
//! bootstrap, wait for the owned shipping client, and hand the running client
//! over to the user instead of terminating it.
//!
//! The standalone client is split into a handoff stub and the real client:
//! `TFTClient.exe` (the bootstrap) spawns `TFTClient-Win64-Shipping.exe` and
//! exits while the shipping client keeps running and hosts the CEF frontend.
//! Once the shipping process is running, responsibility transfers immediately;
//! an exited bootstrap that never produces a shipping client gets
//! [`BOOTSTRAP_HANDOFF_GRACE`] before failing with
//! [`ClientFailure::BootstrapExited`].
//!
//! Handoff is a process-responsibility boundary, not proof that authorization,
//! the frontend, or a game is ready. The loop deliberately does not read client
//! logs: a launch into an already-running game may bypass frontend evidence, and
//! no later timeout or log result may terminate a shipping client already found.
//! While no shipping client is running, timeout, cancellation, startup failure,
//! or bootstrap failure terminates only the process tree this operation started
//! (through the [`StartupPlatform::terminate_tree`] boundary).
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
    #[error("A systemd user session is required to run the TFT client on Linux.")]
    SessionTrackingUnavailable,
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
    #[error("The TFT shipping process did not start in time.")]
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
    pub(crate) const fn before_start(failure: ClientFailure) -> Self {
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
    let process = platform
        .start(&executable, root, arguments)
        .map_err(|_| ClientError::before_start(ClientFailure::ProcessStart))?;
    progress(OperationProgress {
        stage: ProgressStage::Start,
        completed: 1,
        total: Some(2),
    });
    let started = platform.now();
    let mut bootstrap_exited_at = None;
    loop {
        let shipping = match platform.shipping_running(&process) {
            Ok(running) => running,
            Err(_) => return fail(platform, process, ClientFailure::Supervision),
        };
        if shipping {
            log::info!("TFT shipping client observed; handing off responsibility");
            progress(OperationProgress {
                stage: ProgressStage::Start,
                completed: 2,
                total: Some(2),
            });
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
        if cancellation.is_cancelled() {
            return fail(platform, process, ClientFailure::Cancelled);
        }
        if platform.now().saturating_sub(started) >= timeout {
            log::error!("TFT shipping client did not start before the timeout");
            return fail(platform, process, ClientFailure::Timeout);
        }
        match platform.bootstrap_state(&process) {
            Ok(BootstrapState::Running) => bootstrap_exited_at = None,
            Ok(BootstrapState::Exited) => {
                if let Some(exited_at) = bootstrap_exited_at {
                    if platform.now().saturating_sub(exited_at) > BOOTSTRAP_HANDOFF_GRACE {
                        return fail(platform, process, ClientFailure::BootstrapExited);
                    }
                } else {
                    bootstrap_exited_at = Some(platform.now());
                }
            }
            Err(_) => return fail(platform, process, ClientFailure::Supervision),
        }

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
