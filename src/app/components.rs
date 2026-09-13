use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

use eframe::egui::{self, Color32, FontId, RichText, Stroke, Vec2};
use egui_taffy::bg::simple::TuiBackground;
use egui_taffy::{TuiBuilderLogic, taffy, tui};
use taffy::prelude::{auto, length, percent};

use super::model::{AppModel, ChannelState};
use crate::channel::{LiveRegion, TftChannel};
use crate::config::{
    ConfigurationSource, FilePreferencesStore, LauncherPreferences, PreferencesFailure,
    PreferencesLoad, PreferencesStore, RuntimeConfig, StorageLayout,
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
const RUST: Color32 = Color32::from_rgb(231, 123, 82);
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

/// Semi-transparent overlay tone for controls painted over hero artwork
/// (e.g. the progress Cancel pill), mirroring the design's translucent dark
/// fill with a subtle light border.
const TONE_OVERLAY: ButtonTone = ButtonTone {
    fill: Color32::from_rgba_unmultiplied_const(10, 13, 13, 140),
    hover_fill: Color32::from_rgba_unmultiplied_const(20, 25, 25, 165),
    pressed_fill: Color32::from_rgba_unmultiplied_const(7, 10, 10, 180),
    stroke: Stroke {
        width: 1.0,
        color: Color32::from_rgba_unmultiplied_const(255, 255, 255, 46),
    },
    hover_stroke: Stroke {
        width: 1.0,
        color: Color32::from_rgba_unmultiplied_const(255, 255, 255, 70),
    },
    pressed_stroke: Stroke {
        width: 1.0,
        color: Color32::from_rgba_unmultiplied_const(255, 255, 255, 46),
    },
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OnboardingStep {
    Storage,
    SignInChoice,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DraftValidation {
    Missing,
    Validating,
    Valid(StorageLayout),
    Invalid(PreferencesFailure),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OnboardingDraft {
    pub step: OnboardingStep,
    pub selected_root: Option<PathBuf>,
    pub validation: DraftValidation,
    generation: u64,
    probing_region: bool,
    live_region: Option<LiveRegion>,
    finishing: bool,
    error: Option<String>,
}

impl Default for OnboardingDraft {
    fn default() -> Self {
        Self {
            step: OnboardingStep::Storage,
            selected_root: None,
            validation: DraftValidation::Missing,
            generation: 0,
            probing_region: false,
            live_region: None,
            finishing: false,
            error: None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BootstrapFailure {
    Preferences(PreferencesFailure),
    Runtime(LauncherError),
}

pub enum BootstrapState {
    Loading,
    Onboarding(OnboardingDraft),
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PickerTarget {
    Onboarding,
    Settings,
    /// First-install location prompt: Install & play asks for the install
    /// location before starting, instead of silently using the stored root.
    Install,
}

enum AsyncEvent {
    Bootstrapped(BootstrapResult),
    Picked {
        target: PickerTarget,
        generation: u64,
        path: PathBuf,
    },
    Validated {
        target: PickerTarget,
        generation: u64,
        result: Result<StorageLayout, PreferencesFailure>,
    },
    OnboardingFinished {
        result: Result<(RuntimeConfig, OperationService), BootstrapFailure>,
    },
    OnboardingRegionProbed {
        generation: u64,
        result: Result<LiveRegion, BootstrapFailure>,
    },
    SettingsPrepared {
        generation: u64,
        result: Result<(RuntimeConfig, OperationService), BootstrapFailure>,
    },
    InstallPrepared {
        generation: u64,
        result: Result<(RuntimeConfig, OperationService), BootstrapFailure>,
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
    Onboarding,
    Ready(RuntimeConfig, OperationService),
    Invalid(BootstrapFailure),
    ExplicitError(LauncherError),
}

#[derive(Default)]
struct SettingsChange {
    selected_root: Option<PathBuf>,
    validation: Option<DraftValidation>,
    generation: u64,
    applying: bool,
    error: Option<String>,
}

/// Pending first-install location choice. Install & play opens the native
/// folder picker; the picked path is validated and, once valid, the runtime
/// is relocated to it and the install starts automatically.
#[derive(Default)]
struct InstallPrompt {
    selected_root: Option<PathBuf>,
    validation: Option<DraftValidation>,
    generation: u64,
    applying: bool,
}

impl InstallPrompt {
    fn is_busy(&self) -> bool {
        self.applying || matches!(self.validation, Some(DraftValidation::Validating))
    }
}

pub struct App {
    bootstrap: BootstrapState,
    events: mpsc::SyncSender<AsyncEvent>,
    event_receiver: mpsc::Receiver<AsyncEvent>,
    settings_open: bool,
    settings_change: SettingsChange,
    install_prompt: InstallPrompt,
    hero_art: egui::TextureHandle,
    channel_generation: u64,
    channel_switching: bool,
    live_region_confirmed: bool,
    pending_live_region: Option<LiveRegion>,
    channel_error: Option<String>,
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
            settings_change: SettingsChange::default(),
            install_prompt: InstallPrompt::default(),
            hero_art,
            channel_generation: 0,
            channel_switching: false,
            live_region_confirmed: false,
            pending_live_region: None,
            channel_error: None,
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
                        BootstrapResult::Onboarding => {
                            BootstrapState::Onboarding(OnboardingDraft::default())
                        }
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
                AsyncEvent::Picked {
                    target,
                    generation,
                    path,
                } => {
                    if self.generation(target) != Some(generation) {
                        continue;
                    }
                    self.set_selection(target, path.clone());
                    spawn_validation(self.events.clone(), ctx.clone(), target, generation, path);
                }
                AsyncEvent::Validated {
                    target,
                    generation,
                    result,
                } => {
                    if self.generation(target) == Some(generation) {
                        self.set_validation(target, result);
                    }
                    if target == PickerTarget::Install {
                        let config = match &self.bootstrap {
                            BootstrapState::Ready(runtime) => Some(runtime.config.clone()),
                            _ => None,
                        };
                        if let Some(config) = config {
                            self.apply_install_location(&config, ctx);
                        }
                    }
                }
                AsyncEvent::OnboardingFinished { result } => match result {
                    Ok((config, operation)) => {
                        self.live_region_confirmed =
                            config.preferences.channel() == TftChannel::Live;
                        let runtime = AppRuntime::new(config, operation, ctx);
                        let _ = runtime.operation.request(OperationRequest::Inspect);
                        self.bootstrap = BootstrapState::Ready(runtime);
                    }
                    Err(failure) => {
                        if let BootstrapState::Onboarding(draft) = &mut self.bootstrap {
                            draft.finishing = false;
                            draft.error = Some(bootstrap_failure_text(&failure));
                        }
                    }
                },
                AsyncEvent::OnboardingRegionProbed { generation, result } => {
                    if let BootstrapState::Onboarding(draft) = &mut self.bootstrap {
                        if draft.generation != generation || !draft.probing_region {
                            continue;
                        }
                        draft.probing_region = false;
                        match result {
                            Ok(region) => {
                                draft.live_region = Some(region);
                                draft.error = None;
                            }
                            Err(failure) => {
                                draft.error = Some(bootstrap_failure_text(&failure));
                            }
                        }
                    }
                }
                AsyncEvent::SettingsPrepared { generation, result } => {
                    if self.settings_change.generation != generation {
                        continue;
                    }
                    self.settings_change.applying = false;
                    match result {
                        Ok((config, operation)) => {
                            self.live_region_confirmed = false;
                            let runtime = AppRuntime::new(config, operation, ctx);
                            let _ = runtime.operation.request(OperationRequest::Inspect);
                            self.bootstrap = BootstrapState::Ready(runtime);
                            self.settings_change = SettingsChange::default();
                        }
                        Err(failure) => {
                            self.settings_change.error = Some(bootstrap_failure_text(&failure));
                        }
                    }
                }
                AsyncEvent::InstallPrepared { generation, result } => {
                    if self.install_prompt.generation != generation {
                        continue;
                    }
                    self.install_prompt.applying = false;
                    match result {
                        Ok((config, operation)) => {
                            self.live_region_confirmed = false;
                            let runtime = AppRuntime::new(config, operation, ctx);
                            let _ = runtime.operation.request(OperationRequest::Run);
                            self.bootstrap = BootstrapState::Ready(runtime);
                        }
                        Err(_) => {
                            // Relocation failed; stay idle so the user can retry.
                            // (Deliberately silent: there is no install dialog to
                            // surface inline errors in, and the picker can simply
                            // be reopened.)
                        }
                    }
                    self.install_prompt = InstallPrompt::default();
                }
                AsyncEvent::ChannelRegionProbed { generation, result } => {
                    if self.channel_generation != generation {
                        continue;
                    }
                    self.channel_switching = false;
                    match result {
                        Ok(region) => {
                            self.channel_error = None;
                            self.confirm_live_region(region, ctx);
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
                            self.live_region_confirmed =
                                config.preferences.channel() == TftChannel::Live;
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

    fn generation(&self, target: PickerTarget) -> Option<u64> {
        match target {
            PickerTarget::Onboarding => match &self.bootstrap {
                BootstrapState::Onboarding(draft) => Some(draft.generation),
                _ => None,
            },
            PickerTarget::Settings => Some(self.settings_change.generation),
            PickerTarget::Install => Some(self.install_prompt.generation),
        }
    }

    fn set_selection(&mut self, target: PickerTarget, path: PathBuf) {
        match target {
            PickerTarget::Onboarding => {
                if let BootstrapState::Onboarding(draft) = &mut self.bootstrap {
                    draft.selected_root = Some(path);
                    draft.validation = DraftValidation::Validating;
                    draft.live_region = None;
                    draft.error = None;
                }
            }
            PickerTarget::Settings => {
                self.settings_change.selected_root = Some(path);
                self.settings_change.validation = Some(DraftValidation::Validating);
                self.settings_change.error = None;
            }
            PickerTarget::Install => {
                self.install_prompt.selected_root = Some(path);
                self.install_prompt.validation = Some(DraftValidation::Validating);
            }
        }
    }

    fn set_validation(
        &mut self,
        target: PickerTarget,
        result: Result<StorageLayout, PreferencesFailure>,
    ) {
        let validation = match result {
            Ok(layout) => DraftValidation::Valid(layout),
            Err(failure) => DraftValidation::Invalid(failure),
        };
        match target {
            PickerTarget::Onboarding => {
                if let BootstrapState::Onboarding(draft) = &mut self.bootstrap {
                    draft.validation = validation;
                }
            }
            PickerTarget::Settings => self.settings_change.validation = Some(validation),
            PickerTarget::Install => self.install_prompt.validation = Some(validation),
        }
    }

    fn open_picker(&mut self, target: PickerTarget, ctx: &egui::Context) {
        let generation = match target {
            PickerTarget::Onboarding => match &mut self.bootstrap {
                BootstrapState::Onboarding(draft) => {
                    draft.generation += 1;
                    draft.generation
                }
                _ => return,
            },
            PickerTarget::Settings => {
                self.settings_change.generation += 1;
                self.settings_change.generation
            }
            PickerTarget::Install => {
                self.install_prompt.generation += 1;
                self.install_prompt.generation
            }
        };
        let sender = self.events.clone();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("spatula-directory-picker".to_owned())
            .spawn(move || {
                if let Some(path) = rfd::FileDialog::new().pick_folder() {
                    let _ = sender.send(AsyncEvent::Picked {
                        target,
                        generation,
                        path,
                    });
                    repaint.request_repaint();
                }
            })
            .expect("directory picker thread should start");
    }

    fn finish_onboarding(&mut self, ctx: &egui::Context, channel: TftChannel) {
        let selection = match &mut self.bootstrap {
            BootstrapState::Onboarding(draft)
                if matches!(draft.validation, DraftValidation::Valid(_)) && !draft.finishing =>
            {
                if channel == TftChannel::Live && draft.live_region.is_none() {
                    return;
                }
                draft.finishing = true;
                draft.error = None;
                draft
                    .selected_root
                    .clone()
                    .map(|root| (root, draft.live_region))
            }
            _ => None,
        };
        let Some((root, live_region)) = selection else {
            return;
        };
        let sender = self.events.clone();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("spatula-onboarding-finish".to_owned())
            .spawn(move || {
                let result = prepare_persisted_runtime(root, "en_US", channel, live_region);
                let _ = sender.send(AsyncEvent::OnboardingFinished { result });
                repaint.request_repaint();
            })
            .expect("onboarding finish thread should start");
    }

    fn probe_onboarding_region(&mut self, ctx: &egui::Context) {
        let root = match &mut self.bootstrap {
            BootstrapState::Onboarding(draft)
                if matches!(draft.validation, DraftValidation::Valid(_))
                    && !draft.probing_region
                    && !draft.finishing =>
            {
                draft.probing_region = true;
                draft.error = None;
                draft
                    .selected_root
                    .clone()
                    .map(|root| (root, draft.generation))
            }
            _ => None,
        };
        let Some((root, generation)) = root else {
            return;
        };
        let sender = self.events.clone();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("spatula-onboarding-region".to_owned())
            .spawn(move || {
                let result = probe_region_for_preferences(
                    LauncherPreferences::new(root, "en_US").map_err(BootstrapFailure::Preferences),
                );
                let _ = sender.send(AsyncEvent::OnboardingRegionProbed { generation, result });
                repaint.request_repaint();
            })
            .expect("onboarding region thread should start");
    }

    fn apply_settings(&mut self, config: &RuntimeConfig, ctx: &egui::Context) {
        if self.settings_change.applying
            || self.install_prompt.applying
            || self.channel_switching
            || self.pending_live_region.is_some()
            || matches!(&self.bootstrap, BootstrapState::Ready(runtime) if runtime.operation.is_busy())
        {
            return;
        }
        let Some(root) = self.settings_change.selected_root.clone() else {
            return;
        };
        if !matches!(
            self.settings_change.validation,
            Some(DraftValidation::Valid(_))
        ) {
            return;
        }
        self.settings_change.applying = true;
        self.settings_change.error = None;
        let preferences = config.preferences.clone();
        let generation = self.settings_change.generation;
        let sender = self.events.clone();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("spatula-settings-prepare".to_owned())
            .spawn(move || {
                let result = prepare_relocated_runtime(root, &preferences);
                let _ = sender.send(AsyncEvent::SettingsPrepared { generation, result });
                repaint.request_repaint();
            })
            .expect("settings preparation thread should start");
    }

    /// Relocate the runtime to a freshly picked first-install location, then
    /// report back via [`AsyncEvent::InstallPrepared`] so the install can
    /// start automatically. Mirrors [`App::apply_settings`] but commits
    /// without opening the settings dialog.
    fn apply_install_location(&mut self, config: &RuntimeConfig, ctx: &egui::Context) {
        if self.install_prompt.applying
            || self.channel_switching
            || self.settings_change.applying
            || self.pending_live_region.is_some()
            || matches!(&self.bootstrap, BootstrapState::Ready(runtime) if runtime.operation.is_busy())
        {
            return;
        }
        let Some(root) = self.install_prompt.selected_root.clone() else {
            return;
        };
        if !matches!(
            self.install_prompt.validation,
            Some(DraftValidation::Valid(_))
        ) {
            return;
        }
        self.install_prompt.applying = true;
        let preferences = config.preferences.clone();
        let generation = self.install_prompt.generation;
        let sender = self.events.clone();
        let repaint = ctx.clone();
        std::thread::Builder::new()
            .name("spatula-install-prepare".to_owned())
            .spawn(move || {
                let result = prepare_relocated_runtime(root, &preferences);
                let _ = sender.send(AsyncEvent::InstallPrepared { generation, result });
                repaint.request_repaint();
            })
            .expect("install preparation thread should start");
    }

    fn select_channel(&mut self, channel: TftChannel, ctx: &egui::Context) {
        let BootstrapState::Ready(runtime) = &self.bootstrap else {
            return;
        };
        if self.channel_switching
            || self.settings_change.applying
            || self.install_prompt.applying
            || self.pending_live_region.is_some()
            || self.settings_open
            || runtime.operation.is_busy()
            || (runtime.config.preferences.channel() == channel
                && !(channel == TftChannel::Live && !self.live_region_confirmed))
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

    fn confirm_live_region(&mut self, region: LiveRegion, ctx: &egui::Context) {
        let BootstrapState::Ready(runtime) = &self.bootstrap else {
            return;
        };
        if self.channel_switching
            || self.settings_change.applying
            || self.install_prompt.applying
            || runtime.operation.is_busy()
        {
            return;
        }
        self.pending_live_region = None;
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
        let (account, signed_in, account_region) = match &self.bootstrap {
            BootstrapState::Ready(runtime) => {
                let identity = runtime
                    .snapshot
                    .lock()
                    .ok()
                    .and_then(|snapshot| snapshot.account.clone());
                let region = identity.as_ref().and_then(|_| {
                    (runtime.config.preferences.channel() == TftChannel::Live)
                        .then(|| runtime.config.preferences.release_track().routing_id().to_owned())
                });
                (
                    identity
                        .as_ref()
                        .map_or_else(|| account_state(&runtime.snapshot), |value| value.display_name()),
                    identity.is_some(),
                    region,
                )
            }
            _ => ("Sign in to continue".to_owned(), false, None),
        };
        self.update_window_title(ui.ctx(), &account);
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
                    &mut self.settings_open,
                    &account,
                    account_region.as_deref(),
                    matches!(self.bootstrap, BootstrapState::Ready(_))
                        && signed_in
                        && !self.channel_switching
                        && !self.settings_change.applying
                        && self.pending_live_region.is_none(),
                )
            });

        let mut action = UiAction::None;
        let content_margin = if matches!(self.bootstrap, BootstrapState::Onboarding(_)) {
            egui::Margin::ZERO
        } else {
            egui::Margin::same(22)
        };
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BACKGROUND)
                    .inner_margin(content_margin),
            )
            .show(ui, |ui| {
                action = match &mut self.bootstrap {
                    BootstrapState::Loading => message_screen(ui, "Preparing Spatula", "Loading launcher preferences and services..."),
                    BootstrapState::Onboarding(draft) => onboarding_screen(ui, draft),
                    BootstrapState::Ready(runtime) => {
                        let snapshot = runtime.snapshot.lock().map(|value| value.clone()).unwrap_or_else(|_| OperationSnapshot::idle());
                        let model = AppModel::from_snapshot_for(snapshot, runtime.config.preferences.release_track());
                        if model.operation.account.is_none() {
                            signed_out_screen(ui, &model, &runtime.operation, &self.hero_art)
                        } else {
                            let route_needed = (runtime.config.preferences.channel()
                                != TftChannel::Live
                                || !self.live_region_confirmed)
                                && !self.channel_switching
                                && !self.settings_change.applying
                                && !self.install_prompt.is_busy()
                                && !runtime.operation.is_busy()
                                && !model.operation.is_active()
                                && self.channel_error.is_none();
                            let panel_action = launcher_panel(
                                ui,
                                &model,
                                &runtime.operation,
                                &self.hero_art,
                                ChannelUiState {
                                    transitioning: self.channel_switching
                                        || self.settings_change.applying
                                        || self.install_prompt.is_busy(),
                                    live_region_confirmed: self.live_region_confirmed,
                                    error: self.channel_error.as_deref(),
                                },
                            );
                            if route_needed && matches!(panel_action, UiAction::None) {
                                UiAction::SelectChannel(TftChannel::Live)
                            } else {
                                panel_action
                            }
                        }
                    }
                    BootstrapState::InvalidPreferences(failure) => message_screen(ui, "Preferences need attention", &format!("{} Delete or repair the preferences file, then restart Spatula.", bootstrap_failure_text(failure))),
                    BootstrapState::ExplicitConfigurationError(failure) => message_screen(ui, "Environment configuration is invalid", &format!("{failure} Check SPATULA_CONFIGURATION_SOURCE and its configured paths, then restart Spatula.")),
                };
            });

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
                    &mut self.settings_change,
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

        if let Some(region) = self.pending_live_region {
            match live_region_confirmation_dialog(ui.ctx(), region) {
                RegionConfirmation::Pending => {}
                RegionConfirmation::Cancel => self.pending_live_region = None,
                RegionConfirmation::UseLive => {
                    action = UiAction::ConfirmLiveRegion(region);
                }
            }
        }

        match action {
            UiAction::None => {}
            UiAction::Pick(target) => self.open_picker(target, ui.ctx()),
            UiAction::StorageContinue => {
                if let BootstrapState::Onboarding(draft) = &mut self.bootstrap {
                    draft.step = OnboardingStep::SignInChoice;
                }
            }
            UiAction::StorageBack => {
                if let BootstrapState::Onboarding(draft) = &mut self.bootstrap
                    && !draft.probing_region
                    && !draft.finishing
                {
                    draft.step = OnboardingStep::Storage;
                }
            }
            UiAction::ProbeOnboardingRegion => self.probe_onboarding_region(ui.ctx()),
            UiAction::Finish { channel } => self.finish_onboarding(ui.ctx(), channel),
            UiAction::SelectChannel(channel) => self.select_channel(channel, ui.ctx()),
            UiAction::ConfirmLiveRegion(region) => self.confirm_live_region(region, ui.ctx()),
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
                    self.live_region_confirmed = false;
                }
            }
            UiAction::ApplySettings => {
                if let BootstrapState::Ready(runtime) = &self.bootstrap {
                    let config = runtime.config.clone();
                    self.apply_settings(&config, ui.ctx());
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
    Pick(PickerTarget),
    StorageContinue,
    StorageBack,
    ProbeOnboardingRegion,
    Finish { channel: TftChannel },
    SelectChannel(TftChannel),
    ConfirmLiveRegion(LiveRegion),
    SignIn,
    ClearSignInData,
    ApplySettings,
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
                        PreferencesLoad::Missing => BootstrapResult::Onboarding,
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
    target: PickerTarget,
    generation: u64,
    path: PathBuf,
) {
    std::thread::Builder::new()
        .name("spatula-storage-validation".to_owned())
        .spawn(move || {
            let result = StorageLayout::new(path);
            let _ = sender.send(AsyncEvent::Validated {
                target,
                generation,
                result,
            });
            repaint.request_repaint();
        })
        .expect("storage validation thread should start");
}

fn prepare_persisted_runtime(
    root: PathBuf,
    locale: &str,
    channel: TftChannel,
    live_region: Option<LiveRegion>,
) -> Result<(RuntimeConfig, OperationService), BootstrapFailure> {
    let preferences = LauncherPreferences::new(root, locale)
        .and_then(|preferences| preferences.with_selection(channel, live_region))
        .map_err(BootstrapFailure::Preferences)?;
    prepare_and_save_runtime(preferences)
}

fn prepare_relocated_runtime(
    root: PathBuf,
    current: &LauncherPreferences,
) -> Result<(RuntimeConfig, OperationService), BootstrapFailure> {
    let preferences = current
        .with_data_root(root)
        .map_err(BootstrapFailure::Preferences)?;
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

fn probe_region_for_preferences(
    preferences: Result<LauncherPreferences, BootstrapFailure>,
) -> Result<LiveRegion, BootstrapFailure> {
    let config =
        RuntimeConfig::from_preferences(preferences?).map_err(BootstrapFailure::Preferences)?;
    let observation = probe_account_region(&config).map_err(BootstrapFailure::Runtime)?;
    live_region_from_observation(&observation).map_err(BootstrapFailure::Runtime)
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

fn onboarding_screen(ui: &mut egui::Ui, draft: &OnboardingDraft) -> UiAction {
    let mut action = UiAction::None;
    let available = ui.available_size();
    let (rect, _) = ui.allocate_exact_size(available, egui::Sense::hover());
    let aside_width = 340.0_f32
        .min(rect.width() * 0.4)
        .min((rect.width() - 260.0).max(0.0));
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
        tui(ui, ui.id().with("onboarding-screen"))
            .reserve_available_space()
            .style(taffy::Style {
                flex_direction: taffy::FlexDirection::Row,
                align_items: Some(taffy::AlignItems::Stretch),
                size: percent(1.0_f32),
                ..Default::default()
            })
            .show(|tui| {
                tui.style(taffy::Style {
                    size: taffy::Size {
                        width: length(aside_width),
                        height: percent(1.0_f32),
                    },
                    flex_shrink: 0.0,
                    ..Default::default()
                })
                .ui(|ui| {
                    let rect = ui.max_rect();
                    ui.painter()
                        .rect_filled(rect, 0.0, Color32::from_rgb(20, 22, 22));
                    ui.painter().line_segment(
                        [rect.right_top(), rect.right_bottom()],
                        Stroke::new(1.0, LINE),
                    );
                    onboarding_aside(ui, rect, draft.step);
                });
                tui.style(taffy::Style {
                    flex_grow: 1.0,
                    flex_basis: length(0.0_f32),
                    min_size: taffy::Size {
                        width: length(260.0_f32),
                        height: percent(1.0_f32),
                    },
                    ..Default::default()
                })
                .ui(|ui| onboarding_main(ui, ui.max_rect(), draft, &mut action));
            });
    });
    action
}

fn onboarding_aside(ui: &mut egui::Ui, rect: egui::Rect, step: OnboardingStep) {
    let padding = if rect.width() < 340.0 {
        36.0_f32
    } else {
        55.0_f32
    };
    let top = if rect.height() < 600.0 {
        38.0_f32
    } else {
        58.0_f32
    };
    tui(ui, ui.id().with("onboarding-aside"))
        .with_allocated_rect(rect)
        .style(taffy::Style {
            flex_direction: taffy::FlexDirection::Column,
            justify_content: Some(taffy::JustifyContent::SpaceBetween),
            align_items: Some(taffy::AlignItems::Stretch),
            size: percent(1.0_f32),
            padding: taffy::Rect {
                top: length(top),
                right: length(padding),
                bottom: length(43.0_f32),
                left: length(padding),
            },
            ..Default::default()
        })
        .show(|tui| {
            tui.style(taffy::Style {
                flex_direction: taffy::FlexDirection::Column,
                align_items: Some(taffy::AlignItems::Stretch),
                ..Default::default()
            })
            .add(|tui| {
                tui.style(taffy::Style {
                    flex_direction: taffy::FlexDirection::Column,
                    gap: length(19.0_f32),
                    ..Default::default()
                })
                .add(|tui| {
                    tui.ui(|ui| {
                        ui.label(
                            RichText::new("FIRST RUN")
                                .font(FontId::new(12.0, bold_family()))
                                .color(LIME),
                        );
                    });
                    tui.ui(|ui| {
                        ui.label(
                            RichText::new("Get ready\nfor your\nnext game.")
                                .font(FontId::new(40.0, serif_family()))
                                .line_height(Some(38.4))
                                .color(INK),
                        );
                    });
                    tui.style(taffy::Style {
                        margin: taffy::Rect {
                            top: length(24.0_f32),
                            ..length(0.0_f32)
                        },
                        ..Default::default()
                    })
                    .ui(|ui| {
                        ui.label(
                            RichText::new(
                                "Spatula keeps TFT and\neverything it needs in\none place.",
                            )
                            .color(MUTED)
                            .size(15.0)
                            .line_height(Some(20.25)),
                        );
                    });
                });
                tui.style(taffy::Style {
                    flex_direction: taffy::FlexDirection::Column,
                    gap: length(6.0_f32),
                    margin: taffy::Rect {
                        top: length(if rect.height() < 600.0 {
                            30.0_f32
                        } else {
                            27.0_f32
                        }),
                        ..length(0.0_f32)
                    },
                    ..Default::default()
                })
                .add(|tui| {
                    tui.style(taffy::Style {
                        size: taffy::Size {
                            width: percent(1.0_f32),
                            height: length(28.0_f32),
                        },
                        ..Default::default()
                    })
                    .ui(|ui| {
                        setup_step(
                            ui,
                            1,
                            "Choose storage",
                            step == OnboardingStep::Storage,
                            step == OnboardingStep::SignInChoice,
                        );
                    });
                    tui.style(taffy::Style {
                        size: taffy::Size {
                            width: percent(1.0_f32),
                            height: length(28.0_f32),
                        },
                        ..Default::default()
                    })
                    .ui(|ui| {
                        setup_step(
                            ui,
                            2,
                            "Confirm account region",
                            step == OnboardingStep::SignInChoice,
                            false,
                        );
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
                        RichText::new("Your Riot password is never seen or stored by Spatula. Sign-in happens in Riot's secure browser window.")
                            .color(FAINT)
                            .size(11.0),
                    )
                    .wrap(),
                );
            });
        });
}

fn setup_step(ui: &mut egui::Ui, number: u8, label: &str, current: bool, complete: bool) {
    tui(ui, ui.id().with(("setup-step", number)))
        .reserve_available_width()
        .style(taffy::Style {
            flex_direction: taffy::FlexDirection::Row,
            align_items: Some(taffy::AlignItems::Center),
            gap: length(10.0_f32),
            size: taffy::Size {
                width: percent(1.0_f32),
                height: length(28.0_f32),
            },
            ..Default::default()
        })
        .show(|tui| {
            tui.style(taffy::Style {
                size: length(28.0_f32),
                flex_shrink: 0.0,
                ..Default::default()
            })
            .ui(|ui| {
                let (circle, _) = ui.allocate_exact_size(Vec2::splat(28.0), egui::Sense::hover());
                if complete {
                    ui.painter().circle_filled(circle.center(), 13.0, GREEN);
                    let center = circle.center();
                    ui.painter().line_segment(
                        [center + Vec2::new(-5.0, 0.0), center + Vec2::new(-1.0, 4.0)],
                        Stroke::new(1.8, Color32::from_rgb(17, 32, 23)),
                    );
                    ui.painter().line_segment(
                        [center + Vec2::new(-1.0, 4.0), center + Vec2::new(6.0, -5.0)],
                        Stroke::new(1.8, Color32::from_rgb(17, 32, 23)),
                    );
                } else {
                    ui.painter().circle_stroke(
                        circle.center(),
                        13.0,
                        Stroke::new(1.0, if current { LIME } else { LINE }),
                    );
                    ui.painter().text(
                        circle.center(),
                        egui::Align2::CENTER_CENTER,
                        number,
                        FontId::new(12.0, egui::FontFamily::Proportional),
                        if current { LIME } else { FAINT },
                    );
                }
            });
            tui.style(taffy::Style {
                flex_grow: 1.0,
                flex_basis: length(0.0_f32),
                min_size: taffy::Size {
                    width: length(0.0_f32),
                    height: length(28.0_f32),
                },
                ..Default::default()
            })
            .wrap_mode(egui::TextWrapMode::Extend)
            .ui(|ui| {
                ui.label(
                    RichText::new(label)
                        .color(if current || complete { INK } else { FAINT })
                        .size(14.0),
                );
            });
        });
}

fn onboarding_main(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    draft: &OnboardingDraft,
    action: &mut UiAction,
) {
    let padding = if rect.width() >= 760.0 {
        84.0_f32
    } else {
        42.0_f32
    };
    tui(ui, ui.id().with("onboarding-content"))
        .with_allocated_rect(rect)
        .style(taffy::Style {
            flex_direction: taffy::FlexDirection::Column,
            justify_content: Some(taffy::JustifyContent::Center),
            align_items: Some(taffy::AlignItems::Stretch),
            size: percent(1.0_f32),
            padding: taffy::Rect {
                top: length(0.0_f32),
                right: length(padding),
                bottom: length(0.0_f32),
                left: length(padding),
            },
            ..Default::default()
        })
        .show(|tui| {
            tui.style(taffy::Style {
                size: taffy::Size {
                    width: percent(1.0_f32),
                    height: auto(),
                },
                ..Default::default()
            })
            .ui(|ui| draw_onboarding_content(ui, draft, action));
        });
}

fn draw_onboarding_content(ui: &mut egui::Ui, draft: &OnboardingDraft, action: &mut UiAction) {
    match draft.step {
        OnboardingStep::Storage => onboarding_storage(ui, draft, action),
        OnboardingStep::SignInChoice => onboarding_sign_in(ui, draft, action),
    }
    if let Some(error) = &draft.error {
        ui.add_space(12.0);
        ui.label(RichText::new(error).color(DANGER).size(12.0));
    }
}

fn onboarding_storage(ui: &mut egui::Ui, draft: &OnboardingDraft, action: &mut UiAction) {
    let compact = ui.available_width() < 400.0;
    let copy_height = if compact { 152.0_f32 } else { 93.0_f32 };
    let content_height = if compact { 493.0_f32 } else { 434.0_f32 };
    let validation = match &draft.validation {
        DraftValidation::Missing => {
            "About 10 GB of free space is recommended. Choose a folder to continue.".to_owned()
        }
        DraftValidation::Validating => "Checking folder safety and write access...".to_owned(),
        DraftValidation::Invalid(failure) => format!("Cannot use this folder: {failure}."),
        DraftValidation::Valid(_) => {
            "Folder is ready. Update space is checked before changes are made.".to_owned()
        }
    };
    let validation_color = match draft.validation {
        DraftValidation::Invalid(_) => DANGER,
        DraftValidation::Valid(_) => GREEN,
        DraftValidation::Validating => LIME,
        DraftValidation::Missing => FAINT,
    };
    tui(ui, ui.id().with("onboarding-storage"))
        .reserve_available_width()
        .style(taffy::Style {
            flex_direction: taffy::FlexDirection::Column,
            align_items: Some(taffy::AlignItems::Stretch),
            size: taffy::Size {
                width: percent(1.0_f32),
                height: length(content_height),
            },
            ..Default::default()
        })
        .show(|tui| {
            tui.style(taffy::Style {
                flex_direction: taffy::FlexDirection::Column,
                gap: length(15.0_f32),
                size: taffy::Size {
                    width: percent(1.0_f32),
                    height: length(copy_height),
                },
                ..Default::default()
            })
            .add(|tui| {
                tui.ui(|ui| {
                    onboarding_heading(ui, "Where should Spatula live?");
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
                            RichText::new("Choose one folder. We will organize the game, temporary downloads, and compatibility files inside it.")
                                .color(MUTED)
                                .size(14.0),
                        )
                        .wrap()
                        .halign(egui::Align::LEFT),
                    );
                });
            });
            tui.style(taffy::Style {
                margin: taffy::Rect {
                    top: length(32.0_f32),
                    ..length(0.0_f32)
                },
                size: taffy::Size {
                    width: percent(1.0_f32),
                    height: length(18.0_f32),
                },
                ..Default::default()
            })
            .ui(|ui| {
                ui.label(
                    RichText::new("Storage location")
                        .font(FontId::new(13.0, bold_family()))
                        .color(INK),
                );
            });
            tui.style(taffy::Style {
                flex_direction: taffy::FlexDirection::Row,
                align_items: Some(taffy::AlignItems::Center),
                gap: length(10.0_f32),
                margin: taffy::Rect {
                    top: length(11.0_f32),
                    ..length(0.0_f32)
                },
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
                        width: length(120.0_f32),
                        height: length(48.0_f32),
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
                            ui.set_min_size(Vec2::new((ui.available_width() - 30.0).max(90.0), 22.0));
                            ui.add(
                                egui::Label::new(
                                    RichText::new(draft.selected_root.as_ref().map_or_else(
                                        || "No folder selected".to_owned(),
                                        |path| path.display().to_string(),
                                    ))
                                    .color(if draft.selected_root.is_some() { INK } else { FAINT })
                                    .size(14.0),
                                )
                                .truncate(),
                            );
                        });
                });
                tui.style(taffy::Style {
                    size: taffy::Size {
                        width: length(112.0_f32),
                        height: length(50.0_f32),
                    },
                    flex_shrink: 0.0,
                    ..Default::default()
                })
                .ui(|ui| {
                    if toned_button(
                        ui,
                        &TONE_SECONDARY,
                        true,
                        Vec2::new(112.0, 50.0),
                        egui::Button::new(
                            RichText::new("Browse...")
                                .color(INK)
                                .font(FontId::new(13.0, bold_family())),
                        )
                        .corner_radius(11),
                    )
                    .clicked()
                    {
                        *action = UiAction::Pick(PickerTarget::Onboarding);
                    }
                });
            });
            tui.style(taffy::Style {
                margin: taffy::Rect {
                    top: length(26.0_f32),
                    ..length(0.0_f32)
                },
                size: taffy::Size {
                    width: percent(1.0_f32),
                    height: length(78.0_f32),
                },
                ..Default::default()
            })
            .ui(onboarding_storage_map);
            tui.style(taffy::Style {
                flex_direction: taffy::FlexDirection::Column,
                justify_content: Some(taffy::JustifyContent::SpaceBetween),
                align_items: Some(taffy::AlignItems::Stretch),
                margin: taffy::Rect {
                    top: length(18.0_f32),
                    ..length(0.0_f32)
                },
                size: taffy::Size {
                    width: percent(1.0_f32),
                    height: length(108.0_f32),
                },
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
                    ui.add(
                        egui::Label::new(
                            RichText::new(validation).color(validation_color).size(11.0),
                        )
                        .wrap()
                        .halign(egui::Align::LEFT),
                    );
                });
                tui.style(taffy::Style {
                    align_self: Some(taffy::AlignItems::End),
                    size: taffy::Size {
                        width: length(118.0_f32),
                        height: length(50.0_f32),
                    },
                    ..Default::default()
                })
                .ui(|ui| {
                    if toned_button(
                        ui,
                        &TONE_PRIMARY,
                        matches!(draft.validation, DraftValidation::Valid(_)),
                        Vec2::new(118.0, 50.0),
                        primary_button("Continue", 118.0),
                    )
                    .clicked()
                    {
                        *action = UiAction::StorageContinue;
                    }
                });
            });
        });
}

fn onboarding_storage_map(ui: &mut egui::Ui) {
    let width = ui.available_width();
    let rect = ui.allocate_space(Vec2::new(width, 78.0)).1;
    ui.painter()
        .rect_filled(rect, 12.0, Color32::from_rgb(23, 26, 26));
    ui.painter()
        .rect_stroke(rect, 12.0, Stroke::new(1.0, LINE), egui::StrokeKind::Inside);
    let item_width = rect.width() / 3.0;
    for (index, (label, path)) in [
        ("Game installs", "/installs"),
        ("Linux runtime", "/wine"),
        ("Downloads", "/cache"),
    ]
    .into_iter()
    .enumerate()
    {
        let item = egui::Rect::from_min_size(
            egui::pos2(rect.left() + item_width * index as f32, rect.top()),
            Vec2::new(item_width, rect.height()),
        );
        if index > 0 {
            ui.painter().line_segment(
                [item.left_top(), item.left_bottom()],
                Stroke::new(1.0, LINE),
            );
        }
        ui.painter().text(
            item.left_top() + Vec2::new(15.0, 18.0),
            egui::Align2::LEFT_TOP,
            label,
            FontId::new(11.0, egui::FontFamily::Proportional),
            FAINT,
        );
        ui.painter().text(
            item.left_top() + Vec2::new(15.0, 43.0),
            egui::Align2::LEFT_TOP,
            path,
            FontId::new(13.0, bold_family()),
            INK,
        );
    }
}

fn onboarding_sign_in(ui: &mut egui::Ui, draft: &OnboardingDraft, action: &mut UiAction) {
    if let Some(region) = draft.live_region {
        onboarding_region_confirmation(ui, draft, region, action);
        return;
    }
    let compact = ui.available_width() < 400.0;
    let later_width = if compact { 102.0 } else { 132.0 };
    let sign_in_width = if compact { 140.0 } else { 156.0 };
    let copy_height = if compact { 175.0_f32 } else { 93.0_f32 };
    let card_height = if compact { 220.0_f32 } else { 190.0_f32 };
    let content_height = if compact { 516.0_f32 } else { 426.0_f32 };
    tui(ui, ui.id().with("onboarding-sign-in"))
        .reserve_available_width()
        .style(taffy::Style {
            flex_direction: taffy::FlexDirection::Column,
            align_items: Some(taffy::AlignItems::Stretch),
            size: taffy::Size {
                width: percent(1.0_f32),
                height: length(content_height),
            },
            ..Default::default()
        })
        .show(|tui| {
            tui.style(taffy::Style {
                flex_direction: taffy::FlexDirection::Column,
                gap: length(15.0_f32),
                size: taffy::Size {
                    width: percent(1.0_f32),
                    height: length(copy_height),
                },
                ..Default::default()
            })
            .add(|tui| {
                tui.ui(|ui| onboarding_heading(ui, "Connect your Riot account"));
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
                            RichText::new("Sign in to let Riot confirm your Live region. Spatula keeps sign-in data only in a dedicated browser profile, and you can clear it at any time.")
                                .color(MUTED)
                                .size(14.0),
                        )
                        .wrap()
                        .halign(egui::Align::LEFT),
                    );
                });
            });
            tui.style(taffy::Style {
                margin: taffy::Rect {
                    top: length(41.0_f32),
                    ..length(0.0_f32)
                },
                size: taffy::Size {
                    width: percent(1.0_f32),
                    height: length(card_height),
                },
                ..Default::default()
            })
            .ui(|ui| {
                let card = ui.max_rect();
                ui.painter()
                    .rect_filled(card, 18.0, Color32::from_rgb(29, 33, 33));
                ui.painter().rect_stroke(
                    card,
                    18.0,
                    Stroke::new(1.0, LINE),
                    egui::StrokeKind::Inside,
                );
                egui_taffy::tui(ui, ui.id().with("riot-sign-in-card"))
                    .with_allocated_rect(card)
                    .style(taffy::Style {
                        flex_direction: taffy::FlexDirection::Column,
                        align_items: Some(taffy::AlignItems::Start),
                        gap: length(22.0_f32),
                        padding: length(24.0_f32),
                        size: percent(1.0_f32),
                        ..Default::default()
                    })
                    .show(|tui| {
                        tui.style(taffy::Style {
                            size: length(44.0_f32),
                            ..Default::default()
                        })
                        .ui(|ui| paint_riot_mark(ui, ui.max_rect()));
                        tui.style(taffy::Style {
                            flex_direction: taffy::FlexDirection::Column,
                            gap: length(10.0_f32),
                            size: taffy::Size {
                                width: percent(1.0_f32),
                                height: auto(),
                            },
                            ..Default::default()
                        })
                        .add(|tui| {
                            tui.ui(|ui| {
                                ui.label(
                                    RichText::new("Sign in with Riot Games")
                                        .font(FontId::new(20.0, bold_family()))
                                        .color(INK),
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
                                        RichText::new("A separate Riot sign-in window will open. Spatula uses Riot's authenticated account response to detect the matching Live release region.")
                                            .color(MUTED)
                                            .size(13.0),
                                    )
                                    .wrap(),
                                );
                            });
                        });
                    });
            });
            tui.style(taffy::Style {
                flex_direction: taffy::FlexDirection::Row,
                justify_content: Some(taffy::JustifyContent::SpaceBetween),
                align_items: Some(taffy::AlignItems::Center),
                margin: taffy::Rect {
                    top: length(if compact { 30.0_f32 } else { 52.0_f32 }),
                    ..length(0.0_f32)
                },
                size: taffy::Size {
                    width: percent(1.0_f32),
                    height: length(50.0_f32),
                },
                ..Default::default()
            })
            .add(|tui| {
                tui.style(taffy::Style {
                    size: taffy::Size {
                        width: length(76.0_f32),
                        height: length(50.0_f32),
                    },
                    ..Default::default()
                })
                .ui(|ui| {
                    if toned_button(
                        ui,
                        &TONE_GHOST,
                        true,
                        Vec2::new(76.0, 50.0),
                        egui::Button::new(RichText::new("Back").color(MUTED).size(13.0)),
                    )
                    .clicked()
                    {
                        *action = UiAction::StorageBack;
                    }
                });
                tui.style(taffy::Style {
                    flex_direction: taffy::FlexDirection::Row,
                    gap: length(10.0_f32),
                    size: taffy::Size {
                        width: length(later_width + sign_in_width + 10.0),
                        height: length(50.0_f32),
                    },
                    ..Default::default()
                })
                .add(|tui| {
                    tui.style(taffy::Style {
                        size: taffy::Size {
                            width: length(later_width),
                            height: length(50.0_f32),
                        },
                        ..Default::default()
                    })
                    .ui(|ui| {
                        if toned_button(
                            ui,
                            &TONE_SECONDARY,
                            !draft.finishing && !draft.probing_region,
                            Vec2::new(later_width, 50.0),
                            egui::Button::new(
                                RichText::new("Do this later")
                                    .color(INK)
                                    .font(FontId::new(14.0, bold_family())),
                            )
                            .corner_radius(11),
                        )
                        .clicked()
                        {
                            *action = UiAction::Finish {
                                channel: TftChannel::Pbe,
                            };
                        }
                    });
                    tui.style(taffy::Style {
                        size: taffy::Size {
                            width: length(sign_in_width),
                            height: length(50.0_f32),
                        },
                        ..Default::default()
                    })
                    .ui(|ui| {
                        if toned_button(
                            ui,
                            &TONE_PRIMARY,
                            !draft.finishing && !draft.probing_region,
                            Vec2::new(sign_in_width, 50.0),
                            primary_button(
                                if draft.probing_region {
                                    "Detecting region..."
                                } else {
                                    "Open Riot sign-in"
                                },
                                sign_in_width,
                            ),
                        )
                        .clicked()
                        {
                            *action = UiAction::ProbeOnboardingRegion;
                        }
                    });
                });
            });
        });
}

fn onboarding_region_confirmation(
    ui: &mut egui::Ui,
    draft: &OnboardingDraft,
    region: LiveRegion,
    action: &mut UiAction,
) {
    let compact = ui.available_width() < 400.0;
    let content_height = if compact { 470.0_f32 } else { 400.0_f32 };
    tui(ui, ui.id().with("onboarding-region-confirmation"))
        .reserve_available_width()
        .style(taffy::Style {
            flex_direction: taffy::FlexDirection::Column,
            justify_content: Some(taffy::JustifyContent::SpaceBetween),
            align_items: Some(taffy::AlignItems::Stretch),
            size: taffy::Size {
                width: percent(1.0_f32),
                height: length(content_height),
            },
            ..Default::default()
        })
        .show(|tui| {
            tui.style(taffy::Style {
                flex_direction: taffy::FlexDirection::Column,
                gap: length(15.0_f32),
                size: taffy::Size {
                    width: percent(1.0_f32),
                    height: auto(),
                },
                ..Default::default()
            })
            .add(|tui| {
                tui.ui(|ui| onboarding_heading(ui, "Confirm your Live region"));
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
                            RichText::new("Riot's authenticated account response selected this region. Live releases are region-specific; choose whether to manage Live or stay on PBE.")
                                .color(MUTED)
                                .size(14.0),
                        )
                        .wrap(),
                    );
                });
            });
            tui.style(taffy::Style {
                flex_direction: taffy::FlexDirection::Column,
                justify_content: Some(taffy::JustifyContent::Center),
                align_items: Some(taffy::AlignItems::Center),
                gap: length(8.0_f32),
                size: taffy::Size {
                    width: percent(1.0_f32),
                    height: length(150.0_f32),
                },
                ..Default::default()
            })
            .add_with_background_ui(
                TuiBackground::new()
                    .with_background_color(SURFACE_HIGH)
                    .with_border_color(LINE)
                    .with_border_width(1.0)
                    .with_corner_radius(18)
                    .draw(),
                |tui, _| {
                    tui.ui(|ui| {
                        ui.label(
                            RichText::new(region.id())
                                .font(FontId::new(34.0, serif_family()))
                                .color(LIME),
                        );
                    });
                    tui.ui(|ui| {
                        ui.label(RichText::new("Account-derived Live region").color(MUTED).size(12.0));
                    });
                },
            );
            tui.style(taffy::Style {
                flex_direction: taffy::FlexDirection::Row,
                justify_content: Some(taffy::JustifyContent::SpaceBetween),
                align_items: Some(taffy::AlignItems::Center),
                size: taffy::Size {
                    width: percent(1.0_f32),
                    height: length(50.0_f32),
                },
                ..Default::default()
            })
            .add(|tui| {
                tui.style(taffy::Style {
                    size: taffy::Size {
                        width: length(76.0_f32),
                        height: length(50.0_f32),
                    },
                    ..Default::default()
                })
                .ui(|ui| {
                    if toned_button(
                        ui,
                        &TONE_GHOST,
                        !draft.finishing,
                        Vec2::new(76.0, 50.0),
                        egui::Button::new(RichText::new("Back").color(MUTED).size(13.0)),
                    )
                    .clicked()
                    {
                        *action = UiAction::StorageBack;
                    }
                });
                tui.style(taffy::Style {
                    flex_direction: taffy::FlexDirection::Row,
                    gap: length(10.0_f32),
                    size: taffy::Size {
                        width: length(if compact { 248.0_f32 } else { 286.0_f32 }),
                        height: length(50.0_f32),
                    },
                    ..Default::default()
                })
                .add(|tui| {
                    let pbe_width = if compact { 102.0_f32 } else { 120.0_f32 };
                    let live_width = if compact { 136.0_f32 } else { 156.0_f32 };
                    tui.style(taffy::Style {
                        size: taffy::Size {
                            width: length(pbe_width),
                            height: length(50.0_f32),
                        },
                        ..Default::default()
                    })
                    .ui(|ui| {
                        if toned_button(
                            ui,
                            &TONE_SECONDARY,
                            !draft.finishing,
                            Vec2::new(pbe_width, 50.0),
                            secondary_button_sized("Use PBE", pbe_width, 50.0),
                        )
                        .clicked()
                        {
                            *action = UiAction::Finish {
                                channel: TftChannel::Pbe,
                            };
                        }
                    });
                    tui.style(taffy::Style {
                        size: taffy::Size {
                            width: length(live_width),
                            height: length(50.0_f32),
                        },
                        ..Default::default()
                    })
                    .ui(|ui| {
                        let label = if draft.finishing {
                            "Saving...".to_owned()
                        } else {
                            format!("Use Live ({region})")
                        };
                        if toned_button(
                            ui,
                            &TONE_PRIMARY,
                            !draft.finishing,
                            Vec2::new(live_width, 50.0),
                            primary_button(&label, live_width),
                        )
                        .clicked()
                        {
                            *action = UiAction::Finish {
                                channel: TftChannel::Live,
                            };
                        }
                    });
                });
            });
        });
}

fn paint_riot_mark(ui: &egui::Ui, rect: egui::Rect) {
    ui.painter().rect_filled(rect, 13.0, RUST);
    let image_rect = rect.shrink(9.0);
    egui::Image::from_bytes(
        "bytes://riot-games.svg",
        include_bytes!("../../assets/riot-games.svg").as_slice(),
    )
    .fit_to_exact_size(image_rect.size())
    .paint_at(ui, image_rect);
}

fn onboarding_heading(ui: &mut egui::Ui, text: &str) {
    let size = if ui.available_width() < 400.0 {
        32.0
    } else {
        36.0
    };
    ui.label(
        RichText::new(text)
            .font(FontId::new(size, bold_family()))
            .line_height(Some(40.0))
            .color(INK),
    );
}

fn topbar(
    ui: &mut egui::Ui,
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
                    .ui(|ui| account_identity(ui, account, region));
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

fn account_identity(ui: &mut egui::Ui, account: &str, region: Option<&str>) {
    let max_text_width = 260.0_f32;
    let text_width = ui
        .fonts_mut(|f| {
            f.layout_no_wrap(
                account.to_owned(),
                FontId::new(11.0, egui::FontFamily::Proportional),
                Color32::PLACEHOLDER,
            )
            .size()
            .x
        })
        .min(max_text_width);
    tui(ui, ui.id().with("account-identity"))
        .style(taffy::Style {
            size: taffy::Size {
                width: auto(),
                height: auto(),
            },
            ..Default::default()
        })
        .show(|tui| {
            tui.style(taffy::Style {
                flex_direction: taffy::FlexDirection::Row,
                align_items: Some(taffy::AlignItems::Center),
                gap: length(9.0_f32),
                padding: taffy::Rect {
                    left: length(12.0_f32),
                    right: length(12.0_f32),
                    top: length(7.0_f32),
                    bottom: length(7.0_f32),
                },
                size: taffy::Size {
                    width: auto(),
                    height: length(38.0_f32),
                },
                ..Default::default()
            })
            .add_with_background_ui(
                TuiBackground::new()
                    .with_background_color(SURFACE_HIGH)
                    .with_border_color(LINE)
                    .with_border_width(1.0)
                    .with_corner_radius(11)
                    .draw(),
                |tui, _| {
                    tui.style(taffy::Style {
                        size: length(20.0_f32),
                        flex_shrink: 0.0,
                        ..Default::default()
                    })
                    .ui(|ui| {
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::splat(20.0), egui::Sense::hover());
                        ui.painter().rect_filled(rect, 7.0, LIME);
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            account.chars().next().unwrap_or('?'),
                            FontId::new(9.0, bold_family()),
                            LIME_INK,
                        );
                    });
                    tui.style(taffy::Style {
                        size: taffy::Size {
                            width: length(text_width),
                            height: auto(),
                        },
                        flex_shrink: 0.0,
                        ..Default::default()
                    })
                    .wrap_mode(egui::TextWrapMode::Extend)
                    .ui(|ui| {
                        ui.add(
                            egui::Label::new(RichText::new(account).color(MUTED).size(11.0))
                                .truncate(),
                        );
                    });
                    if let Some(region) = region {
                        tui.style(taffy::Style {
                            size: taffy::Size {
                                width: length(1.0_f32),
                                height: length(18.0_f32),
                            },
                            flex_shrink: 0.0,
                            ..Default::default()
                        })
                        .ui(|ui| {
                            let rect = ui.max_rect();
                            ui.painter().rect_filled(rect, 0.5, LINE);
                        });
                        tui.style(taffy::Style {
                            size: taffy::Size {
                                width: auto(),
                                height: auto(),
                            },
                            flex_shrink: 0.0,
                            ..Default::default()
                        })
                        .wrap_mode(egui::TextWrapMode::Extend)
                        .ui(|ui| {
                            ui.label(
                                RichText::new(region)
                                    .color(LIME)
                                    .font(FontId::new(10.0, bold_family())),
                            );
                        });
                    }
                },
            );
        });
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
    let narrow = rect.width() < 760.0;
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
                    gap: length(20.0_f32),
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
                    tui.ui(|ui| {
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
                                        if narrow { 40.0 } else { 55.0 },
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
                            width: percent(1.0_f32),
                            height: auto(),
                        },
                        ..Default::default()
                    })
                    .ui(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new("Sign in with Riot. Spatula will prepare the standalone client, keep it current, and get you into TFT.")
                                    .color(MUTED)
                                    .size(13.0),
                            )
                            .wrap(),
                        );
                    });
                    tui.style(taffy::Style {
                        size: taffy::Size {
                            width: length(210.0_f32.min(left_width - 60.0)),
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
                        let response = toned_button(
                            ui,
                            &TONE_PRIMARY,
                            !active,
                            Vec2::new(ui.available_width(), 50.0),
                            primary_button(label, ui.available_width()),
                        );
                        let icon = egui::Rect::from_center_size(
                            egui::pos2(response.rect.left() + 27.0, response.rect.center().y),
                            Vec2::splat(22.0),
                        );
                        egui::Image::from_bytes(
                            "bytes://riot-games.svg",
                            include_bytes!("../../assets/riot-games.svg").as_slice(),
                        )
                        .fit_to_exact_size(icon.size())
                        .paint_at(ui, icon);
                        if response.clicked() {
                            action = UiAction::SignIn;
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
                        if model.operation.request == Some(OperationRequest::SignIn)
                            && model.operation.phase == OperationPhase::Failed
                        {
                            ui.label(RichText::new("Sign-in failed. Try again.").color(DANGER).size(10.0));
                        }
                    });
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

#[derive(Clone, Copy)]
struct ChannelUiState<'a> {
    transitioning: bool,
    live_region_confirmed: bool,
    error: Option<&'a str>,
}

fn launcher_panel(
    ui: &mut egui::Ui,
    model: &AppModel,
    operation: &OperationService,
    hero_art: &egui::TextureHandle,
    channel_ui: ChannelUiState<'_>,
) -> UiAction {
    let available = ui.available_size();
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(available.x, available.y.max(510.0)),
        egui::Sense::hover(),
    );
    paint_hero_art(ui, rect, hero_art);
    ui.painter()
        .rect_stroke(rect, 20.0, Stroke::new(1.0, LINE), egui::StrokeKind::Inside);
    let narrow = rect.width() < 760.0;
    let padding = if narrow { 24.0_f32 } else { 56.0_f32 };
    let card_height = if narrow { 222.0_f32 } else { 232.0_f32 };
    let card_width = if narrow { rect.width() - 48.0 } else { 580.0 };
    let mut panel_action = UiAction::None;
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
        tui(ui, ui.id().with("artwork-overlay"))
            .reserve_available_space()
            .style(taffy::Style {
                flex_direction: taffy::FlexDirection::Column,
                justify_content: Some(taffy::JustifyContent::SpaceBetween),
                align_items: Some(taffy::AlignItems::Start),
                size: percent(1.0_f32),
                padding: taffy::Rect {
                    top: length(if narrow { 26.0_f32 } else { 45.0_f32 }),
                    right: length(0.0_f32),
                    bottom: length(if narrow { 26.0_f32 } else { 45.0_f32 }),
                    left: length(padding),
                },
                ..Default::default()
            })
            .show(|tui| {
                tui.style(taffy::Style {
                    size: taffy::Size {
                        width: auto(),
                        height: length(32.0_f32),
                    },
                    ..Default::default()
                })
                .ui(|ui| release_version_badge(ui, model));
                tui.style(taffy::Style {
                    size: taffy::Size {
                        width: length(card_width),
                        height: length(card_height),
                    },
                    ..Default::default()
                })
                .ui(|ui| {
                    let card = ui.max_rect();
                    ui.painter().rect_filled(
                        card,
                        18.0,
                        Color32::from_rgba_unmultiplied(7, 10, 10, 209),
                    );
                    ui.painter().rect_stroke(
                        card,
                        18.0,
                        Stroke::new(1.0, Color32::from_white_alpha(31)),
                        egui::StrokeKind::Inside,
                    );
                    panel_action = game_copy(
                        ui,
                        model,
                        operation,
                        narrow,
                        channel_ui.transitioning,
                        channel_ui.live_region_confirmed,
                        channel_ui.error,
                    );
                });
            });
    });
    panel_action
}

fn release_version_badge(ui: &mut egui::Ui, model: &AppModel) {
    let version = model
        .channel
        .current_version
        .as_deref()
        .or(model.channel.installed_version.as_deref())
        .and_then(release_version_label);
    let Some(version) = version else {
        return;
    };
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(10, 13, 13, 184))
        .stroke(Stroke::new(1.0, Color32::from_white_alpha(33)))
        .corner_radius(9)
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.label(
                RichText::new(version)
                    .font(FontId::new(10.0, bold_family()))
                    .color(INK),
            );
        });
}

fn release_version_label(version: &str) -> Option<String> {
    let mut parts = version.strip_prefix("rls-")?.split('.');
    let major = parts.next()?.parse::<u16>().ok()?;
    let minor = parts.next()?.parse::<u16>().ok()?;
    Some(format!("TFT {major}.{minor}"))
}

fn game_copy(
    ui: &mut egui::Ui,
    model: &AppModel,
    operation: &OperationService,
    narrow: bool,
    channel_switching: bool,
    live_region_confirmed: bool,
    channel_error: Option<&str>,
) -> UiAction {
    let mut action = UiAction::None;
    let title_size = if narrow { 43.0 } else { 57.0 };
    tui(ui, ui.id().with("launcher-action-card"))
        .reserve_available_space()
        .style(taffy::Style {
            flex_direction: taffy::FlexDirection::Column,
            justify_content: Some(taffy::JustifyContent::SpaceBetween),
            align_items: Some(taffy::AlignItems::Stretch),
            padding: taffy::Rect {
                top: length(25.0_f32),
                right: length(30.0_f32),
                bottom: length(28.0_f32),
                left: length(30.0_f32),
            },
            size: percent(1.0_f32),
            ..Default::default()
        })
        .show(|tui| {
            tui.style(taffy::Style {
                flex_direction: taffy::FlexDirection::Column,
                align_items: Some(taffy::AlignItems::Stretch),
                gap: length(if narrow { 9.0_f32 } else { 0.0_f32 }),
                size: taffy::Size {
                    width: percent(1.0_f32),
                    height: auto(),
                },
                ..Default::default()
            })
            .add(|tui| {
                tui.ui(|ui| {
                    ui.label(
                            RichText::new("Enchanted Wilds")
                            .font(FontId::new(title_size, serif_family()))
                            .color(INK),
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
                            RichText::new("Build around powerful Wisps and discover new traits in Enchanted Wilds.")
                                .color(MUTED)
                                .size(14.0),
                        )
                        .wrap(),
                    );
                });
            });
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
                    let blocked =
                        channel_switching
                            || (model.track.channel() == TftChannel::Live
                                && !live_region_confirmed)
                            || channel_error.is_some()
                            || operation.is_busy()
                            || model.operation.is_active()
                            || model
                                .channel
                                .primary_request_for(model.track.channel())
                                .is_none();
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
                            // First install always prompts for the install
                            // location instead of silently using the stored root.
                            action = UiAction::Pick(PickerTarget::Install);
                        } else if let Some(request) =
                            model.channel.primary_request_for(model.track.channel())
                        {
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
                .ui(|ui| action_status(ui, model, operation, channel_error));
            });
        });
    action
}

fn launcher_action_label(model: &AppModel) -> String {
    if model.operation.is_active() {
        return active_action_label(model.operation.request).to_owned();
    }
    match model.channel.state {
        ChannelState::Absent => "Install & play",
        ChannelState::Current => "Play",
        ChannelState::Outdated => "Update & play",
        ChannelState::Damaged | ChannelState::Interrupted => "Repair & play",
        _ => model.channel.action_label_for(model.track.channel()),
    }
    .to_owned()
}

fn active_action_label(request: Option<OperationRequest>) -> &'static str {
    match request {
        Some(OperationRequest::Ensure) => "Installing...",
        Some(OperationRequest::Update) => "Updating...",
        Some(OperationRequest::Repair) => "Repairing...",
        Some(OperationRequest::Verify) => "Verifying...",
        Some(OperationRequest::Inspect) => "Checking...",
        Some(OperationRequest::Launch) => "Launching...",
        Some(OperationRequest::SignIn) => "Signing in...",
        Some(OperationRequest::ClearSignInData) => "Clearing sign-in data...",
        Some(OperationRequest::Run) | None => "Working...",
    }
}

fn action_status(
    ui: &mut egui::Ui,
    model: &AppModel,
    operation: &OperationService,
    channel_error: Option<&str>,
) {
    let full_width = ui.available_width();
    let show_cancel = model.operation.is_active();
    let width = if show_cancel {
        (full_width - 108.0).max(0.0)
    } else {
        full_width
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 50.0), egui::Sense::click());
    if response.clicked() && model.operation.is_active() {
        let _ = operation.cancel();
    }
    if let Some(error) = channel_error {
        ui.painter().text(
            rect.left_top() + Vec2::new(0.0, 4.0),
            egui::Align2::LEFT_TOP,
            "Channel setup failed",
            FontId::new(12.0, bold_family()),
            DANGER,
        );
        ui.painter().text(
            rect.left_top() + Vec2::new(0.0, 24.0),
            egui::Align2::LEFT_TOP,
            error,
            FontId::proportional(10.0),
            MUTED,
        );
    } else if let Some(progress) = model.operation.progress {
        let fraction = progress
            .total
            .filter(|total| *total > 0)
            .map_or(0.0, |total| progress.completed as f32 / total as f32);
        let percent = (fraction * 100.0).round() as u32;
        ui.painter().text(
            rect.left_top() + Vec2::new(0.0, 5.0),
            egui::Align2::LEFT_TOP,
            progress_label(model.operation.phase, progress.stage, percent),
            FontId::new(12.0, bold_family()),
            MUTED,
        );
        let track = egui::Rect::from_min_size(
            rect.left_top() + Vec2::new(0.0, 34.0),
            Vec2::new(width, 6.0),
        );
        ui.painter()
            .rect_filled(track, 3.0, Color32::from_white_alpha(31));
        ui.painter().rect_filled(
            egui::Rect::from_min_max(
                track.left_top(),
                egui::pos2(
                    track.left() + track.width() * fraction.clamp(0.0, 1.0),
                    track.bottom(),
                ),
            ),
            3.0,
            LIME,
        );
    } else if model.operation.is_active() {
        ui.ctx().request_repaint();
        ui.painter().text(
            rect.left_top() + Vec2::new(0.0, 10.0),
            egui::Align2::LEFT_TOP,
            busy_copy(model.operation.phase),
            FontId::new(12.0, bold_family()),
            MUTED,
        );
        let track = egui::Rect::from_min_size(
            rect.left_top() + Vec2::new(0.0, 34.0),
            Vec2::new(width, 6.0),
        );
        ui.painter()
            .rect_filled(track, 3.0, Color32::from_white_alpha(31));
        let time = ui.ctx().input(|input| input.time);
        let phase = (time / 1.6).fract() as f32;
        let eased = 0.5 - 0.5 * (std::f32::consts::TAU * phase).cos();
        let shuttle_width = track.width() * 0.4;
        let shuttle_left = track.left() + (track.width() - shuttle_width) * eased;
        ui.painter().rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(shuttle_left, track.top()),
                egui::pos2(shuttle_left + shuttle_width, track.bottom()),
            ),
            3.0,
            LIME,
        );
    } else if let Some((heading, description, color)) = state_copy(model) {
        ui.painter().text(
            rect.left_top() + Vec2::new(0.0, 4.0),
            egui::Align2::LEFT_TOP,
            heading,
            FontId::new(12.0, bold_family()),
            color,
        );
        ui.painter().text(
            rect.left_top() + Vec2::new(0.0, 24.0),
            egui::Align2::LEFT_TOP,
            description,
            FontId::proportional(10.0),
            MUTED,
        );
    }
    if show_cancel {
        // Visible Cancel pill over the artwork, matching the design's
        // semi-transparent overlay treatment. The whole status rect remains
        // clickable as before; this gives the affordance a visible target.
        let button_size = Vec2::new(96.0, 38.0);
        let button_rect = egui::Rect::from_min_size(
            egui::pos2(
                rect.max.x + 12.0,
                rect.top() + (rect.height() - button_size.y) / 2.0,
            ),
            button_size,
        );
        let mut style = ui.style().clone();
        apply_tone(&mut Arc::make_mut(&mut style).visuals, &TONE_OVERLAY);
        ui.scope_builder(egui::UiBuilder::new().style(style), |ui| {
            if ui
                .put(
                    button_rect,
                    egui::Button::new(RichText::new("Cancel").color(INK).size(12.0))
                        .corner_radius(11.0),
                )
                .clicked()
            {
                let _ = operation.cancel();
            }
        });
    }
}

fn progress_label(phase: OperationPhase, stage: ProgressStage, percent: u32) -> String {
    let activity = match stage {
        ProgressStage::Download if phase == OperationPhase::PreparingRuntime => {
            "Downloading runtime"
        }
        ProgressStage::Download => "Downloading game files",
        ProgressStage::Materialize => "Installing game files",
        ProgressStage::VerifyArtifact => "Verifying runtime",
        ProgressStage::Extract => "Extracting runtime",
        ProgressStage::Configure => "Configuring runtime",
        ProgressStage::Bootstrap => "Booting wine prefix",
        ProgressStage::Commit => "Committing update",
        ProgressStage::Start | ProgressStage::Supervise => "Starting client",
        ProgressStage::Inspect | ProgressStage::Verify => "Verifying files",
    };
    format!("{activity} · {percent}%")
}

fn busy_copy(phase: OperationPhase) -> &'static str {
    match phase {
        OperationPhase::ResolvingTarget => "Resolving installation target...",
        OperationPhase::ReconcilingInstallation => "Preparing installation...",
        OperationPhase::VerifyingInstallation => "Verifying installation...",
        OperationPhase::PreparingRuntime => "Preparing runtime...",
        OperationPhase::AcquiringAuthorization => "Waiting for browser authorization...",
        OperationPhase::StartingClient | OperationPhase::SupervisingStartup => {
            "Starting TFT Client..."
        }
        OperationPhase::ClearingSignInData => "Clearing sign-in data...",
        _ => "Working...",
    }
}

fn state_copy(model: &AppModel) -> Option<(&'static str, &'static str, Color32)> {
    Some(match model.channel.state {
        ChannelState::Absent if model.track.channel() == TftChannel::Live => {
            ("Not installed", "Download the standalone client.", INK)
        }
        ChannelState::Absent => ("Not installed", "Download and prepare TFT PBE.", INK),
        ChannelState::Current if model.track.channel() == TftChannel::Live => {
            ("Ready to play", "The standalone client is current.", GREEN)
        }
        ChannelState::Outdated if model.track.channel() == TftChannel::Live => {
            ("Update available", "A newer TFT build is ready.", LIME)
        }
        ChannelState::Outdated => ("Update available", "A newer PBE build is ready.", LIME),
        ChannelState::Damaged | ChannelState::Interrupted => {
            ("Repair required", "Some game files need attention.", DANGER)
        }
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RegionConfirmation {
    Pending,
    Cancel,
    UseLive,
}

fn live_region_confirmation_dialog(ctx: &egui::Context, region: LiveRegion) -> RegionConfirmation {
    let mut result = RegionConfirmation::Pending;
    ctx.layer_painter(egui::LayerId::new(
        egui::Order::Middle,
        egui::Id::new("live-region-backdrop"),
    ))
    .rect_filled(ctx.content_rect(), 0.0, Color32::from_black_alpha(205));
    egui::Window::new("live-region-confirmation")
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .fixed_size(Vec2::new(
            460.0_f32.min(ctx.content_rect().width() - 32.0),
            260.0_f32,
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
                    RichText::new("Confirm your Live region")
                        .color(INK)
                        .font(FontId::new(24.0, bold_family())),
                );
                ui.add_space(12.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(format!(
                            "Riot's authenticated account response selected {region}. Live releases are region-specific."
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
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Account-derived region")
                                    .color(MUTED)
                                    .size(12.0),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        RichText::new(region.id())
                                            .color(LIME)
                                            .font(FontId::new(18.0, bold_family())),
                                    );
                                },
                            );
                        });
                    });
                ui.add_space(22.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if toned_button(
                        ui,
                        &TONE_PRIMARY,
                        true,
                        Vec2::new(150.0, 46.0),
                        primary_button("Use Live", 150.0),
                    )
                    .clicked()
                    {
                        result = RegionConfirmation::UseLive;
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
                        result = RegionConfirmation::Cancel;
                    }
                });
            });
        });
    if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
        RegionConfirmation::Cancel
    } else {
        result
    }
}

fn settings_dialog(
    ctx: &egui::Context,
    open: &mut bool,
    change: &mut SettingsChange,
    config: &RuntimeConfig,
    model: &AppModel,
    operation: &OperationService,
) -> UiAction {
    let mut action = UiAction::None;
    let size = Vec2::new(
        538.0_f32.min(ctx.content_rect().width() - 32.0),
        488.0_f32.min(ctx.content_rect().height() - 32.0),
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
            ui.set_min_size(Vec2::new(size.x - 44.0, size.y - 32.0));
            let running = operation.is_busy() || model.operation.is_active() || change.applying;
            let selected_root = change
                .selected_root
                .as_deref()
                .unwrap_or_else(|| config.storage.data_root());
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
                                    RichText::new("×")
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
                        gap: length(19.0_f32),
                        margin: taffy::Rect {
                            top: length(26.0_f32),
                            ..length(0.0_f32)
                        },
                        size: taffy::Size {
                            width: percent(1.0_f32),
                            height: length(132.0_f32),
                        },
                        ..Default::default()
                    })
                    .add(|tui| {
                        tui.style(taffy::Style {
                            flex_direction: taffy::FlexDirection::Column,
                            gap: length(7.0_f32),
                            size: taffy::Size {
                                width: percent(1.0_f32),
                                height: length(63.0_f32),
                            },
                            ..Default::default()
                        })
                        .add(|tui| {
                            tui.ui(|ui| setting_heading(ui, "Storage location"));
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
                                        RichText::new("Game files, downloads, and the Linux compatibility runtime are managed under this folder.")
                                            .color(MUTED)
                                            .size(13.0),
                                    )
                                    .wrap(),
                                );
                            });
                        });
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
                                                RichText::new(selected_root.display().to_string())
                                                    .color(INK)
                                                    .size(13.0),
                                            )
                                            .truncate(),
                                        );
                                    });
                            });
                            let button_width = if change.selected_root.is_none() {
                                122.0_f32
                            } else {
                                160.0_f32
                            };
                            tui.style(taffy::Style {
                                size: taffy::Size {
                                    width: length(button_width),
                                    height: length(50.0_f32),
                                },
                                flex_shrink: 0.0,
                                ..Default::default()
                            })
                            .ui(|ui| {
                                if change.selected_root.is_none() {
                                    if toned_button(
                                        ui,
                                        &TONE_SECONDARY,
                                        config.source != ConfigurationSource::Environment
                                            && !running
                                            && !change.applying,
                                        Vec2::new(122.0, 50.0),
                                        secondary_button_sized("Change", 122.0, 50.0),
                                    )
                                    .clicked()
                                    {
                                        action = UiAction::Pick(PickerTarget::Settings);
                                    }
                                } else if toned_button(
                                    ui,
                                    &TONE_PRIMARY,
                                    !running,
                                    Vec2::new(160.0, 50.0),
                                    primary_button(
                                        if change.applying {
                                            "Saving..."
                                        } else {
                                            "Use this folder"
                                        },
                                        160.0,
                                    ),
                                )
                                .clicked()
                                {
                                    action = UiAction::ApplySettings;
                                }
                            });
                        });
                    });
                    taffy_divider(tui, 27.0);
                    settings_action_row(
                        tui,
                        "Installation tools",
                        "Routine verification and repair are automatic.\nUse these only when troubleshooting.",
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
                        "Delete the entire dedicated browser profile.\nYou will need to sign in again.",
                        168.0,
                        |ui| {
                            if toned_button(
                                ui,
                                &TONE_DANGER,
                                !running,
                                Vec2::new(168.0, 50.0),
                                secondary_button_colored(
                                    "Clear sign-in data",
                                    168.0,
                                    50.0,
                                    DANGER,
                                ),
                            )
                            .clicked()
                            {
                                action = UiAction::ClearSignInData;
                            }
                        },
                    );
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
    ui.painter()
        .rect_filled(rect, 20.0, Color32::from_rgba_unmultiplied(7, 16, 16, 115));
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

    #[test]
    fn onboarding_starts_without_a_persisted_or_selected_path() {
        let draft = OnboardingDraft::default();
        assert_eq!(draft.step, OnboardingStep::Storage);
        assert_eq!(draft.selected_root, None);
        assert_eq!(draft.validation, DraftValidation::Missing);
    }
}
