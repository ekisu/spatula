use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use spatula::client::{
    BootstrapState, CleanupStatus, ClientFailure, ClientSettingsPaths, LaunchArguments,
    PlatformError, RiotGamesApiSettings, StartupPlatform, start_and_supervise,
};
use spatula::operation::{CancellationToken, OperationProgress, ProgressStage};
use spatula::updater::{HealthReport, InstallationHealth};
use tempfile::TempDir;

const UNAUTHORIZED: &str = "event: {\"loginState\":\"Unauthorized\"}\n";
const STALE_READY: &str =
    "event: {\"loginState\":\"Authorized\"}\nEntering state [ETFTFrontendState::Home]\n";
const HOME: &str = "Entering state [ETFTFrontendState::Home]\n";
const RECONNECT: &str = "Reconnecting to GameId[123456789]\n";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FakeProcess(u32);

struct FakePlatform {
    now: Duration,
    log: String,
    launch_log: String,
    shipping: bool,
    bootstrap: BootstrapState,
    fail_start: bool,
    fail_capture_log: bool,
    fail_read_log: bool,
    fail_shipping: bool,
    fail_bootstrap: bool,
    fail_handoff: bool,
    killed: Vec<FakeProcess>,
    started: Vec<FakeProcess>,
    handed_off: Vec<FakeProcess>,
    external_process: FakeProcess,
    cancel_on_wait: Option<CancellationToken>,
    cancel_on_shipping_check: Option<CancellationToken>,
    advance_on_shipping_check: Duration,
    capture_log_calls: usize,
    read_log_calls: usize,
}

impl FakePlatform {
    fn with_shipping(shipping: bool) -> Self {
        Self {
            now: Duration::ZERO,
            log: String::new(),
            launch_log: String::new(),
            shipping,
            bootstrap: BootstrapState::Running,
            fail_start: false,
            fail_capture_log: false,
            fail_read_log: false,
            fail_shipping: false,
            fail_bootstrap: false,
            fail_handoff: false,
            killed: Vec::new(),
            started: Vec::new(),
            handed_off: Vec::new(),
            external_process: FakeProcess(900),
            cancel_on_wait: None,
            cancel_on_shipping_check: None,
            advance_on_shipping_check: Duration::ZERO,
            capture_log_calls: 0,
            read_log_calls: 0,
        }
    }
}

impl StartupPlatform for FakePlatform {
    type Process = FakeProcess;
    type EvidenceCursor = usize;

    fn capture_log_cursor(&mut self) -> Result<Self::EvidenceCursor, PlatformError> {
        self.capture_log_calls += 1;
        if self.fail_capture_log {
            return Err(PlatformError);
        }
        Ok(self.log.len())
    }

    fn start(
        &mut self,
        executable: &Path,
        working_directory: &Path,
        arguments: &LaunchArguments,
    ) -> Result<Self::Process, PlatformError> {
        assert_eq!(executable, working_directory.join("TFTClient.exe"));
        assert_eq!(
            arguments.option_names(),
            ["riotgamesapi-settings", "riotgamesapi-patchline-id"]
        );
        if self.fail_start {
            return Err(PlatformError);
        }
        let process = FakeProcess(41);
        self.started.push(process);
        self.log.push_str(&self.launch_log);
        Ok(process)
    }

    fn bootstrap_state(&mut self, _: &Self::Process) -> Result<BootstrapState, PlatformError> {
        if self.fail_bootstrap {
            return Err(PlatformError);
        }
        Ok(self.bootstrap)
    }

    fn shipping_running(&mut self, _: &Self::Process) -> Result<bool, PlatformError> {
        self.now += self.advance_on_shipping_check;
        if let Some(cancellation) = &self.cancel_on_shipping_check {
            cancellation.cancel();
        }
        if self.fail_shipping {
            return Err(PlatformError);
        }
        Ok(self.shipping)
    }

    fn read_fresh_log(
        &mut self,
        cursor: &mut Self::EvidenceCursor,
    ) -> Result<String, PlatformError> {
        self.read_log_calls += 1;
        if self.fail_read_log {
            return Err(PlatformError);
        }
        let fresh = self.log[*cursor..].to_string();
        *cursor = self.log.len();
        Ok(fresh)
    }

    fn terminate_tree(&mut self, process: &Self::Process) -> Result<(), PlatformError> {
        self.killed.push(*process);
        Ok(())
    }

    fn handoff(&mut self, process: Self::Process) -> Result<(), PlatformError> {
        if self.fail_handoff {
            return Err(PlatformError);
        }
        self.handed_off.push(process);
        Ok(())
    }

    fn now(&self) -> Duration {
        self.now
    }

    fn wait(&mut self, duration: Duration) {
        self.now += duration;
        if let Some(cancellation) = &self.cancel_on_wait {
            cancellation.cancel();
        }
    }
}

fn current_health() -> HealthReport {
    HealthReport {
        classification: InstallationHealth::Current,
        damaged: Vec::new(),
        missing: Vec::new(),
        obsolete: Vec::new(),
    }
}

fn install() -> (TempDir, PathBuf) {
    let temporary = TempDir::new().unwrap();
    let root = temporary.path().join("PBE");
    fs::create_dir_all(root.join("TFT/Binaries/Win64")).unwrap();
    fs::write(root.join("TFTClient.exe"), b"bootstrap").unwrap();
    fs::write(
        root.join("TFT/Binaries/Win64/TFTClient-Win64-Shipping.exe"),
        b"shipping",
    )
    .unwrap();
    (temporary, root)
}

fn arguments(temporary: &TempDir) -> LaunchArguments {
    RiotGamesApiSettings::build(
        "one-use-authorization-secret",
        "en_US",
        "session-id",
        &ClientSettingsPaths {
            persistence: temporary.path().join("persistence"),
            integration: temporary.path().join("integration"),
            sessions: temporary.path().join("sessions"),
        },
    )
    .unwrap()
    .into_launch_arguments()
}

fn supervise(
    platform: &mut FakePlatform,
    root: &Path,
    arguments: &LaunchArguments,
    cancellation: &CancellationToken,
) -> Result<(), spatula::client::ClientError> {
    start_and_supervise(
        platform,
        root,
        &current_health(),
        arguments,
        cancellation,
        &mut |_| {},
        Duration::from_secs(2),
        Duration::from_secs(1),
    )
}

#[test]
fn running_shipping_hands_off_without_reading_missing_unavailable_or_stale_logs() {
    for log in ["", HOME, STALE_READY, UNAUTHORIZED, RECONNECT] {
        let (temporary, root) = install();
        let arguments = arguments(&temporary);
        let mut platform = FakePlatform::with_shipping(true);
        platform.log = log.to_string();
        platform.fail_capture_log = true;
        platform.fail_read_log = true;

        assert_eq!(
            supervise(&mut platform, &root, &arguments, &CancellationToken::new()),
            Ok(())
        );
        assert_eq!(platform.handed_off, [FakeProcess(41)]);
        assert!(platform.killed.is_empty());
        assert_eq!(platform.capture_log_calls, 0);
        assert_eq!(platform.read_log_calls, 0);
    }
}

#[test]
fn reconnect_without_frontend_evidence_hands_off() {
    let (temporary, root) = install();
    let arguments = arguments(&temporary);
    let mut platform = FakePlatform::with_shipping(true);
    platform.launch_log = RECONNECT.to_string();

    assert_eq!(
        supervise(&mut platform, &root, &arguments, &CancellationToken::new()),
        Ok(())
    );
    assert_eq!(platform.handed_off, [FakeProcess(41)]);
    assert!(platform.killed.is_empty());
}

#[test]
fn shipping_detection_wins_over_later_timeout_and_cancellation_cleanup() {
    let (temporary, root) = install();
    let arguments = arguments(&temporary);
    let cancellation = CancellationToken::new();
    let mut platform = FakePlatform::with_shipping(true);
    platform.advance_on_shipping_check = Duration::from_secs(10);
    platform.cancel_on_shipping_check = Some(cancellation.clone());

    assert_eq!(
        supervise(&mut platform, &root, &arguments, &cancellation),
        Ok(())
    );
    assert!(cancellation.is_cancelled());
    assert_eq!(platform.handed_off, [FakeProcess(41)]);
    assert!(platform.killed.is_empty());
}

#[test]
fn shipping_hands_off_even_when_bootstrap_has_exited() {
    let (temporary, root) = install();
    let arguments = arguments(&temporary);
    let mut platform = FakePlatform::with_shipping(true);
    platform.bootstrap = BootstrapState::Exited;

    assert_eq!(
        supervise(&mut platform, &root, &arguments, &CancellationToken::new()),
        Ok(())
    );
    assert_eq!(platform.handed_off, [FakeProcess(41)]);
    assert!(platform.killed.is_empty());
}

#[test]
fn shipping_absence_keeps_timeout_and_cancellation_cleanup() {
    let (temporary, root) = install();
    let launch_arguments = arguments(&temporary);
    let mut platform = FakePlatform::with_shipping(false);
    let error = supervise(
        &mut platform,
        &root,
        &launch_arguments,
        &CancellationToken::new(),
    )
    .unwrap_err();
    assert_eq!(error.failure, ClientFailure::Timeout);
    assert_eq!(error.cleanup, CleanupStatus::Succeeded);
    assert_eq!(platform.killed, [FakeProcess(41)]);

    let (temporary, root) = install();
    let arguments = arguments(&temporary);
    let cancellation = CancellationToken::new();
    let mut platform = FakePlatform::with_shipping(false);
    platform.cancel_on_wait = Some(cancellation.clone());
    let error = supervise(&mut platform, &root, &arguments, &cancellation).unwrap_err();
    assert_eq!(error.failure, ClientFailure::Cancelled);
    assert_eq!(error.cleanup, CleanupStatus::Succeeded);
    assert_eq!(platform.killed, [FakeProcess(41)]);
    assert!(!platform.killed.contains(&platform.external_process));
}

#[test]
fn bootstrap_exit_without_shipping_fails_after_grace_period() {
    let (temporary, root) = install();
    let arguments = arguments(&temporary);
    let mut platform = FakePlatform::with_shipping(false);
    platform.bootstrap = BootstrapState::Exited;

    let error = start_and_supervise(
        &mut platform,
        &root,
        &current_health(),
        &arguments,
        &CancellationToken::new(),
        &mut |_| {},
        Duration::from_secs(40),
        Duration::from_secs(1),
    )
    .unwrap_err();

    assert_eq!(error.failure, ClientFailure::BootstrapExited);
    assert_eq!(error.cleanup, CleanupStatus::Succeeded);
    assert_eq!(platform.killed, [FakeProcess(41)]);
}

#[test]
fn start_failure_has_no_process_to_clean_up() {
    let (temporary, root) = install();
    let arguments = arguments(&temporary);
    let mut platform = FakePlatform::with_shipping(true);
    platform.fail_start = true;

    let error = supervise(&mut platform, &root, &arguments, &CancellationToken::new()).unwrap_err();

    assert_eq!(error.failure, ClientFailure::ProcessStart);
    assert_eq!(error.cleanup, CleanupStatus::NotNeeded);
    assert!(platform.killed.is_empty());
}

#[test]
fn platform_supervision_failures_clean_up_before_handoff() {
    for fail_shipping in [true, false] {
        let (temporary, root) = install();
        let arguments = arguments(&temporary);
        let mut platform = FakePlatform::with_shipping(false);
        platform.fail_shipping = fail_shipping;
        platform.fail_bootstrap = !fail_shipping;

        let error =
            supervise(&mut platform, &root, &arguments, &CancellationToken::new()).unwrap_err();
        assert_eq!(error.failure, ClientFailure::Supervision);
        assert_eq!(error.cleanup, CleanupStatus::Succeeded);
        assert_eq!(platform.killed, [FakeProcess(41)]);
        assert!(platform.handed_off.is_empty());
    }
}

#[test]
fn handoff_platform_failure_is_reported_without_later_cleanup() {
    let (temporary, root) = install();
    let arguments = arguments(&temporary);
    let mut platform = FakePlatform::with_shipping(true);
    platform.fail_handoff = true;

    let error = supervise(&mut platform, &root, &arguments, &CancellationToken::new()).unwrap_err();
    assert_eq!(error.failure, ClientFailure::Supervision);
    assert_eq!(error.cleanup, CleanupStatus::NotNeeded);
    assert!(platform.killed.is_empty());
}

#[test]
fn cancellation_before_launch_starts_no_process() {
    let (temporary, root) = install();
    let arguments = arguments(&temporary);
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let mut platform = FakePlatform::with_shipping(true);

    let error = supervise(&mut platform, &root, &arguments, &cancellation).unwrap_err();
    assert_eq!(error.failure, ClientFailure::Cancelled);
    assert_eq!(error.cleanup, CleanupStatus::NotNeeded);
    assert!(platform.started.is_empty());
    assert!(platform.killed.is_empty());
}

#[test]
fn preflight_requires_current_health_no_journal_and_both_executables() {
    let (temporary, root) = install();
    let arguments = arguments(&temporary);
    let mut platform = FakePlatform::with_shipping(true);
    let mut unhealthy = current_health();
    unhealthy.classification = InstallationHealth::Damaged;

    let error = start_and_supervise(
        &mut platform,
        &root,
        &unhealthy,
        &arguments,
        &CancellationToken::new(),
        &mut |_| {},
        Duration::from_secs(2),
        Duration::from_secs(1),
    )
    .unwrap_err();
    assert_eq!(error.failure, ClientFailure::InstallationNotCurrent);

    let journal = temporary.path().join(".PBE.tft-launcher-transaction.json");
    fs::write(&journal, b"pending").unwrap();
    let error = supervise(&mut platform, &root, &arguments, &CancellationToken::new()).unwrap_err();
    assert_eq!(error.failure, ClientFailure::UnresolvedTransaction);
    fs::remove_file(journal).unwrap();

    fs::remove_file(root.join("TFTClient.exe")).unwrap();
    let error = supervise(&mut platform, &root, &arguments, &CancellationToken::new()).unwrap_err();
    assert_eq!(error.failure, ClientFailure::MissingBootstrap);
    fs::write(root.join("TFTClient.exe"), b"bootstrap").unwrap();
    fs::remove_file(root.join("TFT/Binaries/Win64/TFTClient-Win64-Shipping.exe")).unwrap();
    let error = supervise(&mut platform, &root, &arguments, &CancellationToken::new()).unwrap_err();
    assert_eq!(error.failure, ClientFailure::MissingShippingExecutable);
    assert!(platform.started.is_empty());
}

#[test]
fn reports_progress_milestones_through_shipping_handoff() {
    let (temporary, root) = install();
    let arguments = arguments(&temporary);
    let mut platform = FakePlatform::with_shipping(true);
    let mut milestones = Vec::new();
    let result = start_and_supervise(
        &mut platform,
        &root,
        &current_health(),
        &arguments,
        &CancellationToken::new(),
        &mut |event| milestones.push(event),
        Duration::from_secs(2),
        Duration::from_secs(1),
    );
    assert_eq!(result, Ok(()));
    assert!(milestones.contains(&OperationProgress {
        stage: ProgressStage::Start,
        completed: 1,
        total: Some(2),
    }));
    assert!(milestones.contains(&OperationProgress {
        stage: ProgressStage::Start,
        completed: 2,
        total: Some(2),
    }));
    assert!(milestones.contains(&OperationProgress {
        stage: ProgressStage::Supervise,
        completed: 3,
        total: Some(3),
    }));
}

#[test]
fn debug_output_redacts_settings_and_argument_values() {
    let temporary = TempDir::new().unwrap();
    let secret = "never-print-this-authorization";
    let settings = RiotGamesApiSettings::build(
        secret,
        "en_US",
        "session-id",
        &ClientSettingsPaths {
            persistence: temporary.path().join("persistence"),
            integration: temporary.path().join("integration"),
            sessions: temporary.path().join("sessions"),
        },
    )
    .unwrap();
    assert!(!format!("{settings:?}").contains(secret));
    let arguments = settings.into_launch_arguments();
    let debug = format!("{arguments:?}");
    assert!(!debug.contains(secret));
    assert!(!debug.contains("PBE1"));
    assert!(debug.contains("riotgamesapi-settings"));
}
