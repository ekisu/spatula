use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use rune::{AppHandle, CloseResponse, Pixels, Tx};

use crate::artwork::{
    DecodedArtwork, decode_fallback, fetch_and_cache_seasonal_artwork, load_cached,
};
use crate::auth::{AccountIdentity, AccountIdentityStore};
use crate::channel::{LiveRegion, ReleaseTrack, TftChannel};
use crate::config::{
    CloseWindowAction, ConfigurationSource, FilePreferencesStore, LauncherPreferences,
    OnGameLaunch, PreferencesFailure, PreferencesLoad, PreferencesStore, RuntimeConfig,
    StorageLayout, available_disk_space, production_data_directory,
};
use crate::error::{FailureCode, LauncherError};
use crate::operation::{
    CancellationToken, OperationPhase, OperationProgress, OperationRequest, OperationService,
    OperationSnapshot, ProgressStage,
};
use crate::services::{
    build_account_operation_service, build_account_setup_service,
    build_switching_operation_service, client_log_directory, discard_pending_account_profile,
    finalize_account_profile_promotion, has_game_window_opened_in_log, has_saved_session,
    is_managed_game_running, is_managed_game_session_drained, is_managed_game_window_visible,
    probe_account_pending, promote_pending_account_profile, recover_account_profiles,
    release_track_from_observation, rollback_account_profile_promotion,
    runtime_config_from_environment, stop_managed_game,
};
use crate::updater::{
    HealthReport, InstallationHealth, LocalInstallInspection, LocalInstallStatus,
};

use super::model::AppModel;
use super::startup::{
    ProductionStartupBackend, SilentStartupOutcome, StartupReady, live_region_mismatch,
    run_account_startup,
};
use super::tray::TrayController;

/// Approximate required disk space displayed on the install prompt (~6.5 GB).
pub const ESTIMATED_INSTALL_BYTES: u64 = 6_500_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActivePopover {
    None,
    Account,
    GameMenu,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DraftValidation {
    Idle,
    Checking,
    Valid,
    Invalid(PreferencesFailure),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InstallIntent {
    FirstInstall,
    ChangeFolder,
    RegionSwitch(LiveRegion),
}

#[derive(Clone, Debug)]
pub struct InstallLocationModal {
    pub intent: InstallIntent,
    pub draft_path: PathBuf,
    pub available_bytes: Option<u64>,
    pub validation: DraftValidation,
    pub validation_generation: u64,
    pub picking_folder: bool,
    pub applying: bool,
    pub error: Option<String>,
}

impl InstallLocationModal {
    pub fn new(intent: InstallIntent, current_root: PathBuf) -> Self {
        let available_bytes = available_disk_space(&current_root);
        Self {
            intent,
            draft_path: current_root,
            available_bytes,
            validation: DraftValidation::Valid,
            validation_generation: 0,
            picking_folder: false,
            applying: false,
            error: None,
        }
    }

    pub fn is_busy(&self) -> bool {
        self.picking_folder || self.applying || matches!(self.validation, DraftValidation::Checking)
    }

    pub fn can_confirm(&self) -> bool {
        !self.is_busy() && matches!(self.validation, DraftValidation::Valid)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RegionNotice {
    pub account: LiveRegion,
    pub installed: LiveRegion,
}

#[derive(Clone, Debug)]
pub enum ActiveModal {
    None,
    Settings,
    InstallLocation(InstallLocationModal),
    RegionMismatch(RegionNotice),
}

#[derive(Clone, Debug)]
pub enum BootstrapFailure {
    Preferences(PreferencesFailure),
    Runtime(LauncherError),
}

impl BootstrapFailure {
    pub fn message(&self) -> String {
        match self {
            Self::Preferences(f) => f.to_string(),
            Self::Runtime(e) => e.to_string(),
        }
    }
}

pub struct AppRuntime {
    pub config: RuntimeConfig,
    pub operation: OperationService,
    pub snapshot: OperationSnapshot,
    pub generation: u64,
}

pub enum BootstrapState {
    Loading,
    Ready(Box<AppRuntime>),
    Invalid(BootstrapFailure),
    ExplicitError(LauncherError),
}

pub enum AccountSetup {
    SignedOut {
        error: Option<String>,
    },
    Resuming {
        remembered: Option<AccountIdentity>,
        cancellation: CancellationToken,
    },
    SigningIn {
        cancellation: CancellationToken,
    },
    Switching {
        cancellation: CancellationToken,
    },
    Confirmed,
}

/// Upper bound for waiting on Wine shutdown plus the proxy's exit grace after
/// the game is gone; past it the launcher returns to idle and a launch reports
/// the conflict as before.
const SESSION_DRAIN_LIMIT: Duration = Duration::from_secs(20);
const SESSION_DRAIN_POLL: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DrainOutcome {
    Drained,
    TimedOut,
    Resumed,
}

/// Blocks (off the UI thread) until the previous session released the managed
/// runtime. With `watch_resume`, returns early if the game process reappears.
fn wait_for_session_drain(
    config: &RuntimeConfig,
    track: ReleaseTrack,
    watch_resume: bool,
) -> DrainOutcome {
    let deadline = Instant::now() + SESSION_DRAIN_LIMIT;
    loop {
        if is_managed_game_session_drained(config, track) {
            return DrainOutcome::Drained;
        }
        if watch_resume && is_managed_game_running(config, track) {
            return DrainOutcome::Resumed;
        }
        if Instant::now() >= deadline {
            return DrainOutcome::TimedOut;
        }
        std::thread::sleep(SESSION_DRAIN_POLL);
    }
}

#[derive(Clone, Debug)]
pub struct RunningGame {
    pub started_at: Instant,
    pub waiting_for_window: bool,
    pub stopping: bool,
    pub monitor_generation: u64,
}

/// Optional deterministic visual scene state for Rune `--snap` / `--tree` verification.
#[derive(Clone, Debug)]
pub struct SceneMock {
    pub screen: SceneScreen,
    pub account: Option<String>,
    pub track: ReleaseTrack,
    pub model: AppModel,
    pub install_root: PathBuf,
    pub on_game_launch: OnGameLaunch,
    pub close_action: CloseWindowAction,
    pub running_minutes: Option<u64>,
    pub starting: bool,
    pub show_tray_preview: bool,
    pub branches_preview: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SceneScreen {
    SignedOut,
    Resuming,
    Main,
}

pub struct LauncherState {
    pub handle: Option<AppHandle<LauncherState>>,
    pub tray: TrayController,
    pub bootstrap: BootstrapState,
    pub account_setup: AccountSetup,
    pub running_game: Option<RunningGame>,
    pub active_popover: ActivePopover,
    pub active_modal: ActiveModal,
    pub details_expanded: bool,
    pub fallback_art: Pixels,
    pub hero_art: Pixels,
    pub has_seasonal_art: bool,
    pub preloaded_account: Option<AccountIdentity>,
    pub preloaded_track: Option<ReleaseTrack>,
    pub runtime_generation: u64,
    pub monitor_generation: u64,
    pub launch_started_at: Option<SystemTime>,
    pub status_notice: Option<String>,
    pub scene_mock: Option<SceneMock>,
}

impl LauncherState {
    pub fn new(handle: Option<AppHandle<LauncherState>>, tray: TrayController) -> Self {
        let (fallback_decoded, preloaded) = if handle.is_some() && !rune::is_headless() {
            std::thread::scope(|scope| {
                let fallback = scope.spawn(decode_fallback);
                let hints = preload_startup_hints();
                (fallback.join().expect("fallback decoder panicked"), hints)
            })
        } else {
            (decode_fallback(), None)
        };
        let (artwork, preloaded_account, preloaded_track) = match preloaded {
            Some(hints) => (hints.artwork, hints.account, Some(hints.track)),
            None => (None, None, None),
        };
        let has_seasonal_art = artwork.is_some();
        // Refresh replaces the hero pixels, so only duplicate the fallback when both use it.
        let hero_art = pixels_from_decoded(artwork.unwrap_or_else(|| fallback_decoded.clone()));
        let fallback_art = pixels_from_decoded(fallback_decoded);
        Self {
            handle,
            tray,
            bootstrap: BootstrapState::Loading,
            account_setup: AccountSetup::SignedOut { error: None },
            running_game: None,
            active_popover: ActivePopover::None,
            active_modal: ActiveModal::None,
            details_expanded: false,
            fallback_art,
            hero_art,
            has_seasonal_art,
            preloaded_account,
            preloaded_track,
            runtime_generation: 0,
            monitor_generation: 0,
            launch_started_at: None,
            status_notice: None,
            scene_mock: None,
        }
    }

    pub fn start_bootstrap(&mut self) {
        if self.scene_mock.is_some() || rune::is_headless() {
            return;
        }
        let Some(handle) = self.handle.clone() else {
            return;
        };
        Self::spawn_bootstrap(handle);
    }

    pub(super) fn spawn_bootstrap(handle: AppHandle<Self>) {
        std::thread::Builder::new()
            .name("spatula-bootstrap".to_owned())
            .spawn(move || run_bootstrap(handle))
            .ok();
    }

    fn on_bootstrapped(&mut self, outcome: BootstrapOutcome, setup: AccountSetup, tx: &mut Tx) {
        match outcome {
            BootstrapOutcome::Ready(config, service) => {
                // Immediately load cached seasonal banner and refresh quietly in background.
                self.start_artwork_refresh(config.storage.seasonal_banner_cache());

                self.runtime_generation = self.runtime_generation.wrapping_add(1);
                let generation = self.runtime_generation;
                let snapshot = self.subscribe_operation(&service, generation);
                self.bootstrap = BootstrapState::Ready(Box::new(AppRuntime {
                    config,
                    operation: service,
                    snapshot,
                    generation,
                }));

                self.account_setup = setup;
                tx.instant();
            }
            BootstrapOutcome::Invalid(failure) => {
                self.bootstrap = BootstrapState::Invalid(failure);
                tx.instant();
            }
            BootstrapOutcome::ExplicitError(error) => {
                self.bootstrap = BootstrapState::ExplicitError(error);
                tx.instant();
            }
        }
    }

    fn start_artwork_refresh(&mut self, cache_path: PathBuf) {
        if !self.has_seasonal_art
            && let Some(cached) = load_cached(&cache_path)
        {
            self.hero_art.set(cached.width, cached.height, cached.rgba);
            self.has_seasonal_art = true;
        }
        let Some(handle) = self.handle.clone() else {
            return;
        };
        let hero_pixels = self.hero_art.clone();
        std::thread::Builder::new()
            .name("spatula-artwork".to_owned())
            .spawn(move || {
                if let Ok(Some(fresh)) = fetch_and_cache_seasonal_artwork(&cache_path) {
                    hero_pixels.set(fresh.width, fresh.height, fresh.rgba);
                    handle.update(|state, _| {
                        state.has_seasonal_art = true;
                    });
                }
            })
            .ok();
    }

    pub fn start_sign_in(&mut self) {
        self.active_popover = ActivePopover::None;
        let Some(config) = self.runtime_config().cloned() else {
            return;
        };
        self.cancel_sign_in();
        let cancellation = CancellationToken::new();
        let token = cancellation.clone();
        self.account_setup = AccountSetup::SigningIn { cancellation };
        let Some(handle) = self.handle.clone() else {
            return;
        };
        std::thread::Builder::new()
            .name("spatula-account-signin".to_owned())
            .spawn(move || run_account_setup(handle, config, token, true))
            .ok();
    }

    pub fn start_switch_account(&mut self) {
        self.active_popover = ActivePopover::None;
        self.active_modal = ActiveModal::None;
        let Some(config) = self.runtime_config().cloned() else {
            return;
        };
        if !matches!(self.account_setup, AccountSetup::Confirmed) || self.running_game.is_some() {
            return;
        }
        if let BootstrapState::Ready(runtime) = &self.bootstrap
            && runtime.snapshot.phase.is_active()
        {
            return;
        }
        self.cancel_sign_in();
        let cancellation = CancellationToken::new();
        let token = cancellation.clone();
        self.account_setup = AccountSetup::Switching { cancellation };
        let Some(handle) = self.handle.clone() else {
            return;
        };
        std::thread::Builder::new()
            .name("spatula-account-switch".to_owned())
            .spawn(move || run_account_switch(handle, config, token))
            .ok();
    }

    pub fn start_account_choice(&mut self) {
        if matches!(self.account_setup, AccountSetup::Confirmed) {
            self.start_switch_account();
        } else {
            self.start_sign_in();
        }
    }

    pub fn cancel_sign_in(&mut self) {
        match &self.account_setup {
            AccountSetup::SigningIn { cancellation }
            | AccountSetup::Resuming { cancellation, .. } => {
                cancellation.cancel();
                self.account_setup = AccountSetup::SignedOut { error: None };
            }
            AccountSetup::Switching { cancellation } => {
                cancellation.cancel();
                self.account_setup = AccountSetup::Confirmed;
            }
            AccountSetup::SignedOut { .. } | AccountSetup::Confirmed => {
                self.account_setup = AccountSetup::SignedOut { error: None };
            }
        }
    }

    fn on_account_setup_finished(
        &mut self,
        result: SilentStartupOutcome,
        interactive: bool,
        tx: &mut Tx,
    ) {
        match result {
            SilentStartupOutcome::Ready(StartupReady {
                config,
                operation: service,
                inspect_operation_id,
            }) => {
                self.install_ready_runtime(config, service, inspect_operation_id, tx);
            }
            SilentStartupOutcome::RegionMismatch(notice) => {
                self.account_setup = AccountSetup::SignedOut { error: None };
                self.active_modal = ActiveModal::RegionMismatch(notice);
            }
            SilentStartupOutcome::Cancelled => {
                self.account_setup = AccountSetup::SignedOut { error: None };
            }
            SilentStartupOutcome::Failed(message) => {
                // Silent resume failure quietly shows Signed Out without scaring the user with an error banner.
                self.account_setup = AccountSetup::SignedOut {
                    error: interactive.then_some(message),
                };
            }
        }
    }

    fn install_ready_runtime(
        &mut self,
        config: RuntimeConfig,
        service: OperationService,
        inspect_operation_id: Option<crate::operation::OperationId>,
        tx: &mut Tx,
    ) {
        let track = config.preferences.release_track();
        let already_running = is_managed_game_running(&config, track);
        self.runtime_generation = self.runtime_generation.wrapping_add(1);
        let generation = self.runtime_generation;
        let mut snapshot = self.subscribe_operation(&service, generation);
        let inspect_already_completed =
            snapshot.phase == OperationPhase::Completed && snapshot.health.is_some();
        if !inspect_already_completed {
            if let Some(op_id) = inspect_operation_id {
                if snapshot.operation_id != Some(op_id) {
                    snapshot.operation_id = Some(op_id);
                    snapshot.request = Some(OperationRequest::Inspect);
                    snapshot.phase = OperationPhase::ResolvingTarget;
                }
            } else if let Ok(op_id) = service.request(OperationRequest::Inspect) {
                snapshot.operation_id = Some(op_id);
                snapshot.request = Some(OperationRequest::Inspect);
                snapshot.phase = OperationPhase::ResolvingTarget;
            }
        }
        self.bootstrap = BootstrapState::Ready(Box::new(AppRuntime {
            config: config.clone(),
            operation: service,
            snapshot,
            generation,
        }));
        self.account_setup = AccountSetup::Confirmed;
        self.active_popover = ActivePopover::None;
        self.active_modal = ActiveModal::None;
        if already_running {
            self.enter_running_game(config, track, false, tx);
        }
        tx.instant();
    }

    fn on_account_switch_finished(&mut self, outcome: AccountSwitchOutcome, tx: &mut Tx) {
        let was_switching = matches!(self.account_setup, AccountSetup::Switching { .. });
        match outcome {
            AccountSwitchOutcome::Switched(ready) => {
                self.install_ready_runtime(
                    ready.config,
                    ready.operation,
                    ready.inspect_operation_id,
                    tx,
                );
            }
            AccountSwitchOutcome::RegionMismatch(notice) => {
                if was_switching {
                    self.account_setup = AccountSetup::Confirmed;
                }
                self.active_modal = ActiveModal::RegionMismatch(notice);
            }
            AccountSwitchOutcome::Cancelled => {
                if was_switching {
                    self.account_setup = AccountSetup::Confirmed;
                }
            }
            AccountSwitchOutcome::Failed(message) => {
                if was_switching {
                    self.account_setup = AccountSetup::Confirmed;
                }
                log::warn!("account switch failed: {message}");
            }
        }
    }

    fn subscribe_operation(
        &self,
        service: &OperationService,
        generation: u64,
    ) -> OperationSnapshot {
        let rx = service.subscribe();
        let initial = rx.try_recv().unwrap_or_else(|_| OperationSnapshot::idle());
        if let Some(handle) = self.handle.clone() {
            std::thread::Builder::new()
                .name("spatula-operation-events".to_owned())
                .spawn(move || {
                    while let Ok(snapshot) = rx.recv() {
                        handle.update(move |state, tx| {
                            state.on_operation_snapshot(generation, snapshot, tx);
                        });
                    }
                })
                .ok();
        }
        initial
    }

    fn on_operation_snapshot(&mut self, generation: u64, snapshot: OperationSnapshot, tx: &mut Tx) {
        let (is_launch_completed, config_and_track) = {
            let BootstrapState::Ready(runtime) = &mut self.bootstrap else {
                return;
            };
            if runtime.generation != generation {
                return;
            }
            let was_active = runtime.snapshot.phase.is_active();
            let now_ready = snapshot.phase == OperationPhase::Ready
                && snapshot.request == Some(OperationRequest::Run);
            let logged_out = matches!(
                snapshot.phase,
                OperationPhase::Completed | OperationPhase::Ready
            ) && snapshot.request == Some(OperationRequest::Logout);
            runtime.snapshot = snapshot;
            if logged_out {
                self.account_setup = AccountSetup::SignedOut { error: None };
                self.active_popover = ActivePopover::None;
                self.active_modal = ActiveModal::None;
                self.running_game = None;
                self.tray.sync_game_running(false);
                return;
            }
            (
                was_active && now_ready,
                (
                    runtime.config.clone(),
                    runtime.config.preferences.release_track(),
                ),
            )
        };

        if is_launch_completed {
            self.enter_running_game(config_and_track.0, config_and_track.1, true, tx);
        }
    }

    fn enter_running_game(
        &mut self,
        config: RuntimeConfig,
        track: ReleaseTrack,
        from_fresh_launch: bool,
        _tx: &mut Tx,
    ) {
        self.monitor_generation = self.monitor_generation.wrapping_add(1);
        let monitor_gen = self.monitor_generation;
        let waiting_for_window = from_fresh_launch;
        let launch_started_at = self.launch_started_at.unwrap_or_else(SystemTime::now);
        self.running_game = Some(RunningGame {
            started_at: Instant::now(),
            waiting_for_window,
            stopping: false,
            monitor_generation: monitor_gen,
        });
        self.active_popover = ActivePopover::None;
        self.tray.sync_game_running(true);

        let Some(handle) = self.handle.clone() else {
            return;
        };
        std::thread::Builder::new()
            .name("spatula-game-monitor".to_owned())
            .spawn(move || {
                // Grace period right after launch so shipping process registration settles.
                let grace_until = Instant::now() + Duration::from_secs(5);
                // Bounded ceiling for cold D3D12/shader startup before hiding anyway.
                let window_wait_deadline = Instant::now() + Duration::from_secs(60);
                let started = Instant::now();
                let mut waiting = waiting_for_window;
                let mut last_minutes = 0u64;
                loop {
                    let poll = if waiting {
                        Duration::from_millis(250)
                    } else {
                        Duration::from_secs(1)
                    };
                    std::thread::sleep(poll);
                    let running = is_managed_game_running(&config, track);
                    if !running && Instant::now() >= grace_until {
                        // The game closed, but Wine and the client-config proxy
                        // still hold the managed runtime for a few seconds. Stay
                        // in "Stopping…" until it is released so Play cannot hit
                        // a process conflict.
                        handle.update(move |state, _| {
                            if let Some(game) = state.running_game.as_mut()
                                && game.monitor_generation == monitor_gen
                            {
                                game.stopping = true;
                            }
                        });
                        if wait_for_session_drain(&config, track, true) == DrainOutcome::Resumed {
                            handle.update(move |state, _| {
                                if let Some(game) = state.running_game.as_mut()
                                    && game.monitor_generation == monitor_gen
                                {
                                    game.stopping = false;
                                }
                            });
                            continue;
                        }
                        handle.update(move |state, _| {
                            if state
                                .running_game
                                .as_ref()
                                .is_some_and(|g| g.monitor_generation == monitor_gen)
                            {
                                state.running_game = None;
                                state.launch_started_at = None;
                                state.tray.sync_game_running(false);
                            }
                        });
                        break;
                    }
                    if waiting {
                        let window_ready = is_managed_game_window_visible(&config, track)
                            || has_game_window_opened_in_log(&config, launch_started_at)
                            || Instant::now() >= window_wait_deadline;
                        if window_ready {
                            waiting = false;
                            handle.update(move |state, tx| {
                                state.on_game_window_appeared(monitor_gen, tx);
                            });
                        }
                    }
                    let mins = started.elapsed().as_secs() / 60;
                    if mins != last_minutes {
                        last_minutes = mins;
                        // The label derives from `started_at`; this only redraws it.
                        handle.update(|_, _| {});
                    }
                }
            })
            .ok();
    }

    fn on_game_window_appeared(&mut self, monitor_gen: u64, tx: &mut Tx) {
        let should_hide = {
            let Some(game) = self.running_game.as_mut() else {
                return;
            };
            if game.monitor_generation != monitor_gen || !game.waiting_for_window {
                return;
            }
            game.waiting_for_window = false;
            self.on_game_launch() == OnGameLaunch::MinimizeToTray
        };
        if should_hide {
            tx.close_window();
        }
    }

    pub fn request_primary_action(&mut self) {
        self.active_popover = ActivePopover::None;
        if self.running_game.is_some() {
            return;
        }
        let Some(model) = self.current_model() else {
            return;
        };
        match model.channel.state {
            super::model::ChannelState::Absent => {
                self.open_install_location(InstallIntent::FirstInstall);
            }
            super::model::ChannelState::Foreign => {
                self.open_install_location(InstallIntent::ChangeFolder);
            }
            _ => {
                if let Some(request) = model.channel.primary_request() {
                    self.dispatch_operation(request);
                }
            }
        }
    }

    pub fn dispatch_operation(&mut self, request: OperationRequest) {
        self.active_popover = ActivePopover::None;
        if self.running_game.is_some()
            && matches!(
                request,
                OperationRequest::Run
                    | OperationRequest::Ensure
                    | OperationRequest::Repair
                    | OperationRequest::Verify
            )
        {
            return;
        }
        if request == OperationRequest::Run {
            self.launch_started_at = Some(SystemTime::now());
        }
        if let BootstrapState::Ready(runtime) = &self.bootstrap {
            let _ = runtime.operation.request(request);
        }
    }

    pub fn cancel_active_operation(&mut self, tx: &mut Tx) {
        if self
            .running_game
            .as_ref()
            .is_some_and(|g| g.waiting_for_window)
        {
            self.request_stop_game(tx);
            return;
        }
        if let BootstrapState::Ready(runtime) = &self.bootstrap {
            let _ = runtime.operation.cancel();
        }
    }

    pub fn request_stop_game(&mut self, _tx: &mut Tx) {
        let Some(game) = self.running_game.as_mut() else {
            return;
        };
        if game.stopping {
            return;
        }
        game.stopping = true;
        let monitor_gen = game.monitor_generation;
        let Some(config) = self.runtime_config().cloned() else {
            return;
        };
        let track = config.preferences.release_track();
        let Some(handle) = self.handle.clone() else {
            return;
        };
        std::thread::Builder::new()
            .name("spatula-stop-game".to_owned())
            .spawn(move || {
                let _ = stop_managed_game(&config, track);
                let _ = wait_for_session_drain(&config, track, false);
                handle.update(move |state, _| {
                    if state
                        .running_game
                        .as_ref()
                        .is_some_and(|g| g.monitor_generation == monitor_gen)
                    {
                        state.running_game = None;
                        state.tray.sync_game_running(false);
                    }
                });
            })
            .ok();
    }

    pub fn request_logout(&mut self) {
        self.active_popover = ActivePopover::None;
        self.active_modal = ActiveModal::None;
        if !matches!(self.account_setup, AccountSetup::Confirmed) {
            return;
        }
        if let BootstrapState::Ready(runtime) = &self.bootstrap {
            let _ = runtime.operation.request(OperationRequest::Logout);
        }
    }

    pub fn open_install_location(&mut self, intent: InstallIntent) {
        self.active_popover = ActivePopover::None;
        let current = self
            .runtime_config()
            .map(|c| c.preferences.data_root().to_path_buf())
            .or_else(|| production_data_directory().ok())
            .unwrap_or_else(|| PathBuf::from("/"));
        let modal = InstallLocationModal::new(intent, current.clone());
        self.active_modal = ActiveModal::InstallLocation(modal);
        self.validate_install_path(current);
    }

    pub fn pick_install_folder(&mut self) {
        let ActiveModal::InstallLocation(modal) = &mut self.active_modal else {
            return;
        };
        if modal.picking_folder {
            return;
        }
        modal.picking_folder = true;
        let start = modal.draft_path.clone();
        let Some(handle) = self.handle.clone() else {
            return;
        };
        std::thread::Builder::new()
            .name("spatula-folder-picker".to_owned())
            .spawn(move || {
                let mut dialog = rfd::FileDialog::new();
                if start.is_dir() {
                    dialog = dialog.set_directory(&start);
                } else if let Some(parent) = start.parent().filter(|p| p.is_dir()) {
                    dialog = dialog.set_directory(parent);
                }
                let picked = dialog.pick_folder();
                handle.update(move |state, _| {
                    if let ActiveModal::InstallLocation(modal) = &mut state.active_modal {
                        modal.picking_folder = false;
                        if let Some(path) = picked {
                            modal.draft_path = path.clone();
                            modal.available_bytes = available_disk_space(&path);
                            modal.error = None;
                            state.validate_install_path(path);
                        }
                    }
                });
            })
            .ok();
    }

    fn validate_install_path(&mut self, path: PathBuf) {
        let ActiveModal::InstallLocation(modal) = &mut self.active_modal else {
            return;
        };
        modal.validation_generation = modal.validation_generation.wrapping_add(1);
        let validation_gen = modal.validation_generation;
        modal.validation = DraftValidation::Checking;
        let Some(handle) = self.handle.clone() else {
            return;
        };
        std::thread::Builder::new()
            .name("spatula-path-validate".to_owned())
            .spawn(move || {
                let result = StorageLayout::new(&path);
                let avail = available_disk_space(&path);
                handle.update(move |state, _| {
                    if let ActiveModal::InstallLocation(modal) = &mut state.active_modal
                        && modal.validation_generation == validation_gen
                    {
                        modal.available_bytes = avail;
                        modal.validation = match result {
                            Ok(_) => DraftValidation::Valid,
                            Err(failure) => DraftValidation::Invalid(failure),
                        };
                    }
                });
            })
            .ok();
    }

    pub fn confirm_install_location(&mut self) {
        let Some(current_prefs) = self.runtime_config().map(|c| c.preferences.clone()) else {
            return;
        };
        let (intent, chosen_path) = {
            let ActiveModal::InstallLocation(modal) = &mut self.active_modal else {
                return;
            };
            if !modal.can_confirm() {
                return;
            }
            modal.applying = true;
            modal.error = None;
            (modal.intent, modal.draft_path.clone())
        };

        // Fast path: user confirmed the existing folder during FirstInstall -> begin install right away!
        if intent == InstallIntent::FirstInstall && chosen_path == current_prefs.data_root() {
            self.active_modal = ActiveModal::None;
            self.dispatch_operation(OperationRequest::Ensure);
            return;
        }

        let Some(handle) = self.handle.clone() else {
            return;
        };
        std::thread::Builder::new()
            .name("spatula-relocate".to_owned())
            .spawn(move || {
                let result = relocate_preferences(chosen_path, &current_prefs, intent);
                handle.update(move |state, tx| match result {
                    Ok((config, service)) => {
                        state.runtime_generation = state.runtime_generation.wrapping_add(1);
                        let generation = state.runtime_generation;
                        let mut snapshot = state.subscribe_operation(&service, generation);
                        let next_request = if intent == InstallIntent::FirstInstall {
                            OperationRequest::Ensure
                        } else {
                            OperationRequest::Inspect
                        };
                        if let Ok(op_id) = service.request(next_request) {
                            snapshot.operation_id = Some(op_id);
                            snapshot.request = Some(next_request);
                            snapshot.phase = OperationPhase::ResolvingTarget;
                        }
                        state.bootstrap = BootstrapState::Ready(Box::new(AppRuntime {
                            config,
                            operation: service,
                            snapshot,
                            generation,
                        }));
                        state.active_modal = ActiveModal::None;
                        if matches!(intent, InstallIntent::RegionSwitch(_)) {
                            state.start_sign_in();
                        }
                        tx.instant();
                    }
                    Err(failure) => {
                        if let ActiveModal::InstallLocation(modal) = &mut state.active_modal {
                            modal.applying = false;
                            modal.error = Some(failure.message());
                        }
                    }
                });
            })
            .ok();
    }

    pub fn set_on_game_launch(&mut self, value: OnGameLaunch) {
        if let Some(mock) = &mut self.scene_mock {
            mock.on_game_launch = value;
            return;
        }
        if let BootstrapState::Ready(runtime) = &mut self.bootstrap {
            runtime.config.preferences = runtime
                .config
                .preferences
                .clone()
                .with_on_game_launch(value);
            save_preferences_if_persisted(&runtime.config);
        }
    }

    pub fn set_close_action(&mut self, value: CloseWindowAction) {
        if let Some(mock) = &mut self.scene_mock {
            mock.close_action = value;
            return;
        }
        if let BootstrapState::Ready(runtime) = &mut self.bootstrap {
            runtime.config.preferences =
                runtime.config.preferences.clone().with_close_action(value);
            save_preferences_if_persisted(&runtime.config);
        }
    }

    pub fn open_install_folder(&self, tx: &mut Tx) {
        if let Some(config) = self.runtime_config() {
            let track = config.preferences.release_track();
            let dir = config.storage.channel_install(track.channel());
            let target = if dir.exists() {
                dir
            } else {
                config.storage.data_root().to_path_buf()
            };
            let _ = tx.open_path(&target);
        }
    }

    pub fn open_logs_folder(&self, tx: &mut Tx) {
        if let Some(config) = self.runtime_config() {
            let dir = client_log_directory(config);
            let _ = tx.open_path(&dir);
        }
    }

    pub fn on_close_request(&mut self, tx: &mut Tx) -> CloseResponse {
        let close_action = self.close_action();
        let should_tray =
            close_action == CloseWindowAction::SendToTray || self.running_game.is_some();
        if should_tray {
            self.active_popover = ActivePopover::None;
            CloseResponse::Close
        } else {
            self.request_quit(tx);
            CloseResponse::Close
        }
    }

    pub fn request_quit(&mut self, tx: &mut Tx) {
        self.tray.shutdown();
        tx.quit();
    }

    pub fn runtime_config(&self) -> Option<&RuntimeConfig> {
        match &self.bootstrap {
            BootstrapState::Ready(runtime) => Some(&runtime.config),
            _ => None,
        }
    }

    pub fn on_game_launch(&self) -> OnGameLaunch {
        if let Some(mock) = &self.scene_mock {
            return mock.on_game_launch;
        }
        self.runtime_config()
            .map(|c| c.preferences.on_game_launch())
            .unwrap_or_default()
    }

    pub fn close_action(&self) -> CloseWindowAction {
        if let Some(mock) = &self.scene_mock {
            return mock.close_action;
        }
        self.runtime_config()
            .map(|c| c.preferences.close_action())
            .unwrap_or_default()
    }

    pub fn install_root_display(&self) -> String {
        if let Some(mock) = &self.scene_mock {
            return mock.install_root.display().to_string();
        }
        self.runtime_config()
            .map(|c| c.preferences.data_root().display().to_string())
            .unwrap_or_else(|| "Not configured".to_owned())
    }

    pub fn account_display(&self) -> Option<String> {
        if let Some(mock) = &self.scene_mock {
            return mock.account.clone();
        }
        match &self.bootstrap {
            BootstrapState::Loading => self
                .preloaded_account
                .as_ref()
                .map(AccountIdentity::display_name),
            BootstrapState::Ready(rt) => match &self.account_setup {
                AccountSetup::Resuming { remembered, .. } => remembered
                    .as_ref()
                    .or(self.preloaded_account.as_ref())
                    .map(AccountIdentity::display_name),
                AccountSetup::Confirmed | AccountSetup::Switching { .. } => rt
                    .snapshot
                    .account
                    .as_ref()
                    .map(AccountIdentity::display_name),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn current_track(&self) -> ReleaseTrack {
        if let Some(mock) = &self.scene_mock {
            return mock.track;
        }
        self.runtime_config()
            .map(|c| c.preferences.release_track())
            .or(self.preloaded_track)
            .unwrap_or_else(ReleaseTrack::pbe)
    }

    pub fn current_model(&self) -> Option<AppModel> {
        if let Some(mock) = &self.scene_mock {
            return Some(mock.model.clone());
        }
        match &self.bootstrap {
            BootstrapState::Ready(rt) => Some(AppModel::from_snapshot_for(
                rt.snapshot.clone(),
                rt.config.preferences.release_track(),
            )),
            _ => None,
        }
    }

    pub fn running_minutes(&self) -> Option<u64> {
        if let Some(mock) = &self.scene_mock {
            return mock.running_minutes;
        }
        self.running_game
            .as_ref()
            .filter(|g| !g.waiting_for_window)
            .map(|g| g.started_at.elapsed().as_secs() / 60)
    }

    pub fn is_stopping_game(&self) -> bool {
        self.running_game.as_ref().is_some_and(|g| g.stopping)
    }

    pub fn is_starting_game(&self) -> bool {
        if let Some(mock) = &self.scene_mock {
            return mock.starting;
        }
        if self
            .running_game
            .as_ref()
            .is_some_and(|g| g.waiting_for_window)
        {
            return true;
        }
        self.current_model().is_some_and(|m| is_starting_model(&m))
    }

    pub fn dismiss_transient(&mut self) -> bool {
        if self.active_popover != ActivePopover::None {
            self.active_popover = ActivePopover::None;
            return true;
        }
        if !matches!(self.active_modal, ActiveModal::None) {
            self.active_modal = ActiveModal::None;
            return true;
        }
        false
    }
}

// ---------------------------------------------------------------------------
// Deterministic Scenes for Headless Verification (`--snap` / `--tree`)
// ---------------------------------------------------------------------------

pub type SceneEntry = (&'static str, fn(&mut LauncherState));

pub const SCENES: &[SceneEntry] = &[
    ("signed-out", scene_signed_out),
    ("checking", scene_checking),
    ("install", scene_install),
    ("install-prompt", scene_install_prompt),
    ("updating", scene_updating),
    ("ready", scene_ready),
    ("starting", scene_starting),
    ("running", scene_running),
    ("popovers", scene_popovers),
    ("settings", scene_settings),
    ("branches", scene_branches),
];

fn mock_health(classification: InstallationHealth) -> HealthReport {
    HealthReport {
        classification,
        missing: Vec::new(),
        damaged: Vec::new(),
        obsolete: Vec::new(),
    }
}

fn mock_base_scene(
    screen: SceneScreen,
    snapshot: OperationSnapshot,
    track: ReleaseTrack,
) -> SceneMock {
    SceneMock {
        screen,
        account: (screen != SceneScreen::SignedOut).then(|| "Player#BR1".to_owned()),
        track,
        model: AppModel::from_snapshot_for(snapshot, track),
        install_root: PathBuf::from("/home/user/.local/share/spatula"),
        on_game_launch: OnGameLaunch::MinimizeToTray,
        close_action: CloseWindowAction::SendToTray,
        running_minutes: None,
        starting: false,
        show_tray_preview: false,
        branches_preview: false,
    }
}

fn scene_signed_out(s: &mut LauncherState) {
    s.scene_mock = Some(mock_base_scene(
        SceneScreen::SignedOut,
        OperationSnapshot::idle(),
        ReleaseTrack::pbe(),
    ));
}

fn mock_active_snapshot(
    id: u64,
    request: OperationRequest,
    phase: OperationPhase,
) -> OperationSnapshot {
    let mut snap = OperationSnapshot::idle();
    snap.operation_id = Some(id);
    snap.request = Some(request);
    snap.phase = phase;
    snap
}

fn scene_checking(s: &mut LauncherState) {
    let mut snap = mock_active_snapshot(
        1,
        OperationRequest::Inspect,
        OperationPhase::ResolvingTarget,
    );
    snap.local_installation = Some(LocalInstallInspection {
        status: LocalInstallStatus::Owned,
        installed_release_version: Some("16.12.7801".to_owned()),
    });
    s.scene_mock = Some(mock_base_scene(
        SceneScreen::Resuming,
        snap,
        ReleaseTrack::pbe(),
    ));
}

fn scene_install(s: &mut LauncherState) {
    let mut snap = OperationSnapshot::idle();
    snap.local_installation = Some(LocalInstallInspection {
        status: LocalInstallStatus::Absent,
        installed_release_version: None,
    });
    snap.health = Some(mock_health(InstallationHealth::Absent));
    s.scene_mock = Some(mock_base_scene(
        SceneScreen::Main,
        snap,
        ReleaseTrack::pbe(),
    ));
}

fn scene_install_prompt(s: &mut LauncherState) {
    scene_install(s);
    let mut modal = InstallLocationModal::new(
        InstallIntent::FirstInstall,
        PathBuf::from("/home/user/.local/share/spatula"),
    );
    modal.available_bytes = Some(142_400_000_000);
    s.active_modal = ActiveModal::InstallLocation(modal);
}

fn scene_updating(s: &mut LauncherState) {
    let mut snap = mock_active_snapshot(
        2,
        OperationRequest::Ensure,
        OperationPhase::ReconcilingInstallation,
    );
    snap.current_release_version = Some("16.13.7842".to_owned());
    snap.progress = Some(OperationProgress {
        stage: ProgressStage::Download,
        completed: 1_420_000_000,
        total: Some(2_210_000_000),
    });
    s.details_expanded = true;
    s.scene_mock = Some(mock_base_scene(
        SceneScreen::Main,
        snap,
        ReleaseTrack::pbe(),
    ));
}

fn scene_ready(s: &mut LauncherState) {
    let mut snap = OperationSnapshot::idle();
    snap.local_installation = Some(LocalInstallInspection {
        status: LocalInstallStatus::Owned,
        installed_release_version: Some("16.13.7842".to_owned()),
    });
    snap.current_release_version = Some("16.13.7842".to_owned());
    snap.health = Some(mock_health(InstallationHealth::Current));
    s.scene_mock = Some(mock_base_scene(
        SceneScreen::Main,
        snap,
        ReleaseTrack::pbe(),
    ));
}

fn scene_starting(s: &mut LauncherState) {
    let mut snap = mock_active_snapshot(3, OperationRequest::Run, OperationPhase::StartingClient);
    snap.local_installation = Some(LocalInstallInspection {
        status: LocalInstallStatus::Owned,
        installed_release_version: Some("16.13.7842".to_owned()),
    });
    snap.current_release_version = Some("16.13.7842".to_owned());
    snap.health = Some(mock_health(InstallationHealth::Current));
    let mut mock = mock_base_scene(SceneScreen::Main, snap, ReleaseTrack::pbe());
    mock.starting = true;
    s.scene_mock = Some(mock);
}

fn scene_running(s: &mut LauncherState) {
    scene_ready(s);
    if let Some(mock) = &mut s.scene_mock {
        mock.running_minutes = Some(14);
    }
}

fn scene_popovers(s: &mut LauncherState) {
    scene_ready(s);
    s.active_popover = ActivePopover::Account;
}

fn scene_settings(s: &mut LauncherState) {
    scene_ready(s);
    s.active_modal = ActiveModal::Settings;
}

fn scene_branches(s: &mut LauncherState) {
    scene_ready(s);
    s.active_modal = ActiveModal::RegionMismatch(RegionNotice {
        account: LiveRegion::Euw1,
        installed: LiveRegion::Br1,
    });
}

// ---------------------------------------------------------------------------
// Background helpers (zero UI thread blocking)
// ---------------------------------------------------------------------------

struct StartupHints {
    artwork: Option<DecodedArtwork>,
    account: Option<AccountIdentity>,
    track: ReleaseTrack,
}

/// Fast read-only startup peek so frame 0 renders the cached seasonal artwork,
/// remembered account, and channel badge immediately with zero flash.
fn preload_startup_hints() -> Option<StartupHints> {
    let (storage, track) = if std::env::var_os("SPATULA_CONFIGURATION_SOURCE").is_some() {
        let config = runtime_config_from_environment().ok()?;
        let track = config.preferences.release_track();
        (config.storage, track)
    } else {
        let store = FilePreferencesStore::production().ok()?;
        let PreferencesLoad::Loaded(prefs) = store.load() else {
            return None;
        };
        let track = prefs.release_track();
        let storage = StorageLayout::new(prefs.data_root()).ok()?;
        (storage, track)
    };
    if !has_saved_session(&storage) {
        return None;
    }
    let artwork = load_cached(&storage.seasonal_banner_cache());
    let account = AccountIdentityStore::new(storage.account_identity()).load();
    Some(StartupHints {
        artwork,
        account,
        track,
    })
}

enum BootstrapOutcome {
    Ready(RuntimeConfig, OperationService),
    Invalid(BootstrapFailure),
    ExplicitError(LauncherError),
}

fn run_bootstrap(handle: AppHandle<LauncherState>) {
    let outcome = load_bootstrap();
    let (setup, resume) = match &outcome {
        BootstrapOutcome::Ready(config, _) if has_saved_session(&config.storage) => {
            let remembered = AccountIdentityStore::new(config.storage.account_identity()).load();
            let cancellation = CancellationToken::new();
            let resume = (config.clone(), cancellation.clone());
            let setup = AccountSetup::Resuming {
                remembered,
                cancellation,
            };
            (setup, Some(resume))
        }
        _ => (AccountSetup::SignedOut { error: None }, None),
    };

    // Rune drains updates in order, so resume can overlap UI initialization.
    handle.update(move |state, tx| state.on_bootstrapped(outcome, setup, tx));
    if let Some((config, token)) = resume {
        run_account_setup(handle, config, token, false);
    }
}

fn load_bootstrap() -> BootstrapOutcome {
    if std::env::var_os("SPATULA_CONFIGURATION_SOURCE").is_some() {
        return match runtime_config_from_environment()
            .and_then(|config| build_account_setup_service(&config).map(|svc| (config, svc)))
        {
            Ok((config, svc)) => BootstrapOutcome::Ready(config, svc),
            Err(error) => BootstrapOutcome::ExplicitError(error),
        };
    }

    let store = match FilePreferencesStore::production() {
        Ok(store) => store,
        Err(failure) => return BootstrapOutcome::Invalid(BootstrapFailure::Preferences(failure)),
    };
    match store.load() {
        PreferencesLoad::Missing => match production_data_directory()
            .map_err(BootstrapFailure::Preferences)
            .and_then(|root| {
                LauncherPreferences::new(root, "en_US").map_err(BootstrapFailure::Preferences)
            })
            .and_then(prepare_and_save_runtime)
        {
            Ok((config, svc)) => BootstrapOutcome::Ready(config, svc),
            Err(failure) => BootstrapOutcome::Invalid(failure),
        },
        PreferencesLoad::Invalid(failure) => {
            BootstrapOutcome::Invalid(BootstrapFailure::Preferences(failure))
        }
        PreferencesLoad::Loaded(preferences) => {
            match RuntimeConfig::from_preferences(preferences) {
                Err(failure) => BootstrapOutcome::Invalid(BootstrapFailure::Preferences(failure)),
                Ok(config) => match build_account_setup_service(&config) {
                    Ok(svc) => BootstrapOutcome::Ready(config, svc),
                    Err(error) => BootstrapOutcome::Invalid(BootstrapFailure::Runtime(error)),
                },
            }
        }
    }
}

fn prepare_and_save_runtime(
    preferences: LauncherPreferences,
) -> Result<(RuntimeConfig, OperationService), BootstrapFailure> {
    let config = RuntimeConfig::from_preferences(preferences.clone())
        .map_err(BootstrapFailure::Preferences)?;
    let operation = build_account_setup_service(&config).map_err(BootstrapFailure::Runtime)?;
    FilePreferencesStore::production()
        .map_err(BootstrapFailure::Preferences)?
        .save(&preferences)
        .map_err(BootstrapFailure::Preferences)?;
    Ok((config, operation))
}

fn relocate_preferences(
    root: PathBuf,
    current: &LauncherPreferences,
    intent: InstallIntent,
) -> Result<(RuntimeConfig, OperationService), BootstrapFailure> {
    let mut preferences = current
        .with_data_root(root)
        .map_err(BootstrapFailure::Preferences)?;
    if matches!(intent, InstallIntent::RegionSwitch(_)) {
        preferences = preferences
            .with_selection(TftChannel::Pbe, None)
            .map_err(BootstrapFailure::Preferences)?;
    }
    let config = RuntimeConfig::from_preferences(preferences.clone())
        .map_err(BootstrapFailure::Preferences)?;
    recover_account_profiles(&config.storage).map_err(BootstrapFailure::Runtime)?;
    let operation = match intent {
        InstallIntent::RegionSwitch(_) => {
            build_account_setup_service(&config).map_err(BootstrapFailure::Runtime)?
        }
        InstallIntent::FirstInstall | InstallIntent::ChangeFolder => {
            let store = AccountIdentityStore::new(config.storage.account_identity());
            let track = config.preferences.release_track();
            if let Some(identity) = store.load() {
                build_account_operation_service(&config, track, identity)
                    .map_err(BootstrapFailure::Runtime)?
            } else {
                build_account_setup_service(&config).map_err(BootstrapFailure::Runtime)?
            }
        }
    };
    FilePreferencesStore::production()
        .map_err(BootstrapFailure::Preferences)?
        .save(&preferences)
        .map_err(BootstrapFailure::Preferences)?;
    Ok((config, operation))
}

fn save_preferences_if_persisted(config: &RuntimeConfig) {
    if config.source == ConfigurationSource::PersistedPreferences
        && let Ok(store) = FilePreferencesStore::production()
        && let Err(failure) = store.save(&config.preferences)
    {
        log::warn!("could not save launcher preferences: {failure}");
    }
}

fn run_account_setup(
    handle: AppHandle<LauncherState>,
    config: RuntimeConfig,
    token: CancellationToken,
    interactive: bool,
) {
    let result = setup_account_with_mode(config, &token, interactive);
    handle.update(move |state, tx| {
        // Cancellation or a replacement sign-in can race an already queued result.
        if !token.is_cancelled() {
            state.on_account_setup_finished(result, interactive, tx);
        }
    });
}

fn setup_account_with_mode(
    config: RuntimeConfig,
    cancellation: &CancellationToken,
    interactive: bool,
) -> SilentStartupOutcome {
    let backend = ProductionStartupBackend { interactive };
    run_account_startup(config, &backend, cancellation, interactive)
}

enum AccountSwitchOutcome {
    Switched(StartupReady),
    RegionMismatch(RegionNotice),
    Cancelled,
    Failed(String),
}

fn run_account_switch(
    handle: AppHandle<LauncherState>,
    config: RuntimeConfig,
    token: CancellationToken,
) {
    let outcome = switch_account(&config, &token);
    handle.update(move |state, tx| {
        if !token.is_cancelled() {
            state.on_account_switch_finished(outcome, tx);
        }
    });
}

fn switch_account(
    config: &RuntimeConfig,
    cancellation: &CancellationToken,
) -> AccountSwitchOutcome {
    if cancellation.is_cancelled() {
        return AccountSwitchOutcome::Cancelled;
    }
    if let Err(failure) = recover_account_profiles(&config.storage) {
        return AccountSwitchOutcome::Failed(failure.to_string());
    }
    let observed = probe_account_pending(config, cancellation);
    let (identity, observation) = match observed {
        Ok(value) => value,
        Err(failure) => {
            if cancellation.is_cancelled() || failure.classification() == FailureCode::Cancelled {
                discard_pending_after_switch(config);
                return AccountSwitchOutcome::Cancelled;
            }
            discard_pending_after_switch(config);
            return AccountSwitchOutcome::Failed(failure.to_string());
        }
    };
    if cancellation.is_cancelled() {
        discard_pending_after_switch(config);
        return AccountSwitchOutcome::Cancelled;
    }
    let Ok(track) = release_track_from_observation(&observation) else {
        discard_pending_after_switch(config);
        return AccountSwitchOutcome::Failed(
            "Could not determine whether this Riot account uses PBE or Live.".to_owned(),
        );
    };
    match live_region_mismatch_for_switch(track, config) {
        Ok(Some(notice)) => {
            discard_pending_after_switch(config);
            return AccountSwitchOutcome::RegionMismatch(notice);
        }
        Ok(None) => {}
        Err(message) => {
            discard_pending_after_switch(config);
            return AccountSwitchOutcome::Failed(message);
        }
    }
    let preferences = match config.preferences.clone().with_selection(
        track.channel(),
        track.live_region().or(config.preferences.live_region()),
    ) {
        Ok(preferences) => preferences,
        Err(failure) => {
            discard_pending_after_switch(config);
            return AccountSwitchOutcome::Failed(failure.to_string());
        }
    };
    let new_config =
        match RuntimeConfig::new(config.source, preferences, config.capabilities.clone()) {
            Ok(config) => config,
            Err(failure) => {
                discard_pending_after_switch(config);
                return AccountSwitchOutcome::Failed(failure.to_string());
            }
        };
    let service = match build_switching_operation_service(&new_config, track, identity.clone()) {
        Ok(service) => service,
        Err(failure) => {
            discard_pending_after_switch(config);
            return AccountSwitchOutcome::Failed(failure.to_string());
        }
    };
    if cancellation.is_cancelled() {
        discard_pending_after_switch(config);
        return AccountSwitchOutcome::Cancelled;
    }
    if let Err(failure) = promote_pending_account_profile(&config.storage) {
        let _ = recover_account_profiles(&config.storage);
        return AccountSwitchOutcome::Failed(failure.to_string());
    }
    if new_config.source == ConfigurationSource::PersistedPreferences {
        let saved = FilePreferencesStore::production()
            .and_then(|store| store.save(&new_config.preferences));
        if let Err(failure) = saved {
            let _ = rollback_account_profile_promotion(&config.storage);
            if let Ok(store) = FilePreferencesStore::production() {
                let _ = store.save(&config.preferences);
            }
            return AccountSwitchOutcome::Failed(failure.to_string());
        }
    }
    let account_store = AccountIdentityStore::new(new_config.storage.account_identity());
    if let Err(failure) = account_store.save(&identity) {
        log::warn!(
            "validated account presentation could not be saved: {}",
            failure.code()
        );
    }
    if let Err(failure) = finalize_account_profile_promotion(&config.storage) {
        log::warn!(
            "replaced browser profile cleanup deferred: {}",
            failure.code()
        );
    }
    AccountSwitchOutcome::Switched(StartupReady {
        config: new_config,
        operation: service,
        inspect_operation_id: None,
    })
}

fn live_region_mismatch_for_switch(
    track: ReleaseTrack,
    config: &RuntimeConfig,
) -> Result<Option<RegionNotice>, String> {
    let Some(notice) = live_region_mismatch(track, config.preferences.live_region()) else {
        return Ok(None);
    };
    let root = config.launcher_paths_for(TftChannel::Live).managed_root;
    match crate::updater::inspect_local_install_for(&root, ReleaseTrack::live(notice.installed)) {
        Ok(local) if local.status == LocalInstallStatus::Absent => Ok(None),
        Ok(_) if config.source == ConfigurationSource::Environment => Err(
            "This Live region needs another install location. Check the environment configuration."
                .to_owned(),
        ),
        Ok(_) => Ok(Some(notice)),
        Err(failure) => Err(failure.to_string()),
    }
}

fn discard_pending_after_switch(config: &RuntimeConfig) {
    if let Err(failure) = discard_pending_account_profile(&config.storage) {
        log::warn!(
            "could not discard pending sign-in profile: {}",
            failure.code()
        );
    }
}

fn pixels_from_decoded(art: DecodedArtwork) -> Pixels {
    Pixels::from_rgba(art.width, art.height, art.rgba)
}

pub fn format_bytes_short(bytes: u64) -> String {
    const GB: f64 = 1_000_000_000.0;
    const MB: f64 = 1_000_000.0;
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / GB)
    } else if bytes >= 1_000_000 {
        format!("{:.0} MB", bytes as f64 / MB)
    } else {
        format!("{} KB", bytes / 1000)
    }
}

pub fn format_elapsed_minutes(minutes: u64) -> String {
    if minutes == 0 {
        "< 1m".to_owned()
    } else if minutes < 60 {
        format!("{minutes}m")
    } else {
        format!("{}h {}m", minutes / 60, minutes % 60)
    }
}

pub fn release_version_short(version: &str) -> String {
    let trimmed = version.trim();
    let stripped = trimmed
        .strip_prefix("rls-")
        .or_else(|| trimmed.strip_prefix("RLS-"))
        .or_else(|| trimmed.strip_prefix('v'))
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    if let Some(first) = stripped.split('+').next() {
        let mut parts = first.split('.');
        if let (Some(a), Some(b)) = (parts.next(), parts.next()) {
            return format!("v{a}.{b}");
        }
    }
    format!("v{stripped}")
}

pub fn track_badge_label(track: ReleaseTrack) -> String {
    match track.live_region() {
        Some(region) => format!("Live · {region}"),
        None => "PBE".to_owned(),
    }
}

pub fn activity_label(phase: OperationPhase, stage: Option<ProgressStage>) -> &'static str {
    match (phase, stage) {
        (OperationPhase::ResolvingTarget, _) => "Checking release",
        (OperationPhase::VerifyingInstallation, Some(ProgressStage::Verify)) => "Verifying files",
        (OperationPhase::VerifyingInstallation, _) => "Verifying installation",
        (OperationPhase::ReconcilingInstallation, Some(ProgressStage::Inspect)) => "Checking files",
        (OperationPhase::ReconcilingInstallation, Some(ProgressStage::Download)) => "Downloading",
        (OperationPhase::ReconcilingInstallation, Some(ProgressStage::Materialize)) => {
            "Installing files"
        }
        (
            OperationPhase::ReconcilingInstallation,
            Some(ProgressStage::Verify | ProgressStage::VerifyArtifact),
        ) => "Verifying files",
        (OperationPhase::ReconcilingInstallation, Some(ProgressStage::Commit)) => "Finalizing",
        (OperationPhase::ReconcilingInstallation, _) => "Updating",
        (OperationPhase::PreparingRuntime, Some(ProgressStage::Download)) => "Downloading runtime",
        (OperationPhase::PreparingRuntime, Some(ProgressStage::Extract)) => "Extracting runtime",
        (OperationPhase::PreparingRuntime, _) => "Preparing runtime",
        (OperationPhase::AcquiringAuthorization, _) => "Signing in",
        (OperationPhase::StartingClient | OperationPhase::SupervisingStartup, _) => "Starting TFT",
        (OperationPhase::LoggingOut, _) => "Logging out",
        _ => phase_label(phase),
    }
}

pub fn phase_label(phase: OperationPhase) -> &'static str {
    match phase {
        OperationPhase::Idle => "Idle",
        OperationPhase::ResolvingTarget => "Checking",
        OperationPhase::ReconcilingInstallation => "Updating",
        OperationPhase::VerifyingInstallation => "Verifying",
        OperationPhase::PreparingRuntime => "Preparing runtime",
        OperationPhase::AcquiringAuthorization => "Signing in",
        OperationPhase::StartingClient | OperationPhase::SupervisingStartup => "Starting TFT",
        OperationPhase::LoggingOut => "Logging out",
        OperationPhase::Ready | OperationPhase::Completed => "Ready",
        OperationPhase::Cancelled => "Cancelled",
        OperationPhase::Failed => "Failed",
    }
}

pub fn is_starting_model(m: &AppModel) -> bool {
    let launching_phase = matches!(
        m.operation.phase,
        OperationPhase::AcquiringAuthorization
            | OperationPhase::StartingClient
            | OperationPhase::SupervisingStartup
    );
    let quick_play_check = m.operation.request == Some(OperationRequest::Run)
        && m.channel.state == super::model::ChannelState::Current
        && matches!(
            m.operation.phase,
            OperationPhase::ResolvingTarget | OperationPhase::VerifyingInstallation
        )
        && !matches!(
            m.operation.progress.map(|p| p.stage),
            Some(ProgressStage::Verify)
        );
    launching_phase || quick_play_check
}

#[cfg(test)]
mod tests {
    use super::super::startup::live_region_mismatch;
    use super::*;

    #[test]
    fn play_verification_stays_in_starting_on_cache_hit_but_yields_on_disk_verify() {
        let model_for = |stage: ProgressStage| {
            let mut snap = OperationSnapshot::idle();
            snap.operation_id = Some(4);
            snap.request = Some(OperationRequest::Run);
            snap.phase = OperationPhase::VerifyingInstallation;
            snap.health = Some(mock_health(InstallationHealth::Current));
            snap.progress = Some(OperationProgress {
                stage,
                completed: 500_000,
                total: Some(1_000_000),
            });
            AppModel::from_snapshot_for(snap, ReleaseTrack::pbe())
        };

        assert!(is_starting_model(&model_for(ProgressStage::Inspect)));
        assert!(!is_starting_model(&model_for(ProgressStage::Verify)));
    }

    #[test]
    fn detected_pbe_does_not_conflict_with_an_existing_live_region() {
        assert_eq!(
            live_region_mismatch(ReleaseTrack::pbe(), Some(LiveRegion::Br1)),
            None
        );
        assert_eq!(
            live_region_mismatch(ReleaseTrack::live(LiveRegion::Br1), Some(LiveRegion::Br1)),
            None
        );
        assert_eq!(
            live_region_mismatch(ReleaseTrack::live(LiveRegion::Na1), Some(LiveRegion::Br1)),
            Some(RegionNotice {
                account: LiveRegion::Na1,
                installed: LiveRegion::Br1,
            })
        );
    }

    #[test]
    fn formatting_helpers_are_concise_and_human() {
        assert_eq!(format_bytes_short(6_500_000_000), "6.5 GB");
        assert_eq!(format_bytes_short(420_000_000), "420 MB");
        assert_eq!(format_elapsed_minutes(0), "< 1m");
        assert_eq!(format_elapsed_minutes(14), "14m");
        assert_eq!(format_elapsed_minutes(75), "1h 15m");
        assert_eq!(release_version_short("16.13.7842+build"), "v16.13");
        assert_eq!(release_version_short("rls-19.1.7842+build"), "v19.1");
        assert_eq!(release_version_short("rls-19.1"), "v19.1");
        assert_eq!(track_badge_label(ReleaseTrack::pbe()), "PBE");
        assert_eq!(
            track_badge_label(ReleaseTrack::live(LiveRegion::Br1)),
            "Live · BR1"
        );
    }
}
