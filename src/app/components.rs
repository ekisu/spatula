use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

use eframe::egui::{self, Color32, FontId, RichText, Stroke, Vec2};
use egui_taffy::{TuiBuilderLogic, taffy, tui};
use taffy::prelude::{auto, length, percent};

use super::model::{AppModel, ChannelState};
use crate::channel::{LiveRegion, TftChannel};
use crate::config::{
    ConfigurationSource, FilePreferencesStore, LauncherPreferences, PreferencesFailure,
    PreferencesLoad, PreferencesStore, RuntimeConfig, StorageLayout, production_data_directory,
};
use crate::error::{FailureCode, LauncherError};
use crate::operation::{
    OperationPhase, OperationRequest, OperationService, OperationSnapshot, ProgressStage,
};
use crate::services::{
    build_operation_service, live_region_from_observation, probe_account_region,
    runtime_config_from_environment,
};

const BACKGROUND: Color32 = Color32::from_rgb(16, 19, 19);
const SURFACE: Color32 = Color32::from_rgb(24, 28, 28);
const SURFACE_HIGH: Color32 = Color32::from_rgb(31, 36, 36);
const INK: Color32 = Color32::from_rgb(247, 243, 232);
const MUTED: Color32 = Color32::from_rgb(170, 169, 162);
const FAINT: Color32 = Color32::from_rgb(119, 121, 114);
const LINE: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 28);
const LIME: Color32 = Color32::from_rgb(215, 245, 109);
const LIME_INK: Color32 = Color32::from_rgb(24, 32, 11);
const GREEN: Color32 = Color32::from_rgb(108, 219, 154);
const DANGER: Color32 = Color32::from_rgb(255, 141, 124);

#[derive(Clone, Copy)]
struct ButtonTone {
    fill: Color32,
    hover_fill: Color32,
    pressed_fill: Color32,
    stroke: Stroke,
    hover_stroke: Stroke,
    pressed_stroke: Stroke,
}

const TONE_PRIMARY: ButtonTone = ButtonTone {
    fill: LIME,
    hover_fill: Color32::from_rgb(229, 251, 149),
    pressed_fill: Color32::from_rgb(190, 217, 95),
    stroke: Stroke::NONE,
    hover_stroke: Stroke::NONE,
    pressed_stroke: Stroke::NONE,
};

const TONE_SECONDARY: ButtonTone = ButtonTone {
    fill: SURFACE_HIGH,
    hover_fill: Color32::from_rgb(42, 47, 47),
    pressed_fill: Color32::from_rgb(22, 26, 26),
    stroke: Stroke {
        width: 1.0,
        color: LINE,
    },
    hover_stroke: Stroke {
        width: 1.0,
        color: Color32::from_rgba_unmultiplied_const(255, 255, 255, 44),
    },
    pressed_stroke: Stroke {
        width: 1.0,
        color: LINE,
    },
};

const TONE_DANGER: ButtonTone = ButtonTone {
    fill: SURFACE_HIGH,
    hover_fill: Color32::from_rgb(48, 37, 37),
    pressed_fill: Color32::from_rgb(40, 29, 29),
    stroke: Stroke {
        width: 1.0,
        color: LINE,
    },
    hover_stroke: Stroke {
        width: 1.0,
        color: Color32::from_rgba_unmultiplied_const(255, 141, 124, 60),
    },
    pressed_stroke: Stroke {
        width: 1.0,
        color: LINE,
    },
};

const TONE_GHOST: ButtonTone = ButtonTone {
    fill: Color32::TRANSPARENT,
    hover_fill: Color32::from_rgb(28, 33, 33),
    pressed_fill: Color32::from_rgb(21, 25, 25),
    stroke: Stroke::NONE,
    hover_stroke: Stroke::NONE,
    pressed_stroke: Stroke::NONE,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DraftValidation {
    Missing,
    Validating,
    Valid(StorageLayout),
    Invalid(PreferencesFailure),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BootstrapFailure {
    Preferences(PreferencesFailure),
    Runtime(LauncherError),
}

pub enum BootstrapState {
    Loading,
    Ready(AppRuntime),
    InvalidPreferences(BootstrapFailure),
    ExplicitConfigurationError(LauncherError),
}

pub struct AppRuntime {
    pub config: RuntimeConfig,
    pub operation: OperationService,
    pub snapshot: Arc<Mutex<OperationSnapshot>>,
}

impl AppRuntime {
    fn new(config: RuntimeConfig, operation: OperationService, ctx: &egui::Context) -> Self {
        let snapshot = Arc::new(Mutex::new(OperationSnapshot::idle()));
        let bridge_snapshot = Arc::clone(&snapshot);
        let repaint = ctx.clone();
        let snapshots = operation.subscribe();
        std::thread::Builder::new()
            .name("spatula-ui-snapshots".to_owned())
            .spawn(move || {
                while let Ok(next) = snapshots.recv() {
                    if let Ok(mut current) = bridge_snapshot.lock() {
                        *current = next;
                    }
                    repaint.request_repaint();
                }
            })
            .expect("snapshot bridge thread should start");
        Self {
            config,
            operation,
            snapshot,
        }
    }
}

/// Why an install-location choice was opened.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InstallIntent {
    /// Choose a folder, relocate the runtime, and start installing.
    Install,
    /// Choose a folder and only relocate the runtime (Welcome / Settings).
    Relocate,
    /// Choose a different folder for a region-bound Live install.
    ChangeRegion {
        account: LiveRegion,
        installed: LiveRegion,
    },
}

/// Pending in-app install-location choice. The native folder picker fills the
/// path, `StorageLayout` validates it, and `Use this folder` commits it.
struct InstallLocation {
    open: bool,
    intent: InstallIntent,
    selected_root: Option<PathBuf>,
    validation: DraftValidation,
    generation: u64,
    applying: bool,
    error: Option<String>,
}

impl Default for InstallLocation {
    fn default() -> Self {
        Self {
            open: false,
            intent: InstallIntent::Relocate,
            selected_root: None,
            validation: DraftValidation::Missing,
            generation: 0,
            applying: false,
            error: None,
        }
    }
}

impl InstallLocation {
    fn is_busy(&self) -> bool {
        self.applying || matches!(self.validation, DraftValidation::Validating)
    }
}

/// A detected account region that does not match the configured Live region.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RegionNotice {
    account: LiveRegion,
    installed: LiveRegion,
}

/// Automatic Riot-region resolution for the signed-in account, plus the value
/// shown in the account menu.
#[derive(Default)]
struct RegionState {
    generation: u64,
    probing: bool,
    attempted_account: Option<String>,
    region_account: Option<String>,
    region: Option<LiveRegion>,
}

enum AsyncEvent {
    Bootstrapped(BootstrapResult),
    Picked {
        generation: u64,
        path: PathBuf,
    },
    Validated {
        generation: u64,
        result: Result<StorageLayout, PreferencesFailure>,
    },
    InstallPrepared {
        generation: u64,
        intent: InstallIntent,
        result: Result<(RuntimeConfig, OperationService), BootstrapFailure>,
    },
    AccountRegionProbed {
        generation: u64,
        account_id: String,
        result: Result<LiveRegion, BootstrapFailure>,
    },
    ChannelRegionProbed {
        generation: u64,
        result: Result<LiveRegion, BootstrapFailure>,
    },
    ChannelPrepared {
        generation: u64,
        result: Result<(RuntimeConfig, OperationService), BootstrapFailure>,
    },
}

enum BootstrapResult {
    Ready(RuntimeConfig, OperationService),
    Invalid(BootstrapFailure),
    ExplicitError(LauncherError),
}

pub struct App {
    bootstrap: BootstrapState,
    events: mpsc::SyncSender<AsyncEvent>,
    event_receiver: mpsc::Receiver<AsyncEvent>,
    settings_open: bool,
    install_location: InstallLocation,
    hero_art: egui::TextureHandle,
    channel_generation: u64,
    channel_switching: bool,
    pending_region_notice: Option<RegionNotice>,
    channel_error: Option<String>,
    details_open: bool,
    region: RegionState,
    window_title: Option<String>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        configure_fonts(&cc.egui_ctx);
        configure_style(&cc.egui_ctx);
        let hero_art = load_hero_art(&cc.egui_ctx);
        let (events, event_receiver) = mpsc::sync_channel(16);
        spawn_bootstrap(events.clone(), cc.egui_ctx.clone());
        Self {
            bootstrap: BootstrapState::Loading,
            events,
            event_receiver,
            settings_open: false,
            install_location: InstallLocation::default(),
            hero_art,
            channel_generation: 0,
            channel_switching: false,
            pending_region_notice: None,
            channel_error: None,
            details_open: false,
            region: RegionState::default(),
            window_title: None,
        }
    }

    fn update_window_title(&mut self, ctx: &egui::Context, account: &str) {
        let title = if account.starts_with("Sign in")
            || account.starts_with("Riot sign-in")
            || account.starts_with("Sign-in")
        {
            "Spatula".to_owned()
        } else {
            format!("Spatula — {account}")
        };
        if self.window_title.as_deref() != Some(title.as_str()) {
            self.window_title = Some(title.clone());
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.event_receiver.try_recv() {
            match event {
                AsyncEvent::Bootstrapped(result) => {
                    self.bootstrap = match result {
                        BootstrapResult::Ready(config, operation) => {
                            let runtime = AppRuntime::new(config, operation, ctx);
                            let _ = runtime.operation.request(OperationRequest::Inspect);
                            BootstrapState::Ready(runtime)
                        }
                        BootstrapResult::Invalid(failure) => {
                            BootstrapState::InvalidPreferences(failure)
                        }
                        BootstrapResult::ExplicitError(failure) => {
                            BootstrapState::ExplicitConfigurationError(failure)
                        }
                    };
                }
                AsyncEvent::Picked { generation, path } => {
                    if self.install_location.generation != generation {
                        continue;
                    }
                    self.install_location.selected_root = Some(path.clone());
                    self.install_location.validation = DraftValidation::Validating;
                    self.install_location.error = None;
                    spawn_validation(self.events.clone(), ctx.clone(), generation, path);
                }
                AsyncEvent::Validated { generation, result } => {
                    if self.install_location.generation != generation {
                        continue;
                    }
                    self.install_location.validation = match result {
                        Ok(layout) => DraftValidation::Valid(layout),
                        Err(failure) => DraftValidation::Invalid(failure),
                    };
                }
                AsyncEvent::InstallPrepared {
                    generation,
                    intent,
                    result,
                } => {
                    if self.install_location.generation != generation {
                        continue;
                    }
                    self.install_location.applying = false;
                    match result {
                        Ok((config, operation)) => {
                            let request = match intent {
                                InstallIntent::Install => OperationRequest::Run,
                                InstallIntent::Relocate | InstallIntent::ChangeRegion { .. } => {
                                    OperationRequest::Inspect
                                }
                            };
                            if let InstallIntent::ChangeRegion { account, .. } = intent {
                                self.region.region = Some(account);
                                self.region.region_account = self.region.attempted_account.clone();
                            }
                            let runtime = AppRuntime::new(config, operation, ctx);
                            let _ = runtime.operation.request(request);
                            self.bootstrap = BootstrapState::Ready(runtime);
                            self.install_location = InstallLocation::default();
                            self.pending_region_notice = None;
                        }
                        Err(failure) => {
                            self.install_location.error = Some(bootstrap_failure_text(&failure));
                        }
                    }
                }
                AsyncEvent::AccountRegionProbed {
                    generation,
                    account_id,
                    result,
                } => {
                    if self.region.generation != generation {
                        continue;
                    }
                    self.region.probing = false;
                    if let Ok(region) = result {
                        self.region.region = Some(region);
                        self.region.region_account = Some(account_id);
                        self.apply_resolved_region(region, ctx, false);
                    }
                }
                AsyncEvent::ChannelRegionProbed { generation, result } => {
                    if self.channel_generation != generation {
                        continue;
                    }
                    self.channel_switching = false;
                    match result {
                        Ok(region) => {
                            self.channel_error = None;
                            self.region.region = Some(region);
                            self.region.region_account = self.region.attempted_account.clone();
                            self.apply_resolved_region(region, ctx, true);
                        }
                        Err(failure) => {
                            self.channel_error = Some(bootstrap_failure_text(&failure));
                        }
                    }
                }
                AsyncEvent::ChannelPrepared { generation, result } => {
                    if self.channel_generation != generation {
                        continue;
                    }
                    self.channel_switching = false;
                    match result {
                        Ok((config, operation)) => {
                            if config.preferences.channel() == TftChannel::Live
                                && let Some(region) = config.preferences.live_region()
                            {
                                self.region.region = Some(region);
                                self.region.region_account = self.region.attempted_account.clone();
                            }
                            let runtime = AppRuntime::new(config, operation, ctx);
                            let _ = runtime.operation.request(OperationRequest::Inspect);
                            self.bootstrap = BootstrapState::Ready(runtime);
                            self.channel_error = None;
                        }
                        Err(failure) => {
                            self.channel_error = Some(bootstrap_failure_text(&failure));
                        }
                    }
                }
            }
        }
    }

    fn reset_region(&mut self) {
        let generation = self.region.generation.wrapping_add(1);
        self.region = RegionState {
            generation,
            ..RegionState::default()
        };
    }

    /// Resolve the Riot account's Live region after sign-in (or at startup when
    /// an account presentation record already exists) and surface it later in
    /// the account menu. This never forces the Live route.
    fn maybe_resolve_region(&mut self, account_id: Option<&str>, ctx: &egui::Context) {
        let Some(account_id) = account_id else {
            return;
        };
        if self.region.probing
            || self.region.attempted_account.as_deref() == Some(account_id)
            || self.region.region_account.as_deref() == Some(account_id)
        {
            return;
        }
        let BootstrapState::Ready(runtime) = &self.bootstrap else {
            return;
        };
        self.region.generation = self.region.generation.wrapping_add(1);
        self.region.probing = true;
        self.region.attempted_account = Some(account_id.to_owned());
        if self.region.region_account.as_deref() != Some(account_id) {
            self.region.region = None;
        }
        let generation = self.region.generation;
        let account_id = account_id.to_owned();
        let config = runtime.config.clone();
        let sender = self.events.clone();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("spatula-account-region".to_owned())
            .spawn(move || {
                let result = probe_account_region(&config)
                    .and_then(|observation| live_region_from_observation(&observation))
                    .map_err(BootstrapFailure::Runtime);
                let _ = sender.send(AsyncEvent::AccountRegionProbed {
                    generation,
                    account_id,
                    result,
                });
                repaint.request_repaint();
            })
            .expect("account region probe thread should start");
    }

    /// Act on a freshly resolved account region. A region-bound Live install
    /// for a different region is never reassigned silently; the change-location
    /// branch is surfaced instead.
    fn apply_resolved_region(
        &mut self,
        region: LiveRegion,
        ctx: &egui::Context,
        prepare_live: bool,
    ) {
        let BootstrapState::Ready(runtime) = &self.bootstrap else {
            return;
        };
        let live_selected =
            prepare_live || runtime.config.preferences.channel() == TftChannel::Live;
        if !live_selected {
            return;
        }
        let installed = runtime.config.preferences.live_region();
        if let Some(installed) = installed
            && installed != region
        {
            self.pending_region_notice = Some(RegionNotice {
                account: region,
                installed,
            });
            return;
        }
        if prepare_live {
            self.confirm_live_region(region, ctx);
        }
    }

    fn open_install_location(&mut self, intent: InstallIntent) {
        let BootstrapState::Ready(runtime) = &self.bootstrap else {
            return;
        };
        if runtime.config.source == ConfigurationSource::Environment || runtime.operation.is_busy()
        {
            return;
        }
        self.settings_open = false;
        self.install_location = InstallLocation {
            open: true,
            intent,
            selected_root: Some(runtime.config.storage.data_root().to_path_buf()),
            validation: DraftValidation::Valid(runtime.config.storage.clone()),
            generation: 0,
            applying: false,
            error: None,
        };
    }

    fn open_install_picker(&mut self, ctx: &egui::Context) {
        if !self.install_location.open || self.install_location.applying {
            return;
        }
        self.install_location.generation += 1;
        let generation = self.install_location.generation;
        let seed = self.install_location.selected_root.clone();
        let sender = self.events.clone();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("spatula-directory-picker".to_owned())
            .spawn(move || {
                let mut dialog = rfd::FileDialog::new();
                if let Some(seed) = seed {
                    dialog = dialog.set_directory(seed);
                }
                if let Some(path) = dialog.pick_folder() {
                    let _ = sender.send(AsyncEvent::Picked { generation, path });
                    repaint.request_repaint();
                }
            })
            .expect("directory picker thread should start");
    }

    fn apply_install_location(&mut self, ctx: &egui::Context) {
        if self.install_location.applying
            || self.channel_switching
            || self.pending_region_notice.is_some()
            || matches!(&self.bootstrap, BootstrapState::Ready(runtime) if runtime.operation.is_busy())
        {
            return;
        }
        let Some(root) = self.install_location.selected_root.clone() else {
            return;
        };
        if !matches!(self.install_location.validation, DraftValidation::Valid(_)) {
            return;
        }
        let BootstrapState::Ready(runtime) = &self.bootstrap else {
            return;
        };
        self.install_location.applying = true;
        self.install_location.error = None;
        let preferences = runtime.config.preferences.clone();
        let generation = self.install_location.generation;
        let intent = self.install_location.intent;
        let sender = self.events.clone();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("spatula-install-prepare".to_owned())
            .spawn(move || {
                let result = prepare_relocated_runtime(root, &preferences, intent);
                let _ = sender.send(AsyncEvent::InstallPrepared {
                    generation,
                    intent,
                    result,
                });
                repaint.request_repaint();
            })
            .expect("install preparation thread should start");
    }

    fn select_channel(&mut self, channel: TftChannel, ctx: &egui::Context) {
        let BootstrapState::Ready(runtime) = &self.bootstrap else {
            return;
        };
        if self.channel_switching
            || self.install_location.applying
            || self.pending_region_notice.is_some()
            || runtime.operation.is_busy()
            || runtime.config.preferences.channel() == channel
        {
            return;
        }
        self.channel_generation += 1;
        self.channel_switching = true;
        self.channel_error = None;
        let generation = self.channel_generation;
        let config = runtime.config.clone();
        let sender = self.events.clone();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("spatula-channel-selection".to_owned())
            .spawn(move || {
                if channel == TftChannel::Live {
                    let result = probe_account_region(&config)
                        .and_then(|observation| live_region_from_observation(&observation))
                        .map_err(BootstrapFailure::Runtime);
                    let _ = sender.send(AsyncEvent::ChannelRegionProbed { generation, result });
                } else {
                    let result = prepare_channel_runtime(config, channel, None);
                    let _ = sender.send(AsyncEvent::ChannelPrepared { generation, result });
                }
                repaint.request_repaint();
            })
            .expect("channel selection thread should start");
    }

    /// Commit a region-bound Live selection after the region was confirmed
    /// against the account.
    fn confirm_live_region(&mut self, region: LiveRegion, ctx: &egui::Context) {
        let BootstrapState::Ready(runtime) = &self.bootstrap else {
            return;
        };
        if runtime.operation.is_busy() {
            return;
        }
        self.pending_region_notice = None;
        self.channel_generation += 1;
        self.channel_switching = true;
        self.channel_error = None;
        let generation = self.channel_generation;
        let config = runtime.config.clone();
        let sender = self.events.clone();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("spatula-live-region-confirmation".to_owned())
            .spawn(move || {
                let result = prepare_channel_runtime(config, TftChannel::Live, Some(region));
                let _ = sender.send(AsyncEvent::ChannelPrepared { generation, result });
                repaint.request_repaint();
            })
            .expect("live region confirmation thread should start");
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        ui.options_mut(|options| {
            options.max_passes = std::num::NonZeroUsize::new(3).expect("three is non-zero");
        });
        self.drain_events(ui.ctx());

        let (account, account_id, signed_in, account_region) = match &self.bootstrap {
            BootstrapState::Ready(runtime) => {
                let identity = runtime
                    .snapshot
                    .lock()
                    .ok()
                    .and_then(|snapshot| snapshot.account.clone());
                (
                    identity.as_ref().map_or_else(
                        || account_state(&runtime.snapshot),
                        |value| value.display_name(),
                    ),
                    identity.as_ref().map(|value| value.account_id.clone()),
                    identity.is_some(),
                    self.region
                        .region
                        .or_else(|| runtime.config.preferences.live_region()),
                )
            }
            _ => ("Sign in to continue".to_owned(), None, false, None),
        };
        self.update_window_title(ui.ctx(), &account);
        self.maybe_resolve_region(account_id.as_deref(), ui.ctx());

        let mut action = UiAction::None;
        let ready = matches!(self.bootstrap, BootstrapState::Ready(_))
            && signed_in
            && !self.channel_switching
            && self.pending_region_notice.is_none()
            && !self.install_location.is_busy();
        egui::Panel::top("launcher-topbar")
            .exact_size(68.0)
            .frame(
                egui::Frame::new()
                    .fill(BACKGROUND)
                    .stroke(Stroke::new(1.0, LINE))
                    .inner_margin(egui::Margin {
                        left: 22,
                        right: 23,
                        top: 0,
                        bottom: 0,
                    }),
            )
            .show(ui, |ui| {
                topbar(
                    ui,
                    &mut action,
                    &mut self.settings_open,
                    &account,
                    account_region.map(|region| region.routing_id()),
                    ready,
                );
            });

        let mut details_open = self.details_open;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BACKGROUND)
                    .inner_margin(egui::Margin::same(22)),
            )
            .show(ui, |ui| {
                let panel_action = match &mut self.bootstrap {
                    BootstrapState::Loading => message_screen(
                        ui,
                        "Preparing Spatula",
                        "Loading launcher preferences and services...",
                    ),
                    BootstrapState::Ready(runtime) => {
                        let snapshot = runtime
                            .snapshot
                            .lock()
                            .map(|value| value.clone())
                            .unwrap_or_else(|_| OperationSnapshot::idle());
                        let model = AppModel::from_snapshot_for(
                            snapshot,
                            runtime.config.preferences.release_track(),
                        );
                        if !model.operation.is_active() {
                            details_open = false;
                        }
                        if model.operation.account.is_none() {
                            signed_out_screen(
                                ui,
                                &model,
                                &runtime.operation,
                                &self.hero_art,
                                runtime.config.storage.data_root(),
                                runtime.config.source != ConfigurationSource::Environment
                                    && !runtime.operation.is_busy(),
                            )
                        } else {
                            launcher_panel(
                                ui,
                                &model,
                                &runtime.operation,
                                &self.hero_art,
                                self.channel_switching,
                                self.channel_error.as_deref(),
                                &mut details_open,
                            )
                        }
                    }
                    BootstrapState::InvalidPreferences(failure) => message_screen(
                        ui,
                        "Preferences need attention",
                        &format!(
                            "{} Delete or repair the preferences file, then restart Spatula.",
                            bootstrap_failure_text(failure)
                        ),
                    ),
                    BootstrapState::ExplicitConfigurationError(failure) => message_screen(
                        ui,
                        "Environment configuration is invalid",
                        &format!(
                            "{failure} Check SPATULA_CONFIGURATION_SOURCE and its configured paths, then restart Spatula."
                        ),
                    ),
                };
                if !matches!(panel_action, UiAction::None) {
                    action = panel_action;
                }
            });
        self.details_open = details_open;

        if self.settings_open {
            if let BootstrapState::Ready(runtime) = &self.bootstrap {
                let snapshot = runtime
                    .snapshot
                    .lock()
                    .map(|value| value.clone())
                    .unwrap_or_else(|_| OperationSnapshot::idle());
                let model = AppModel::from_snapshot_for(
                    snapshot,
                    runtime.config.preferences.release_track(),
                );
                let dialog_action = settings_dialog(
                    ui.ctx(),
                    &mut self.settings_open,
                    &runtime.config,
                    &model,
                    &runtime.operation,
                );
                if !matches!(dialog_action, UiAction::None) {
                    action = dialog_action;
                }
            } else {
                self.settings_open = false;
            }
        }

        if self.install_location.open {
            match install_location_dialog(ui.ctx(), &self.install_location) {
                InstallLocationAction::None => {}
                InstallLocationAction::Browse => self.open_install_picker(ui.ctx()),
                InstallLocationAction::Cancel => {
                    self.install_location = InstallLocation::default();
                }
                InstallLocationAction::Apply => self.apply_install_location(ui.ctx()),
            }
        }

        if let Some(notice) = self.pending_region_notice {
            match region_change_dialog(ui.ctx(), notice) {
                RegionChange::Pending => {}
                RegionChange::Cancel => self.pending_region_notice = None,
                RegionChange::ChangeLocation => {
                    self.pending_region_notice = None;
                    self.open_install_location(InstallIntent::ChangeRegion {
                        account: notice.account,
                        installed: notice.installed,
                    });
                }
            }
        }

        match action {
            UiAction::None => {}
            UiAction::OpenInstallLocation(intent) => self.open_install_location(intent),
            UiAction::SelectChannel(channel) => {
                self.settings_open = false;
                self.select_channel(channel, ui.ctx());
            }
            UiAction::SignIn => {
                if let BootstrapState::Ready(runtime) = &self.bootstrap {
                    let _ = runtime.operation.request(OperationRequest::SignIn);
                }
            }
            UiAction::ClearSignInData => {
                if let BootstrapState::Ready(runtime) = &self.bootstrap
                    && runtime
                        .operation
                        .request(OperationRequest::ClearSignInData)
                        .is_ok()
                {
                    self.reset_region();
                }
            }
        }
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        BACKGROUND.to_normalized_gamma_f32()
    }
}

#[derive(Clone, Copy)]
enum UiAction {
    None,
    OpenInstallLocation(InstallIntent),
    SelectChannel(TftChannel),
    SignIn,
    ClearSignInData,
}

fn spawn_bootstrap(sender: mpsc::SyncSender<AsyncEvent>, repaint: egui::Context) {
    std::thread::Builder::new()
        .name("spatula-bootstrap".to_owned())
        .spawn(move || {
            let result = if std::env::var_os("SPATULA_CONFIGURATION_SOURCE").is_some() {
                match runtime_config_from_environment().and_then(|config| {
                    build_operation_service(&config).map(|service| (config, service))
                }) {
                    Ok((config, service)) => BootstrapResult::Ready(config, service),
                    Err(failure) => BootstrapResult::ExplicitError(failure),
                }
            } else {
                match FilePreferencesStore::production() {
                    Err(failure) => {
                        BootstrapResult::Invalid(BootstrapFailure::Preferences(failure))
                    }
                    Ok(store) => match store.load() {
                        PreferencesLoad::Missing => {
                            match production_data_directory()
                                .map_err(BootstrapFailure::Preferences)
                                .and_then(|root| {
                                    LauncherPreferences::new(root, "en_US")
                                        .map_err(BootstrapFailure::Preferences)
                                })
                                .and_then(prepare_and_save_runtime)
                            {
                                Ok((config, service)) => BootstrapResult::Ready(config, service),
                                Err(failure) => BootstrapResult::Invalid(failure),
                            }
                        }
                        PreferencesLoad::Invalid(failure) => {
                            BootstrapResult::Invalid(BootstrapFailure::Preferences(failure))
                        }
                        PreferencesLoad::Loaded(preferences) => {
                            match RuntimeConfig::from_preferences(preferences) {
                                Err(failure) => {
                                    BootstrapResult::Invalid(BootstrapFailure::Preferences(failure))
                                }
                                Ok(config) => match build_operation_service(&config) {
                                    Ok(service) => BootstrapResult::Ready(config, service),
                                    Err(failure) => {
                                        BootstrapResult::Invalid(BootstrapFailure::Runtime(failure))
                                    }
                                },
                            }
                        }
                    },
                }
            };
            let _ = sender.send(AsyncEvent::Bootstrapped(result));
            repaint.request_repaint();
        })
        .expect("bootstrap thread should start");
}

fn spawn_validation(
    sender: mpsc::SyncSender<AsyncEvent>,
    repaint: egui::Context,
    generation: u64,
    path: PathBuf,
) {
    std::thread::Builder::new()
        .name("spatula-storage-validation".to_owned())
        .spawn(move || {
            let result = StorageLayout::new(path);
            let _ = sender.send(AsyncEvent::Validated { generation, result });
            repaint.request_repaint();
        })
        .expect("storage validation thread should start");
}

fn prepare_relocated_runtime(
    root: PathBuf,
    current: &LauncherPreferences,
    intent: InstallIntent,
) -> Result<(RuntimeConfig, OperationService), BootstrapFailure> {
    let preferences = current
        .with_data_root(root)
        .map_err(BootstrapFailure::Preferences)?;
    let preferences = match intent {
        InstallIntent::ChangeRegion { account, .. } => preferences
            .with_selection(TftChannel::Live, Some(account))
            .map_err(BootstrapFailure::Preferences)?,
        InstallIntent::Install | InstallIntent::Relocate => preferences,
    };
    prepare_and_save_runtime(preferences)
}

fn prepare_channel_runtime(
    current: RuntimeConfig,
    channel: TftChannel,
    live_region: Option<LiveRegion>,
) -> Result<(RuntimeConfig, OperationService), BootstrapFailure> {
    let preferences = current
        .preferences
        .clone()
        .with_selection(channel, live_region.or(current.preferences.live_region()))
        .map_err(BootstrapFailure::Preferences)?;
    let config = RuntimeConfig::new(current.source, preferences.clone(), current.capabilities)
        .map_err(BootstrapFailure::Preferences)?;
    let operation = build_operation_service(&config).map_err(BootstrapFailure::Runtime)?;
    if config.source == ConfigurationSource::PersistedPreferences {
        FilePreferencesStore::production()
            .map_err(BootstrapFailure::Preferences)?
            .save(&preferences)
            .map_err(BootstrapFailure::Preferences)?;
    }
    Ok((config, operation))
}

fn prepare_and_save_runtime(
    preferences: LauncherPreferences,
) -> Result<(RuntimeConfig, OperationService), BootstrapFailure> {
    let config = RuntimeConfig::from_preferences(preferences.clone())
        .map_err(BootstrapFailure::Preferences)?;
    let operation = build_operation_service(&config).map_err(BootstrapFailure::Runtime)?;
    FilePreferencesStore::production()
        .map_err(BootstrapFailure::Preferences)?
        .save(&preferences)
        .map_err(BootstrapFailure::Preferences)?;
    Ok((config, operation))
}

fn bootstrap_failure_text(failure: &BootstrapFailure) -> String {
    match failure {
        BootstrapFailure::Preferences(failure) => failure.to_string(),
        BootstrapFailure::Runtime(failure) => failure.to_string(),
    }
}

fn message_screen(ui: &mut egui::Ui, title: &str, description: &str) -> UiAction {
    tui(ui, ui.id().with("message-screen"))
        .reserve_available_space()
        .style(taffy::Style {
            flex_direction: taffy::FlexDirection::Column,
            justify_content: Some(taffy::JustifyContent::Center),
            align_items: Some(taffy::AlignItems::Center),
            gap: length(10.0_f32),
            size: percent(1.0_f32),
            padding: taffy::Rect {
                top: percent(0.0_f32),
                right: percent(0.08_f32),
                bottom: percent(0.18_f32),
                left: percent(0.08_f32),
            },
            ..Default::default()
        })
        .show(|tui| {
            tui.style(taffy::Style {
                margin: taffy::Rect {
                    bottom: length(8.0_f32),
                    ..length(0.0_f32)
                },
                ..Default::default()
            })
            .ui(brand_mark);
            tui.ui(|ui| {
                ui.label(
                    RichText::new(title)
                        .font(FontId::new(34.0, serif_family()))
                        .color(INK),
                );
            });
            tui.style(taffy::Style {
                max_size: taffy::Size {
                    width: length(620.0_f32),
                    height: auto(),
                },
                ..Default::default()
            })
            .egui_layout(egui::Layout::top_down(egui::Align::Center))
            .ui(|ui| {
                ui.add(
                    egui::Label::new(RichText::new(description).color(MUTED).size(14.0))
                        .wrap()
                        .halign(egui::Align::Center),
                );
            });
        });
    UiAction::None
}

fn topbar(
    ui: &mut egui::Ui,
    action: &mut UiAction,
    settings_open: &mut bool,
    account: &str,
    region: Option<&str>,
    ready: bool,
) {
    tui(ui, ui.id().with("topbar-content"))
        .reserve_available_space()
        .style(taffy::Style {
            flex_direction: taffy::FlexDirection::Row,
            justify_content: Some(taffy::JustifyContent::SpaceBetween),
            align_items: Some(taffy::AlignItems::Center),
            size: percent(1.0_f32),
            ..Default::default()
        })
        .show(|tui| {
            tui.style(taffy::Style {
                size: length(32.0_f32),
                ..Default::default()
            })
            .ui(brand_mark);
            if ready {
                tui.style(taffy::Style {
                    flex_direction: taffy::FlexDirection::Row,
                    align_items: Some(taffy::AlignItems::Center),
                    gap: length(12.0_f32),
                    size: taffy::Size {
                        width: auto(),
                        height: length(38.0_f32),
                    },
                    ..Default::default()
                })
                .add(|tui| {
                    tui.style(taffy::Style {
                        size: taffy::Size {
                            width: auto(),
                            height: auto(),
                        },
                        flex_shrink: 0.0,
                        ..Default::default()
                    })
                    .ui(|ui| account_menu(ui, account, region, action));
                    tui.style(taffy::Style {
                        size: length(38.0_f32),
                        ..Default::default()
                    })
                    .ui(|ui| {
                        let response = toned_button(
                            ui,
                            &TONE_SECONDARY,
                            true,
                            Vec2::splat(38.0),
                            egui::Button::new(RichText::new(" ")).corner_radius(11),
                        );
                        paint_gear(ui, response.rect);
                        if response.clicked() {
                            *settings_open = true;
                        }
                    });
                });
            }
        });
}

/// Compact account text button plus the Riot-account dropdown. The region is
/// shown whenever it is known, regardless of the selected channel.
fn account_menu(ui: &mut egui::Ui, account: &str, region: Option<&str>, action: &mut UiAction) {
    let text = format!("{account}  \u{25be}");
    let text_width = ui
        .fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(
                    text.clone(),
                    FontId::new(13.0, egui::FontFamily::Proportional),
                    Color32::PLACEHOLDER,
                )
                .size()
                .x
        })
        .min(280.0);
    let response = toned_button(
        ui,
        &TONE_GHOST,
        true,
        Vec2::new(text_width + 22.0, 34.0),
        egui::Button::new(RichText::new(text).color(INK).size(13.0)).corner_radius(9),
    );
    egui::Popup::menu(&response)
        .width(276.0)
        .gap(8.0)
        .frame(
            egui::Frame::new()
                .fill(SURFACE)
                .stroke(Stroke::new(1.0, LINE))
                .corner_radius(14)
                .inner_margin(egui::Margin::same(14)),
        )
        .show(|ui| {
            ui.set_width(276.0);
            ui.label(
                RichText::new("Riot account")
                    .font(FontId::new(10.0, bold_family()))
                    .color(FAINT),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(account)
                    .font(FontId::new(14.0, bold_family()))
                    .color(INK),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!("Region: {}", region.unwrap_or("not available")))
                    .color(MUTED)
                    .size(12.0),
            );
            ui.add_space(10.0);
            menu_divider(ui);
            ui.add_space(8.0);
            let sign_out = ui.add(
                egui::Button::new(RichText::new("Sign out").color(DANGER).size(13.0))
                    .fill(SURFACE)
                    .stroke(Stroke::NONE)
                    .min_size(Vec2::new(ui.available_width(), 32.0))
                    .corner_radius(9),
            );
            if sign_out.clicked() {
                *action = UiAction::ClearSignInData;
                egui::Popup::close_all(ui.ctx());
            }
        });
}

fn menu_divider(ui: &mut egui::Ui) {
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().line_segment(
        [rect.left_center(), rect.right_center()],
        Stroke::new(1.0, LINE),
    );
}

fn paint_gear(ui: &egui::Ui, rect: egui::Rect) {
    let center = rect.center();
    let painter = ui.painter();
    painter.circle_stroke(center, 6.5, Stroke::new(1.6, MUTED));
    painter.circle_filled(center, 2.2, MUTED);
    for index in 0..8 {
        let angle = index as f32 * std::f32::consts::TAU / 8.0;
        let direction = Vec2::new(angle.cos(), angle.sin());
        painter.line_segment(
            [center + direction * 8.0, center + direction * 10.0],
            Stroke::new(2.0, MUTED),
        );
    }
}

fn account_state(snapshot: &Arc<Mutex<OperationSnapshot>>) -> String {
    let Ok(snapshot) = snapshot.lock() else {
        return "Sign in when you play".to_owned();
    };
    if let Some(account) = &snapshot.account {
        return account.display_name();
    }
    match (snapshot.request, snapshot.phase, snapshot.failure.as_ref()) {
        (Some(OperationRequest::ClearSignInData), OperationPhase::Completed, _) => {
            "Sign-in data cleared".to_owned()
        }
        (Some(OperationRequest::SignIn), _, Some(_)) => "Sign-in failed".to_owned(),
        (Some(OperationRequest::SignIn), OperationPhase::AcquiringAuthorization, _) => {
            "Signing in".to_owned()
        }
        (Some(OperationRequest::SignIn), OperationPhase::Completed, None) => {
            "Riot sign-in ready for reuse".to_owned()
        }
        (Some(OperationRequest::Run | OperationRequest::Launch), _, Some(failure))
            if failure.classification() == FailureCode::Authentication =>
        {
            "Sign-in failed".to_owned()
        }
        (
            Some(OperationRequest::Run | OperationRequest::Launch),
            OperationPhase::AcquiringAuthorization,
            _,
        ) => "Signing in".to_owned(),
        (
            Some(OperationRequest::Run | OperationRequest::Launch),
            OperationPhase::StartingClient
            | OperationPhase::SupervisingStartup
            | OperationPhase::Ready
            | OperationPhase::Completed,
            None,
        ) => "Authorization accepted for current launch".to_owned(),
        _ => "Sign in when you play".to_owned(),
    }
}

fn signed_out_screen(
    ui: &mut egui::Ui,
    model: &AppModel,
    operation: &OperationService,
    hero_art: &egui::TextureHandle,
    data_root: &std::path::Path,
    can_change_location: bool,
) -> UiAction {
    let mut action = UiAction::None;
    let available = ui.available_size();
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(available.x, available.y.max(510.0)),
        egui::Sense::hover(),
    );
    ui.painter().rect_filled(rect, 20.0, BACKGROUND);
    ui.painter()
        .rect_stroke(rect, 20.0, Stroke::new(1.0, LINE), egui::StrokeKind::Inside);
    let narrow = rect.width() < 850.0;
    let left_width = if narrow {
        rect.width() * 0.46
    } else {
        (rect.width() * 0.46).min(470.0)
    };
    let active = operation.is_busy() || model.operation.is_active();
    let signing_in = model.operation.request == Some(OperationRequest::SignIn) && active;

    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
        tui(ui, ui.id().with("signed-out-screen"))
            .reserve_available_space()
            .style(taffy::Style {
                flex_direction: taffy::FlexDirection::Row,
                align_items: Some(taffy::AlignItems::Stretch),
                size: percent(1.0_f32),
                ..Default::default()
            })
            .show(|tui| {
                tui.style(taffy::Style {
                    flex_direction: taffy::FlexDirection::Column,
                    justify_content: Some(taffy::JustifyContent::Center),
                    align_items: Some(taffy::AlignItems::Stretch),
                    gap: length(18.0_f32),
                    padding: taffy::Rect {
                        top: length(30.0_f32),
                        right: length(if narrow { 30.0_f32 } else { 48.0_f32 }),
                        bottom: length(30.0_f32),
                        left: length(if narrow { 30.0_f32 } else { 48.0_f32 }),
                    },
                    size: taffy::Size {
                        width: length(left_width),
                        height: percent(1.0_f32),
                    },
                    flex_shrink: 0.0,
                    ..Default::default()
                })
                .add(|tui| {
                    tui.style(taffy::Style {
                        size: taffy::Size {
                            width: percent(1.0_f32),
                            height: auto(),
                        },
                        ..Default::default()
                    })
                    .ui(|ui| {
                        ui.label(
                            RichText::new("WELCOME TO SPATULA")
                                .font(FontId::new(11.0, bold_family()))
                                .color(LIME),
                        );
                    });
                    tui.style(taffy::Style {
                        size: taffy::Size {
                            width: percent(1.0_f32),
                            height: auto(),
                        },
                        ..Default::default()
                    })
                    .ui(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new("Your next game starts here.")
                                    .font(FontId::new(
                                        if narrow { 38.0 } else { 52.0 },
                                        serif_family(),
                                    ))
                                    .line_height(Some(if narrow { 40.0 } else { 55.0 }))
                                    .color(INK),
                            )
                            .wrap(),
                        );
                    });
                    tui.style(taffy::Style {
                        size: taffy::Size {
                            width: length(170.0_f32),
                            height: length(50.0_f32),
                        },
                        ..Default::default()
                    })
                    .ui(|ui| {
                        let label = if signing_in {
                            "Signing in..."
                        } else {
                            "Sign in with Riot"
                        };
                        let icon = egui::Image::from_bytes(
                            "bytes://riot-games.svg",
                            include_bytes!("../../assets/riot-games.svg").as_slice(),
                        )
                        .fit_to_exact_size(Vec2::splat(22.0));
                        let button = egui::Button::image_and_text(
                            icon,
                            RichText::new(label)
                                .color(LIME_INK)
                                .font(FontId::new(13.0, bold_family())),
                        )
                        .corner_radius(12)
                        .min_size(Vec2::new(170.0, 50.0));
                        if toned_button(ui, &TONE_PRIMARY, !active, Vec2::new(174.0, 50.0), button)
                            .clicked()
                        {
                            action = UiAction::SignIn;
                        }
                    });
                    tui.style(taffy::Style {
                        flex_direction: taffy::FlexDirection::Column,
                        align_items: Some(taffy::AlignItems::Stretch),
                        gap: length(6.0_f32),
                        size: taffy::Size {
                            width: percent(1.0_f32),
                            height: auto(),
                        },
                        ..Default::default()
                    })
                    .add(|tui| {
                        tui.style(taffy::Style {
                            margin: taffy::Rect {
                                top: length(16.0_f32),
                                ..length(0.0_f32)
                            },
                            size: taffy::Size {
                                width: percent(1.0_f32),
                                height: length(1.0_f32),
                            },
                            ..Default::default()
                        })
                        .ui(|ui| {
                            let rect = ui.max_rect();
                            ui.painter().line_segment(
                                [rect.left_center(), rect.right_center()],
                                Stroke::new(1.0, LINE),
                            );
                        });
                        tui.style(taffy::Style {
                            size: taffy::Size {
                                width: percent(1.0_f32),
                                height: auto(),
                            },
                            ..Default::default()
                        })
                        .ui(|ui| {
                            ui.label(RichText::new("Install location").color(MUTED).size(11.0));
                        });
                        tui.style(taffy::Style {
                            flex_direction: taffy::FlexDirection::Row,
                            align_items: Some(taffy::AlignItems::Center),
                            gap: length(10.0_f32),
                            size: taffy::Size {
                                width: percent(1.0_f32),
                                height: auto(),
                            },
                            ..Default::default()
                        })
                        .add(|tui| {
                            tui.style(taffy::Style {
                                flex_grow: 1.0,
                                flex_basis: length(0.0_f32),
                                min_size: taffy::Size {
                                    width: length(0.0_f32),
                                    height: auto(),
                                },
                                ..Default::default()
                            })
                            .ui(|ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(data_root.display().to_string())
                                            .color(INK)
                                            .size(12.0),
                                    )
                                    .truncate(),
                                );
                            });
                            tui.style(taffy::Style {
                                size: taffy::Size {
                                    width: length(72.0_f32),
                                    height: length(28.0_f32),
                                },
                                flex_shrink: 0.0,
                                ..Default::default()
                            })
                            .ui(|ui| {
                                if can_change_location {
                                    if text_link(ui, "Change", INK, 12.0).clicked() {
                                        action =
                                            UiAction::OpenInstallLocation(InstallIntent::Relocate);
                                    }
                                } else {
                                    ui.label(RichText::new("Change").color(FAINT).size(12.0));
                                }
                            });
                        });
                    });
                    tui.style(taffy::Style {
                        size: taffy::Size {
                            width: percent(1.0_f32),
                            height: auto(),
                        },
                        ..Default::default()
                    })
                    .ui(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(
                                    "Your Riot password is never seen or stored by Spatula.",
                                )
                                .color(MUTED)
                                .size(11.0),
                            )
                            .wrap(),
                        );
                    });
                    if model.operation.request == Some(OperationRequest::SignIn)
                        && model.operation.phase == OperationPhase::Failed
                    {
                        tui.style(taffy::Style {
                            size: taffy::Size {
                                width: percent(1.0_f32),
                                height: auto(),
                            },
                            ..Default::default()
                        })
                        .ui(|ui| {
                            ui.label(
                                RichText::new("Sign-in failed. Try again.")
                                    .color(DANGER)
                                    .size(10.0),
                            );
                        });
                    }
                });
                tui.style(taffy::Style {
                    flex_grow: 1.0,
                    flex_basis: length(0.0_f32),
                    min_size: taffy::Size {
                        width: length(0.0_f32),
                        height: percent(1.0_f32),
                    },
                    ..Default::default()
                })
                .ui(|ui| paint_login_art(ui, ui.max_rect(), hero_art));
            });
    });
    action
}

/// The signed-in launcher surface: full-bleed artwork with a bottom/left scrim
/// and a single left-aligned action area. There is no nested card.
fn launcher_panel(
    ui: &mut egui::Ui,
    model: &AppModel,
    operation: &OperationService,
    hero_art: &egui::TextureHandle,
    transitioning: bool,
    channel_error: Option<&str>,
    details_open: &mut bool,
) -> UiAction {
    let available = ui.available_size();
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(available.x, available.y.max(510.0)),
        egui::Sense::hover(),
    );
    paint_hero_art(ui, rect, hero_art);
    let narrow = rect.width() < 850.0;
    let left = if narrow { 28.0_f32 } else { 56.0_f32 };
    let bottom = if narrow { 28.0_f32 } else { 48.0_f32 };
    let content_width = if narrow {
        (rect.width() - left * 2.0).max(0.0)
    } else {
        520.0_f32
    };
    let mut action = UiAction::None;
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
        tui(ui, ui.id().with("launcher-content"))
            .reserve_available_space()
            .style(taffy::Style {
                flex_direction: taffy::FlexDirection::Column,
                justify_content: Some(taffy::JustifyContent::End),
                align_items: Some(taffy::AlignItems::Start),
                gap: length(20.0_f32),
                padding: taffy::Rect {
                    top: length(0.0_f32),
                    right: length(0.0_f32),
                    bottom: length(bottom),
                    left: length(left),
                },
                size: percent(1.0_f32),
                ..Default::default()
            })
            .show(|tui| {
                tui.style(taffy::Style {
                    size: taffy::Size {
                        width: length(content_width),
                        height: auto(),
                    },
                    ..Default::default()
                })
                .ui(|ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new("Enchanted Wilds")
                                .font(FontId::new(
                                    if narrow { 43.0 } else { 57.0 },
                                    serif_family(),
                                ))
                                .color(INK),
                        )
                        .wrap(),
                    );
                });
                tui.style(taffy::Style {
                    size: taffy::Size {
                        width: length(content_width),
                        height: auto(),
                    },
                    ..Default::default()
                })
                .ui(|ui| {
                    action = launcher_actions(
                        ui,
                        model,
                        operation,
                        transitioning,
                        channel_error,
                        details_open,
                    );
                });
            });
    });
    action
}

fn launcher_actions(
    ui: &mut egui::Ui,
    model: &AppModel,
    operation: &OperationService,
    transitioning: bool,
    channel_error: Option<&str>,
    details_open: &mut bool,
) -> UiAction {
    if model.operation.is_active() {
        active_action_area(ui, model, operation, details_open)
    } else {
        idle_action_area(ui, model, operation, transitioning, channel_error)
    }
}

fn idle_action_area(
    ui: &mut egui::Ui,
    model: &AppModel,
    operation: &OperationService,
    transitioning: bool,
    channel_error: Option<&str>,
) -> UiAction {
    let mut action = UiAction::None;
    tui(ui, ui.id().with("launcher-idle"))
        .reserve_available_width()
        .show(|tui| {
            tui.style(taffy::Style {
                flex_direction: taffy::FlexDirection::Row,
                align_items: Some(taffy::AlignItems::Center),
                gap: length(17.0_f32),
                size: taffy::Size {
                    width: percent(1.0_f32),
                    height: length(50.0_f32),
                },
                ..Default::default()
            })
            .add(|tui| {
                tui.style(taffy::Style {
                    size: taffy::Size {
                        width: length(170.0_f32),
                        height: length(50.0_f32),
                    },
                    flex_shrink: 0.0,
                    ..Default::default()
                })
                .ui(|ui| {
                    let primary = model.channel.primary_request_for(model.track.channel());
                    let blocked = transitioning
                        || channel_error.is_some()
                        || operation.is_busy()
                        || primary.is_none();
                    let label = launcher_action_label(model);
                    if toned_button(
                        ui,
                        &TONE_PRIMARY,
                        !blocked,
                        Vec2::new(170.0, 50.0),
                        primary_button(&label, 170.0),
                    )
                    .clicked()
                    {
                        if model.channel.state == ChannelState::Absent {
                            action = UiAction::OpenInstallLocation(InstallIntent::Install);
                        } else if let Some(request) = primary {
                            let _ = operation.request(request);
                        }
                    }
                });
                tui.style(taffy::Style {
                    flex_grow: 1.0,
                    flex_basis: length(0.0_f32),
                    min_size: taffy::Size {
                        width: length(0.0_f32),
                        height: length(50.0_f32),
                    },
                    ..Default::default()
                })
                .ui(|ui| {
                    if let Some(error) = channel_error {
                        ui.label(
                            RichText::new("Channel setup failed")
                                .color(DANGER)
                                .size(12.0),
                        );
                        ui.add(
                            egui::Label::new(RichText::new(error).color(MUTED).size(10.0)).wrap(),
                        );
                    } else if let Some((note, color)) = idle_note(model) {
                        ui.add(
                            egui::Label::new(RichText::new(note).color(color).size(12.0)).wrap(),
                        );
                    }
                });
            });
        });
    action
}

fn active_action_area(
    ui: &mut egui::Ui,
    model: &AppModel,
    operation: &OperationService,
    details_open: &mut bool,
) -> UiAction {
    let activity = LauncherActivity::from_operation(
        model.operation.request,
        model.operation.phase,
        model.operation.progress.map(|progress| progress.stage),
    );
    let fraction = model.operation.progress.and_then(|progress| {
        progress
            .total
            .filter(|total| *total > 0)
            .map(|total| progress.completed as f32 / total as f32)
    });
    let percentage = fraction.map(|value| (value * 100.0).round() as u32);
    let label = match (activity.determinate(), percentage) {
        (true, Some(percentage)) => format!("{} \u{00b7} {percentage}%", activity.label()),
        _ => activity.label().to_owned(),
    };
    let open = *details_open;
    ui.vertical(|ui| {
        ui.set_width(ui.available_width());
        ui.label(
            RichText::new(label)
                .font(FontId::new(15.0, bold_family()))
                .color(INK),
        );
        ui.add_space(12.0);
        paint_progress_track(ui, activity.determinate(), fraction);
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let label = if open { "Hide details" } else { "Details" };
            if text_link(ui, label, MUTED, 12.0).clicked() {
                *details_open = !*details_open;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // Cooperative cancellation: the operation layer exposes no
                // non-cancellable stage signal, so Cancel stays enabled.
                if toned_button(
                    ui,
                    &TONE_SECONDARY,
                    true,
                    Vec2::new(92.0, 34.0),
                    secondary_button_sized("Cancel", 92.0, 34.0),
                )
                .clicked()
                {
                    let _ = operation.cancel();
                }
            });
        });
        if open {
            ui.add_space(12.0);
            let (rule, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), egui::Sense::hover());
            ui.painter().line_segment(
                [rule.left_center(), rule.right_center()],
                Stroke::new(1.0, Color32::from_white_alpha(38)),
            );
            ui.add_space(9.0);
            details_row(ui, "Current step", &current_step_text(model));
            ui.add_space(3.0);
            details_row(ui, "Installation", &installation_text(model));
        }
    });
    UiAction::None
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LauncherActivity {
    CheckingUpdates,
    Downloading,
    Installing,
    SigningIn,
    StartingTft,
    Working,
}

impl LauncherActivity {
    fn from_operation(
        request: Option<OperationRequest>,
        phase: OperationPhase,
        stage: Option<ProgressStage>,
    ) -> Self {
        match phase {
            OperationPhase::AcquiringAuthorization => Self::SigningIn,
            OperationPhase::StartingClient | OperationPhase::SupervisingStartup => {
                Self::StartingTft
            }
            OperationPhase::ClearingSignInData => Self::Working,
            OperationPhase::PreparingRuntime | OperationPhase::ReconcilingInstallation => {
                match stage {
                    Some(ProgressStage::Download) => Self::Downloading,
                    _ => Self::Installing,
                }
            }
            OperationPhase::VerifyingInstallation => match request {
                Some(OperationRequest::Inspect) => Self::CheckingUpdates,
                _ => Self::Installing,
            },
            OperationPhase::ResolvingTarget => match request {
                Some(OperationRequest::Inspect) => Self::CheckingUpdates,
                _ => Self::Installing,
            },
            OperationPhase::Idle
            | OperationPhase::Ready
            | OperationPhase::Completed
            | OperationPhase::Cancelled
            | OperationPhase::Failed => Self::Working,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::CheckingUpdates => "Checking for updates",
            Self::Downloading => "Downloading",
            Self::Installing => "Installing",
            Self::SigningIn => "Signing in",
            Self::StartingTft => "Starting TFT",
            Self::Working => "Working",
        }
    }

    fn determinate(self) -> bool {
        matches!(
            self,
            Self::Downloading | Self::Installing | Self::StartingTft
        )
    }
}

fn text_link(ui: &mut egui::Ui, text: &str, color: Color32, size: f32) -> egui::Response {
    ui.add(
        egui::Label::new(RichText::new(text).color(color).size(size).underline())
            .sense(egui::Sense::click()),
    )
}

fn details_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).color(MUTED).size(12.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(value).color(INK).size(12.0));
        });
    });
}

fn paint_progress_track(ui: &mut egui::Ui, determinate: bool, fraction: Option<f32>) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 6.0), egui::Sense::hover());
    ui.painter()
        .rect_filled(rect, 3.0, Color32::from_white_alpha(31));
    if determinate {
        let fraction = fraction.unwrap_or(0.0).clamp(0.0, 1.0);
        if fraction > 0.0 {
            ui.painter().rect_filled(
                egui::Rect::from_min_max(
                    rect.left_top(),
                    egui::pos2(rect.left() + rect.width() * fraction, rect.bottom()),
                ),
                3.0,
                LIME,
            );
        }
    } else {
        ui.ctx().request_repaint();
        let time = ui.ctx().input(|input| input.time);
        let phase = (time / 1.6).fract() as f32;
        let eased = 0.5 - 0.5 * (std::f32::consts::TAU * phase).cos();
        let shuttle_width = rect.width() * 0.4;
        let shuttle_left = rect.left() + (rect.width() - shuttle_width) * eased;
        ui.painter().rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(shuttle_left, rect.top()),
                egui::pos2(shuttle_left + shuttle_width, rect.bottom()),
            ),
            3.0,
            LIME,
        );
    }
}

fn launcher_action_label(model: &AppModel) -> String {
    match model.channel.state {
        ChannelState::Absent => "Install & play",
        ChannelState::Current => "Play",
        ChannelState::Outdated => "Update & play",
        ChannelState::Damaged | ChannelState::Interrupted => "Repair & play",
        _ => model.channel.action_label_for(model.track.channel()),
    }
    .to_owned()
}

fn idle_note(model: &AppModel) -> Option<(&'static str, Color32)> {
    match model.channel.state {
        ChannelState::Damaged | ChannelState::Interrupted => {
            Some(("Some game files need attention.", DANGER))
        }
        _ => None,
    }
}

fn current_step_text(model: &AppModel) -> String {
    if let Some(progress) = model.operation.progress {
        return match (model.operation.phase, progress.stage) {
            (OperationPhase::PreparingRuntime, ProgressStage::Download) => {
                "Downloading runtime".to_owned()
            }
            _ => stage_text(progress.stage).to_owned(),
        };
    }
    busy_step(model.operation.phase).to_owned()
}

fn stage_text(stage: ProgressStage) -> &'static str {
    match stage {
        ProgressStage::Download => "Downloading",
        ProgressStage::Materialize => "Installing game files",
        ProgressStage::VerifyArtifact => "Verifying runtime",
        ProgressStage::Extract => "Extracting runtime",
        ProgressStage::Configure => "Configuring runtime",
        ProgressStage::Bootstrap => "Booting Wine prefix",
        ProgressStage::Commit => "Committing update",
        ProgressStage::Start | ProgressStage::Supervise => "Starting client",
        ProgressStage::Inspect | ProgressStage::Verify => "Verifying files",
    }
}

fn busy_step(phase: OperationPhase) -> &'static str {
    match phase {
        OperationPhase::ResolvingTarget => "Resolving installation target",
        OperationPhase::ReconcilingInstallation => "Preparing installation",
        OperationPhase::VerifyingInstallation => "Verifying installation",
        OperationPhase::PreparingRuntime => "Preparing runtime",
        OperationPhase::AcquiringAuthorization => "Waiting for browser authorization",
        OperationPhase::StartingClient | OperationPhase::SupervisingStartup => {
            "Starting TFT Client"
        }
        OperationPhase::ClearingSignInData => "Clearing sign-in data",
        _ => "Working",
    }
}

fn installation_text(model: &AppModel) -> String {
    match model.track.channel() {
        TftChannel::Pbe => "PBE".to_owned(),
        TftChannel::Live => format!("Live \u{00b7} {}", model.track.routing_id()),
    }
}

fn release_version_label(version: &str) -> Option<String> {
    let mut parts = version.strip_prefix("rls-")?.split('.');
    let major = parts.next()?.parse::<u16>().ok()?;
    let minor = parts.next()?.parse::<u16>().ok()?;
    Some(format!("TFT {major}.{minor}"))
}

fn installation_foot(model: &AppModel) -> Option<String> {
    let version = model
        .channel
        .current_version
        .as_deref()
        .or(model.channel.installed_version.as_deref())
        .and_then(release_version_label);
    match model.track.channel() {
        TftChannel::Pbe => Some(match version {
            Some(version) => format!("{version} \u{00b7} PBE"),
            None => "PBE".to_owned(),
        }),
        TftChannel::Live => {
            let region = model.track.routing_id();
            Some(match version {
                Some(version) => format!("{version} \u{00b7} Live \u{00b7} {region}"),
                None => format!("Live \u{00b7} {region}"),
            })
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RegionChange {
    Pending,
    Cancel,
    ChangeLocation,
}

/// Region-change branch: a region-bound Live install must never be reassigned
/// silently, so the only action is to choose another install location.
fn region_change_dialog(ctx: &egui::Context, notice: RegionNotice) -> RegionChange {
    let mut result = RegionChange::Pending;
    ctx.layer_painter(egui::LayerId::new(
        egui::Order::Middle,
        egui::Id::new("region-change-backdrop"),
    ))
    .rect_filled(ctx.content_rect(), 0.0, Color32::from_black_alpha(205));
    egui::Window::new("region-change-dialog")
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .fixed_size(Vec2::new(
            460.0_f32.min(ctx.content_rect().width() - 32.0),
            300.0_f32.min(ctx.content_rect().height() - 32.0),
        ))
        .frame(
            egui::Frame::new()
                .fill(SURFACE)
                .stroke(Stroke::new(1.0, LINE))
                .corner_radius(18)
                .inner_margin(egui::Margin::same(24)),
        )
        .show(ctx, |ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(format!(
                        "This account uses {}",
                        notice.account.routing_id()
                    ))
                    .color(INK)
                    .font(FontId::new(23.0, bold_family())),
                );
                ui.add_space(12.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(format!(
                            "Your Live installation is for {}. Choose another install location for {}.",
                            notice.installed.routing_id(),
                            notice.account.routing_id()
                        ))
                        .color(MUTED)
                        .size(14.0),
                    )
                    .wrap(),
                );
                ui.add_space(18.0);
                egui::Frame::new()
                    .fill(SURFACE_HIGH)
                    .stroke(Stroke::new(1.0, LINE))
                    .corner_radius(12)
                    .inner_margin(egui::Margin::symmetric(16, 12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        summary_row(ui, "Current installation", notice.installed.routing_id());
                        ui.add_space(8.0);
                        summary_row(ui, "Detected region", notice.account.routing_id());
                    });
                ui.add_space(22.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if toned_button(
                        ui,
                        &TONE_PRIMARY,
                        true,
                        Vec2::new(150.0, 46.0),
                        primary_button("Change location", 150.0),
                    )
                    .clicked()
                    {
                        result = RegionChange::ChangeLocation;
                    }
                    if toned_button(
                        ui,
                        &TONE_SECONDARY,
                        true,
                        Vec2::new(100.0, 46.0),
                        secondary_button_sized("Cancel", 100.0, 46.0),
                    )
                    .clicked()
                    {
                        result = RegionChange::Cancel;
                    }
                });
            });
        });
    if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
        RegionChange::Cancel
    } else {
        result
    }
}

fn summary_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).color(MUTED).size(12.0));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(value)
                    .color(LIME)
                    .font(FontId::new(16.0, bold_family())),
            );
        });
    });
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InstallLocationAction {
    None,
    Browse,
    Cancel,
    Apply,
}

/// In-app install-location modal shared by `Install & play`, the Welcome
/// `Change` action, Settings relocation, and the region-change branch.
fn install_location_dialog(ctx: &egui::Context, state: &InstallLocation) -> InstallLocationAction {
    let mut action = InstallLocationAction::None;
    let size = Vec2::new(
        480.0_f32.min(ctx.content_rect().width() - 32.0),
        320.0_f32.min(ctx.content_rect().height() - 32.0),
    );
    ctx.layer_painter(egui::LayerId::new(
        egui::Order::Middle,
        egui::Id::new("install-location-backdrop"),
    ))
    .rect_filled(ctx.content_rect(), 0.0, Color32::from_black_alpha(205));
    egui::Window::new("install-location-dialog")
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .fixed_size(size)
        .frame(
            egui::Frame::new()
                .fill(SURFACE)
                .stroke(Stroke::new(1.0, LINE))
                .corner_radius(18)
                .inner_margin(egui::Margin::same(24)),
        )
        .show(ctx, |ui| {
            ui.vertical(|ui| {
                ui.label(
                    RichText::new("Choose install location")
                        .color(INK)
                        .font(FontId::new(22.0, bold_family())),
                );
                ui.add_space(10.0);
                match state.intent {
                    InstallIntent::ChangeRegion { account, installed } => {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!(
                                    "Your current folder holds a {} installation. Choose a different folder for {}.",
                                    installed.routing_id(),
                                    account.routing_id()
                                ))
                                .color(MUTED)
                                .size(13.0),
                            )
                            .wrap(),
                        );
                    }
                    InstallIntent::Install | InstallIntent::Relocate => {
                        ui.add(
                            egui::Label::new(
                                RichText::new(
                                    "Spatula manages the game, downloads, and runtime files inside this folder.",
                                )
                                .color(MUTED)
                                .size(13.0),
                            )
                            .wrap(),
                        );
                    }
                }
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    let button_width = 104.0_f32;
                    let path_width = (ui.available_width() - button_width - 10.0).max(80.0);
                    egui::Frame::new()
                        .fill(Color32::from_rgb(21, 24, 24))
                        .stroke(Stroke::new(1.0, LINE))
                        .corner_radius(12)
                        .inner_margin(egui::Margin::symmetric(15, 13))
                        .show(ui, |ui| {
                            ui.set_min_size(Vec2::new((path_width - 30.0).max(40.0), 22.0));
                            let (path, color) = match &state.selected_root {
                                Some(path) => (path.display().to_string(), INK),
                                None => ("No folder selected".to_owned(), FAINT),
                            };
                            ui.add(
                                egui::Label::new(RichText::new(path).color(color).size(13.0))
                                    .truncate(),
                            );
                        });
                    if toned_button(
                        ui,
                        &TONE_SECONDARY,
                        !state.applying,
                        Vec2::new(button_width, 46.0),
                        secondary_button_sized("Browse\u{2026}", button_width, 46.0),
                    )
                    .clicked()
                    {
                        action = InstallLocationAction::Browse;
                    }
                });
                ui.add_space(12.0);
                let (text, color) = install_validation_text(&state.validation);
                ui.add(egui::Label::new(RichText::new(text).color(color).size(12.0)).wrap());
                if let Some(error) = &state.error {
                    ui.add_space(6.0);
                    ui.add(egui::Label::new(RichText::new(error).color(DANGER).size(12.0)).wrap());
                }
                ui.add_space(20.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ready = matches!(state.validation, DraftValidation::Valid(_))
                        && !state.applying;
                    if toned_button(
                        ui,
                        &TONE_PRIMARY,
                        ready,
                        Vec2::new(160.0, 46.0),
                        primary_button(
                            if state.applying {
                                "Applying\u{2026}"
                            } else {
                                "Use this folder"
                            },
                            160.0,
                        ),
                    )
                    .clicked()
                    {
                        action = InstallLocationAction::Apply;
                    }
                    if toned_button(
                        ui,
                        &TONE_SECONDARY,
                        !state.applying,
                        Vec2::new(100.0, 46.0),
                        secondary_button_sized("Cancel", 100.0, 46.0),
                    )
                    .clicked()
                    {
                        action = InstallLocationAction::Cancel;
                    }
                });
            });
        });
    if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
        InstallLocationAction::Cancel
    } else {
        action
    }
}

fn install_validation_text(validation: &DraftValidation) -> (String, Color32) {
    match validation {
        DraftValidation::Missing => ("Choose a folder to continue.".to_owned(), FAINT),
        DraftValidation::Validating => (
            "Checking folder safety and write access\u{2026}".to_owned(),
            LIME,
        ),
        DraftValidation::Invalid(failure) => {
            (format!("Cannot use this folder: {failure}."), DANGER)
        }
        DraftValidation::Valid(_) => ("Folder is ready.".to_owned(), GREEN),
    }
}

fn settings_dialog(
    ctx: &egui::Context,
    open: &mut bool,
    config: &RuntimeConfig,
    model: &AppModel,
    operation: &OperationService,
) -> UiAction {
    let mut action = UiAction::None;
    let size = Vec2::new(
        560.0_f32.min(ctx.content_rect().width() - 32.0),
        620.0_f32.min(ctx.content_rect().height() - 32.0),
    );
    ctx.layer_painter(egui::LayerId::new(
        egui::Order::Middle,
        egui::Id::new("settings-backdrop"),
    ))
    .rect_filled(ctx.content_rect(), 0.0, Color32::from_black_alpha(205));
    let mut close = ctx.input(|input| input.key_pressed(egui::Key::Escape));
    egui::Window::new("settings-dialog")
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .fixed_size(size)
        .frame(
            egui::Frame::new()
                .fill(SURFACE)
                .stroke(Stroke::new(1.0, LINE))
                .corner_radius(18)
                .inner_margin(egui::Margin {
                    left: 22,
                    right: 22,
                    top: 16,
                    bottom: 16,
                }),
        )
        .show(ctx, |ui| {
            ui.set_min_width(size.x - 44.0);
            let running = operation.is_busy() || model.operation.is_active();
            let can_relocate = config.source != ConfigurationSource::Environment && !running;
            tui(ui, ui.id().with("settings-layout"))
                .reserve_available_space()
                .style(taffy::Style {
                    flex_direction: taffy::FlexDirection::Column,
                    align_items: Some(taffy::AlignItems::Stretch),
                    size: percent(1.0_f32),
                    ..Default::default()
                })
                .show(|tui| {
                    tui.style(taffy::Style {
                        flex_direction: taffy::FlexDirection::Row,
                        justify_content: Some(taffy::JustifyContent::SpaceBetween),
                        align_items: Some(taffy::AlignItems::Center),
                        size: taffy::Size {
                            width: percent(1.0_f32),
                            height: length(38.0_f32),
                        },
                        ..Default::default()
                    })
                    .add(|tui| {
                        tui.style(taffy::Style {
                            flex_grow: 1.0,
                            flex_basis: length(0.0_f32),
                            min_size: taffy::Size {
                                width: length(0.0_f32),
                                height: length(38.0_f32),
                            },
                            ..Default::default()
                        })
                        .wrap_mode(egui::TextWrapMode::Extend)
                        .ui(|ui| {
                            ui.label(
                                RichText::new("Settings")
                                    .color(INK)
                                    .font(FontId::new(21.0, bold_family())),
                            );
                        });
                        tui.style(taffy::Style {
                            size: length(38.0_f32),
                            ..Default::default()
                        })
                        .ui(|ui| {
                            if toned_button(
                                ui,
                                &TONE_SECONDARY,
                                true,
                                Vec2::splat(38.0),
                                egui::Button::new(
                                    RichText::new("\u{00d7}")
                                        .color(INK)
                                        .font(FontId::new(18.0, bold_family())),
                                )
                                .corner_radius(12),
                            )
                            .clicked()
                            {
                                close = true;
                            }
                        });
                    });
                    taffy_divider(tui, 15.0);
                    tui.style(taffy::Style {
                        flex_direction: taffy::FlexDirection::Column,
                        gap: length(11.0_f32),
                        margin: taffy::Rect {
                            top: length(24.0_f32),
                            ..length(0.0_f32)
                        },
                        size: taffy::Size {
                            width: percent(1.0_f32),
                            height: auto(),
                        },
                        ..Default::default()
                    })
                    .add(|tui| {
                        tui.ui(|ui| setting_heading(ui, "Install location"));
                        tui.style(taffy::Style {
                            flex_direction: taffy::FlexDirection::Row,
                            align_items: Some(taffy::AlignItems::Center),
                            gap: length(10.0_f32),
                            size: taffy::Size {
                                width: percent(1.0_f32),
                                height: length(50.0_f32),
                            },
                            ..Default::default()
                        })
                        .add(|tui| {
                            tui.style(taffy::Style {
                                flex_grow: 1.0,
                                flex_basis: length(0.0_f32),
                                min_size: taffy::Size {
                                    width: length(0.0_f32),
                                    height: length(50.0_f32),
                                },
                                ..Default::default()
                            })
                            .ui(|ui| {
                                egui::Frame::new()
                                    .fill(Color32::from_rgb(21, 24, 24))
                                    .stroke(Stroke::new(1.0, LINE))
                                    .corner_radius(12)
                                    .inner_margin(egui::Margin::symmetric(15, 13))
                                    .show(ui, |ui| {
                                        ui.set_min_size(Vec2::new(
                                            (ui.available_width() - 30.0).max(40.0),
                                            24.0,
                                        ));
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(
                                                    config
                                                        .storage
                                                        .data_root()
                                                        .display()
                                                        .to_string(),
                                                )
                                                .color(INK)
                                                .size(13.0),
                                            )
                                            .truncate(),
                                        );
                                    });
                            });
                            tui.style(taffy::Style {
                                size: taffy::Size {
                                    width: length(96.0_f32),
                                    height: length(50.0_f32),
                                },
                                flex_shrink: 0.0,
                                ..Default::default()
                            })
                            .ui(|ui| {
                                if toned_button(
                                    ui,
                                    &TONE_SECONDARY,
                                    can_relocate,
                                    Vec2::new(96.0, 50.0),
                                    secondary_button_sized("Change", 96.0, 50.0),
                                )
                                .clicked()
                                {
                                    action = UiAction::OpenInstallLocation(InstallIntent::Relocate);
                                }
                            });
                        });
                    });
                    taffy_divider(tui, 27.0);
                    tui.style(taffy::Style {
                        flex_direction: taffy::FlexDirection::Column,
                        gap: length(9.0_f32),
                        margin: taffy::Rect {
                            top: length(24.0_f32),
                            ..length(0.0_f32)
                        },
                        size: taffy::Size {
                            width: percent(1.0_f32),
                            height: auto(),
                        },
                        ..Default::default()
                    })
                    .add(|tui| {
                        tui.ui(|ui| setting_heading(ui, "Channel"));
                        tui.style(taffy::Style {
                            flex_direction: taffy::FlexDirection::Row,
                            gap: length(4.0_f32),
                            size: taffy::Size {
                                width: length(224.0_f32),
                                height: length(40.0_f32),
                            },
                            ..Default::default()
                        })
                        .add(|tui| {
                            for channel in [TftChannel::Live, TftChannel::Pbe] {
                                let selected = channel == model.track.channel();
                                tui.style(taffy::Style {
                                    size: taffy::Size {
                                        width: length(110.0_f32),
                                        height: length(40.0_f32),
                                    },
                                    ..Default::default()
                                })
                                .ui(|ui| {
                                    let label = match channel {
                                        TftChannel::Live => "Live",
                                        TftChannel::Pbe => "PBE",
                                    };
                                    let tone = if selected {
                                        &TONE_SECONDARY
                                    } else {
                                        &TONE_GHOST
                                    };
                                    let color = if selected { INK } else { MUTED };
                                    if toned_button(
                                        ui,
                                        tone,
                                        can_relocate && !selected,
                                        Vec2::new(110.0, 40.0),
                                        egui::Button::new(
                                            RichText::new(label)
                                                .color(color)
                                                .font(FontId::new(13.0, bold_family())),
                                        )
                                        .corner_radius(10),
                                    )
                                    .clicked()
                                    {
                                        action = UiAction::SelectChannel(channel);
                                    }
                                });
                            }
                        });
                        tui.style(taffy::Style {
                            size: taffy::Size {
                                width: percent(1.0_f32),
                                height: auto(),
                            },
                            ..Default::default()
                        })
                        .ui(|ui| {
                            ui.label(
                                RichText::new("Live uses your Riot region.")
                                    .color(MUTED)
                                    .size(12.0),
                            );
                        });
                    });
                    taffy_divider(tui, 27.0);
                    settings_action_row(
                        tui,
                        "Installation tools",
                        "Routine verification and repair are automatic.",
                        156.0,
                        |ui| {
                            if toned_button(
                                ui,
                                &TONE_SECONDARY,
                                !running,
                                Vec2::new(156.0, 50.0),
                                secondary_button_sized("Verify game files", 156.0, 50.0),
                            )
                            .clicked()
                            {
                                let _ = operation.request(OperationRequest::Verify);
                            }
                        },
                    );
                    taffy_divider(tui, 27.0);
                    settings_action_row(
                        tui,
                        "Sign-in data",
                        "Delete the dedicated browser profile and account record.",
                        168.0,
                        |ui| {
                            if toned_button(
                                ui,
                                &TONE_DANGER,
                                !running,
                                Vec2::new(168.0, 50.0),
                                secondary_button_colored("Clear sign-in data", 168.0, 50.0, DANGER),
                            )
                            .clicked()
                            {
                                action = UiAction::ClearSignInData;
                            }
                        },
                    );
                    if let Some(foot) = installation_foot(model) {
                        tui.style(taffy::Style {
                            margin: taffy::Rect {
                                top: length(22.0_f32),
                                ..length(0.0_f32)
                            },
                            size: taffy::Size {
                                width: percent(1.0_f32),
                                height: auto(),
                            },
                            ..Default::default()
                        })
                        .ui(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(foot).color(FAINT).size(12.0));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new("Clearing sign-in data signs you out.")
                                                .color(FAINT)
                                                .size(11.0),
                                        );
                                    },
                                );
                            });
                        });
                    }
                });
        });
    if close {
        *open = false;
    }
    action
}

fn taffy_divider(tui: &mut egui_taffy::Tui, top_margin: f32) {
    tui.style(taffy::Style {
        margin: taffy::Rect {
            top: length(top_margin),
            ..length(0.0_f32)
        },
        size: taffy::Size {
            width: percent(1.0_f32),
            height: length(1.0_f32),
        },
        ..Default::default()
    })
    .ui(|ui| {
        let rect = ui.max_rect();
        ui.painter().line_segment(
            [rect.left_center(), rect.right_center()],
            Stroke::new(1.0, LINE),
        );
    });
}

fn settings_action_row(
    tui: &mut egui_taffy::Tui,
    heading: &str,
    description: &str,
    button_width: f32,
    button: impl FnOnce(&mut egui::Ui),
) {
    tui.style(taffy::Style {
        flex_direction: taffy::FlexDirection::Row,
        justify_content: Some(taffy::JustifyContent::SpaceBetween),
        align_items: Some(taffy::AlignItems::Center),
        margin: taffy::Rect {
            top: length(26.0_f32),
            ..length(0.0_f32)
        },
        size: taffy::Size {
            width: percent(1.0_f32),
            height: length(63.0_f32),
        },
        ..Default::default()
    })
    .add(|tui| {
        tui.style(taffy::Style {
            flex_direction: taffy::FlexDirection::Column,
            gap: length(7.0_f32),
            flex_grow: 1.0,
            flex_basis: length(0.0_f32),
            min_size: taffy::Size {
                width: length(0.0_f32),
                height: length(63.0_f32),
            },
            ..Default::default()
        })
        .add(|tui| {
            tui.ui(|ui| setting_heading(ui, heading));
            tui.style(taffy::Style {
                size: taffy::Size {
                    width: percent(1.0_f32),
                    height: auto(),
                },
                ..Default::default()
            })
            .ui(|ui| {
                ui.add(egui::Label::new(RichText::new(description).color(MUTED).size(13.0)).wrap());
            });
        });
        tui.style(taffy::Style {
            size: taffy::Size {
                width: length(button_width),
                height: length(50.0_f32),
            },
            flex_shrink: 0.0,
            margin: taffy::Rect {
                left: length(24.0_f32),
                ..length(0.0_f32)
            },
            ..Default::default()
        })
        .ui(button);
    });
}

fn setting_heading(ui: &mut egui::Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .color(INK)
            .font(FontId::new(14.0, bold_family())),
    );
}

fn apply_tone(visuals: &mut egui::Visuals, tone: &ButtonTone) {
    let widgets = &mut visuals.widgets;
    widgets.inactive.weak_bg_fill = tone.fill;
    widgets.inactive.bg_stroke = tone.stroke;
    widgets.hovered.weak_bg_fill = tone.hover_fill;
    widgets.hovered.bg_stroke = tone.hover_stroke;
    widgets.active.weak_bg_fill = tone.pressed_fill;
    widgets.active.bg_stroke = tone.pressed_stroke;
    widgets.noninteractive.weak_bg_fill = tone.fill;
    widgets.noninteractive.bg_stroke = tone.stroke;
}

fn toned_button(
    ui: &mut egui::Ui,
    tone: &ButtonTone,
    enabled: bool,
    size: Vec2,
    button: egui::Button<'_>,
) -> egui::Response {
    let mut style = ui.style().clone();
    apply_tone(&mut Arc::make_mut(&mut style).visuals, tone);
    let mut response = None;
    ui.scope_builder(egui::UiBuilder::new().style(style), |ui| {
        response = Some(ui.add_sized(size, |ui: &mut egui::Ui| ui.add_enabled(enabled, button)));
    });
    response.expect("toned button slot should produce a response")
}

fn primary_button(label: &str, width: f32) -> egui::Button<'_> {
    egui::Button::new((
        egui::Atom::grow(),
        RichText::new(label)
            .color(LIME_INK)
            .font(FontId::new(14.0, bold_family())),
        egui::Atom::grow(),
    ))
    .corner_radius(12)
    .min_size(Vec2::new(width, 50.0))
}
fn secondary_button_sized(label: &str, width: f32, height: f32) -> egui::Button<'_> {
    secondary_button_colored(label, width, height, INK)
}

fn secondary_button_colored(
    label: &str,
    width: f32,
    height: f32,
    color: Color32,
) -> egui::Button<'_> {
    egui::Button::new(
        RichText::new(label)
            .color(color)
            .font(FontId::new(14.0, bold_family())),
    )
    .corner_radius(11)
    .min_size(Vec2::new(width, height))
}

fn configure_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let sans = include_bytes!("../../assets/NotoSans.ttf");
    for (name, weight) in [("noto_sans", 400.0), ("noto_sans_bold", 700.0)] {
        fonts.font_data.insert(
            name.to_owned(),
            Arc::new(egui::FontData::from_static(sans).tweak(egui::FontTweak {
                coords: egui::epaint::text::VariationCoords::new([(b"wght", weight)]),
                ..Default::default()
            })),
        );
    }
    fonts.font_data.insert(
        "noto_serif".to_owned(),
        Arc::new(egui::FontData::from_static(include_bytes!(
            "../../assets/NotoSerif.ttf"
        ))),
    );
    fonts
        .families
        .insert(serif_family(), vec!["noto_serif".to_owned()]);
    fonts
        .families
        .get_mut(&egui::FontFamily::Proportional)
        .unwrap()
        .insert(0, "noto_sans".to_owned());
    fonts
        .families
        .insert(bold_family(), vec!["noto_sans_bold".to_owned()]);
    ctx.set_fonts(fonts);
}

fn serif_family() -> egui::FontFamily {
    egui::FontFamily::Name("spatula-serif".into())
}
fn bold_family() -> egui::FontFamily {
    egui::FontFamily::Name("spatula-bold".into())
}

fn configure_style(ctx: &egui::Context) {
    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    style.spacing.item_spacing = Vec2::new(10.0, 10.0);
    style.visuals.dark_mode = true;
    style.visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);
    style.visuals.panel_fill = BACKGROUND;
    style.visuals.window_fill = SURFACE;
    style.visuals.widgets.inactive.bg_fill = SURFACE_HIGH;
    style.visuals.widgets.inactive.fg_stroke.color = INK;
    style.visuals.widgets.hovered.bg_fill = Color32::from_rgb(42, 47, 47);
    style.visuals.selection.bg_fill = LIME;
    ctx.set_style_of(egui::Theme::Dark, style);
}

fn load_hero_art(ctx: &egui::Context) -> egui::TextureHandle {
    let image = image::load_from_memory(include_bytes!("../../assets/enchanted-wilds.jpg"))
        .expect("bundled artwork should decode")
        .into_rgba8();
    upload_texture(ctx, "enchanted-wilds", &image)
}

fn upload_texture(
    ctx: &egui::Context,
    name: &str,
    image: &image::RgbaImage,
) -> egui::TextureHandle {
    ctx.load_texture(
        name,
        egui::ColorImage::from_rgba_unmultiplied(
            [image.width() as usize, image.height() as usize],
            image.as_raw(),
        ),
        egui::TextureOptions::LINEAR,
    )
}

fn brand_mark(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(32.0), egui::Sense::hover());
    egui::Image::from_bytes(
        "bytes://spatula-mark.svg",
        include_bytes!("../../assets/spatula-mark.svg").as_slice(),
    )
    .fit_to_exact_size(rect.size())
    .paint_at(ui, rect);
}

fn paint_hero_art(ui: &egui::Ui, rect: egui::Rect, texture: &egui::TextureHandle) {
    let size = texture.size_vec2();
    egui::Image::new(egui::load::SizedTexture::new(texture.id(), size))
        .uv(cover_uv(rect, size))
        .corner_radius(20)
        .paint_at(ui, rect);
    paint_hero_scrim(ui, rect);
}

/// Bottom-fading and left-side scrim over the launcher artwork, so the
/// left/bottom copy stays legible without a nested card behind it. Painted as a
/// single gradient mesh rather than stacked translucent strips, which removes
/// the visible banding and the darker overlap where the two scrims met.
fn paint_hero_scrim(ui: &egui::Ui, rect: egui::Rect) {
    const COLS: usize = 48;
    const ROWS: usize = 64;
    let mut mesh = egui::Mesh::default();
    mesh.reserve_vertices((COLS + 1) * (ROWS + 1));
    mesh.reserve_triangles(COLS * ROWS * 2);
    for row in 0..=ROWS {
        let v = row as f32 / ROWS as f32;
        for col in 0..=COLS {
            let u = col as f32 / COLS as f32;
            let alpha = 1.0 - (1.0 - scrim_bottom_alpha(v)) * (1.0 - scrim_left_alpha(u));
            mesh.colored_vertex(
                egui::pos2(
                    rect.left() + rect.width() * u,
                    rect.top() + rect.height() * v,
                ),
                Color32::from_rgba_unmultiplied(7, 12, 12, (alpha * 255.0).round() as u8),
            );
        }
    }
    let stride = (COLS + 1) as u32;
    for row in 0..ROWS as u32 {
        for col in 0..COLS as u32 {
            let top_left = row * stride + col;
            let top_right = top_left + 1;
            let bottom_left = top_left + stride;
            let bottom_right = bottom_left + 1;
            mesh.add_triangle(top_left, top_right, bottom_left);
            mesh.add_triangle(top_right, bottom_right, bottom_left);
        }
    }
    ui.painter().add(egui::Shape::mesh(mesh));
    // The artwork is rounded; paint the panel ground back over the four corner
    // triangles so the square scrim does not darken them.
    ui.painter().rect_stroke(
        rect,
        20.0,
        Stroke::new(20.0, BACKGROUND),
        egui::StrokeKind::Outside,
    );
}

/// Vertical scrim strength, following the design's stops: a clear top easing
/// into a strong bottom fade.
fn scrim_bottom_alpha(y: f32) -> f32 {
    let y = y.clamp(0.0, 1.0);
    if y <= 0.20 {
        0.08
    } else if y <= 0.48 {
        lerp_alpha(0.08, 0.28, (y - 0.20) / 0.28)
    } else {
        lerp_alpha(0.28, 0.94, (y - 0.48) / 0.52)
    }
}

/// Horizontal scrim strength: a subtle left edge fading out by ~70% width.
fn scrim_left_alpha(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    0.25 * (1.0 - x / 0.70).clamp(0.0, 1.0)
}

fn lerp_alpha(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

fn paint_login_art(ui: &egui::Ui, rect: egui::Rect, texture: &egui::TextureHandle) {
    let size = texture.size_vec2();
    egui::Image::new(egui::load::SizedTexture::new(texture.id(), size))
        .uv(cover_uv(rect, size))
        .corner_radius(egui::CornerRadius {
            nw: 0,
            ne: 20,
            sw: 0,
            se: 20,
        })
        .paint_at(ui, rect);
    ui.painter()
        .rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(7, 16, 16, 32));
}

fn cover_uv(rect: egui::Rect, image: Vec2) -> egui::Rect {
    let image_ratio = image.x / image.y;
    let rect_ratio = rect.width() / rect.height();
    if image_ratio > rect_ratio {
        let visible = rect_ratio / image_ratio;
        egui::Rect::from_min_max(
            egui::pos2((1.0 - visible) * 0.5, 0.0),
            egui::pos2((1.0 + visible) * 0.5, 1.0),
        )
    } else {
        let visible = image_ratio / rect_ratio;
        egui::Rect::from_min_max(
            egui::pos2(0.0, (1.0 - visible) * 0.5),
            egui::pos2(1.0, (1.0 + visible) * 0.5),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::ReleaseTrack;

    fn model_for(track: ReleaseTrack) -> AppModel {
        AppModel::from_snapshot_for(OperationSnapshot::idle(), track)
    }

    #[test]
    fn launcher_actions_follow_the_channel_state() {
        for (state, expected) in [
            (ChannelState::Absent, "Install & play"),
            (ChannelState::Current, "Play"),
            (ChannelState::Outdated, "Update & play"),
            (ChannelState::Damaged, "Repair & play"),
            (ChannelState::Interrupted, "Repair & play"),
        ] {
            let mut model = model_for(ReleaseTrack::pbe());
            model.channel.state = state;
            assert_eq!(launcher_action_label(&model), expected);
        }
    }

    #[test]
    fn repair_state_carries_the_attention_note() {
        let mut model = model_for(ReleaseTrack::pbe());
        model.channel.state = ChannelState::Damaged;
        assert_eq!(
            idle_note(&model).map(|(note, _)| note),
            Some("Some game files need attention.")
        );
        model.channel.state = ChannelState::Current;
        assert!(idle_note(&model).is_none());
    }

    #[test]
    fn internal_phases_map_to_named_launcher_activities() {
        assert_eq!(
            LauncherActivity::from_operation(
                Some(OperationRequest::Inspect),
                OperationPhase::ResolvingTarget,
                None,
            ),
            LauncherActivity::CheckingUpdates
        );
        assert_eq!(
            LauncherActivity::from_operation(
                Some(OperationRequest::Run),
                OperationPhase::ReconcilingInstallation,
                Some(ProgressStage::Download),
            ),
            LauncherActivity::Downloading
        );
        assert_eq!(
            LauncherActivity::from_operation(
                Some(OperationRequest::Run),
                OperationPhase::ReconcilingInstallation,
                Some(ProgressStage::Materialize),
            ),
            LauncherActivity::Installing
        );
        assert_eq!(
            LauncherActivity::from_operation(
                Some(OperationRequest::Run),
                OperationPhase::AcquiringAuthorization,
                None,
            ),
            LauncherActivity::SigningIn
        );
        assert_eq!(
            LauncherActivity::from_operation(
                Some(OperationRequest::Run),
                OperationPhase::SupervisingStartup,
                Some(ProgressStage::Supervise),
            ),
            LauncherActivity::StartingTft
        );
        assert!(LauncherActivity::Downloading.determinate());
        assert!(!LauncherActivity::CheckingUpdates.determinate());
    }

    #[test]
    fn details_installation_text_names_channel_and_region() {
        let pbe = model_for(ReleaseTrack::pbe());
        assert_eq!(installation_text(&pbe), "PBE");
        let live = model_for(ReleaseTrack::live(LiveRegion::Br1));
        assert_eq!(installation_text(&live), "Live \u{00b7} BR");
    }

    #[test]
    fn install_intent_is_default_relocate_and_not_open() {
        let prompt = InstallLocation::default();
        assert!(!prompt.open);
        assert_eq!(prompt.intent, InstallIntent::Relocate);
        assert!(!prompt.is_busy());
    }
}
