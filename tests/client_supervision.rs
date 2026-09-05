use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use spatula::client::{
    start_and_supervise, BootstrapState, CleanupStatus, ClientFailure, ClientSettingsPaths,
    LaunchArguments, PlatformError, RiotGamesApiSettings, StartupPlatform,
};
use spatula::operation::{CancellationToken, OperationProgress, ProgressStage};
use spatula::updater::{HealthReport, InstallationHealth};
use tempfile::TempDir;

const AUTHORIZED: &str = "event: {\"loginState\":\"Authorized\"}\n";
const UNAUTHORIZED: &str = "event: {\"loginState\":\"Unauthorized\"}\n";
const HOME: &str = "Entering state [ETFTFrontendState::Home]\n";
const LOBBY: &str = "Entering state [ETFTFrontendState::Lobby]\n";
const RECONNECT: &str = "Reconnecting to GameId[123456789]\n";
const DECORATED_HOME: &str =
    "Exiting state [ETFTFrontendState::Login], Entering state [ETFTFrontendState::Home (3)]\n";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FakeProcess(u32);

struct FakePlatform {
    now: Duration,
    log: String,
    launch_log: String,
    shipping: bool,
    bootstrap: BootstrapState,
    fail_start: bool,
    killed: Vec<FakeProcess>,
    started: Vec<FakeProcess>,
    handed_off: Vec<FakeProcess>,
    external_process: FakeProcess,
    cancel_on_wait: Option<CancellationToken>,
}

impl FakePlatform {
    fn ready(shipping: bool, authorized: bool, home: bool) -> Self {
        let mut launch_log = String::new();
        if authorized {
            launch_log.push_str(AUTHORIZED);
        }
        if home {
            launch_log.push_str(HOME);
        }
        Self {
            now: Duration::ZERO,
            log: String::new(),
            launch_log,
            shipping,
            bootstrap: BootstrapState::Running,
            fail_start: false,
            killed: Vec::new(),
            started: Vec::new(),
            handed_off: Vec::new(),
            external_process: FakeProcess(900),
            cancel_on_wait: None,
        }
    }
}

impl StartupPlatform for FakePlatform {
    type Process = FakeProcess;
    type EvidenceCursor = usize;

    fn capture_log_cursor(&mut self) -> Result<Self::EvidenceCursor, PlatformError> {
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
        Ok(self.bootstrap)
    }

    fn shipping_running(&mut self, _: &Self::Process) -> Result<bool, PlatformError> {
        Ok(self.shipping)
    }

    fn read_fresh_log(
        &mut self,
        cursor: &mut Self::EvidenceCursor,
    ) -> Result<String, PlatformError> {
        let fresh = self.log[*cursor..].to_string();
        *cursor = self.log.len();
        Ok(fresh)
    }

    fn terminate_tree(&mut self, process: &Self::Process) -> Result<(), PlatformError> {
        self.killed.push(*process);
        Ok(())
    }

    fn handoff(&mut self, process: Self::Process) -> Result<(), PlatformError> {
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
fn requires_every_readiness_signal_combination() {
    for shipping in [false, true] {
        for authorized in [false, true] {
            for home in [false, true] {
                let (temporary, root) = install();
                let arguments = arguments(&temporary);
                let mut platform = FakePlatform::ready(shipping, authorized, home);
                let result = supervise(&mut platform, &root, &arguments, &CancellationToken::new());

                if shipping && authorized && home {
                    assert_eq!(result, Ok(()));
                    assert!(platform.killed.is_empty());
                    assert_eq!(platform.handed_off, [FakeProcess(41)]);
                } else {
                    let error = result.unwrap_err();
                    assert_eq!(error.failure, ClientFailure::Timeout);
                    assert_eq!(error.cleanup, CleanupStatus::Succeeded);
                    assert_eq!(platform.killed, [FakeProcess(41)]);
                }
                assert_ne!(platform.external_process, FakeProcess(41));
                assert!(!platform.killed.contains(&platform.external_process));
            }
        }
    }
}

#[test]
fn ignores_complete_but_stale_readiness_evidence() {
    let (temporary, root) = install();
    let arguments = arguments(&temporary);
    let mut platform = FakePlatform::ready(true, false, false);
    platform.log = format!("{AUTHORIZED}{HOME}");

    let error = supervise(&mut platform, &root, &arguments, &CancellationToken::new()).unwrap_err();

    assert_eq!(error.failure, ClientFailure::Timeout);
    assert_eq!(platform.killed, [FakeProcess(41)]);
}

#[test]
fn accepts_a_decorated_home_transition() {
    let (temporary, root) = install();
    let arguments = arguments(&temporary);
    let mut platform = FakePlatform::ready(true, true, false);
    platform.launch_log.push_str(DECORATED_HOME);

    assert_eq!(
        supervise(&mut platform, &root, &arguments, &CancellationToken::new()),
        Ok(())
    );
    assert_eq!(platform.handed_off, [FakeProcess(41)]);
}

#[test]
fn accepts_a_lobby_transition() {
    let (temporary, root) = install();
    let arguments = arguments(&temporary);
    let mut platform = FakePlatform::ready(true, true, false);
    platform.launch_log.push_str(LOBBY);

    assert_eq!(
        supervise(&mut platform, &root, &arguments, &CancellationToken::new()),
        Ok(())
    );
    assert_eq!(platform.handed_off, [FakeProcess(41)]);
}

#[test]
fn accepts_an_active_game_reconnect() {
    let (temporary, root) = install();
    let arguments = arguments(&temporary);
    let mut platform = FakePlatform::ready(true, true, false);
    platform.launch_log.push_str(RECONNECT);

    assert_eq!(
        supervise(&mut platform, &root, &arguments, &CancellationToken::new()),
        Ok(())
    );
    assert_eq!(platform.handed_off, [FakeProcess(41)]);
}

#[test]
fn cleans_up_after_bootstrap_exit_auth_rejection_timeout_and_cancellation() {
    let cases = [
        // A bootstrap exit after the shipping client was observed is a normal
        // handoff; failure to become ready surfaces as a timeout instead.
        (BootstrapState::Exited, "", ClientFailure::Timeout),
        (
            BootstrapState::Running,
            UNAUTHORIZED,
            ClientFailure::AuthorizationRejected,
        ),
    ];
    for (bootstrap, log, expected) in cases {
        let (temporary, root) = install();
        let arguments = arguments(&temporary);
        let mut platform = FakePlatform::ready(true, false, false);
        platform.bootstrap = bootstrap;
        platform.launch_log = log.to_string();
        let error =
            supervise(&mut platform, &root, &arguments, &CancellationToken::new()).unwrap_err();
        assert_eq!(error.failure, expected);
        assert_eq!(error.cleanup, CleanupStatus::Succeeded);
        assert_eq!(platform.killed, [FakeProcess(41)]);
    }

    let (temporary, root) = install();
    let arguments = arguments(&temporary);
    let cancellation = CancellationToken::new();
    let mut platform = FakePlatform::ready(false, false, false);
    platform.cancel_on_wait = Some(cancellation.clone());
    let error = supervise(&mut platform, &root, &arguments, &cancellation).unwrap_err();
    assert_eq!(error.failure, ClientFailure::Cancelled);
    assert_eq!(platform.killed, [FakeProcess(41)]);
}

#[test]
fn bootstrap_exit_without_shipping_fails_after_grace_period() {
    let (temporary, root) = install();
    let arguments = arguments(&temporary);
    let mut platform = FakePlatform::ready(false, false, false);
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
    let mut platform = FakePlatform::ready(true, true, true);
    platform.fail_start = true;

    let error = supervise(&mut platform, &root, &arguments, &CancellationToken::new()).unwrap_err();

    assert_eq!(error.failure, ClientFailure::ProcessStart);
    assert_eq!(error.cleanup, CleanupStatus::NotNeeded);
    assert!(platform.killed.is_empty());
}

#[test]
fn preflight_requires_current_health_no_journal_and_both_executables() {
    let (temporary, root) = install();
    let arguments = arguments(&temporary);
    let mut platform = FakePlatform::ready(true, true, true);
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
fn reports_progress_milestones_toward_readiness() {
    let (temporary, root) = install();
    let arguments = arguments(&temporary);
    let mut platform = FakePlatform::ready(true, true, true);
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
