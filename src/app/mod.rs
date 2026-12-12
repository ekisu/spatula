mod model;
pub mod startup;
mod state;
mod theme;
mod tray;
mod views;

pub use model::{AppModel, ChannelState, ChannelStatus, ClientStatus, UpdateCheckStatus};
pub use state::{AppRuntime, BootstrapFailure, BootstrapState, DraftValidation, LauncherState};

use rune::{App, AppSpec, ColorScheme};

use crate::app::state::SCENES;
use crate::app::theme::{FONT_FAMILY, FONT_PLUS_JAKARTA_SANS};
use crate::app::tray::TrayController;
use crate::app::views::{on_key, view};

pub const DEFAULT_WINDOW_SIZE: (f32, f32) = (1100.0, 720.0);
pub const MIN_WINDOW_SIZE: (f32, f32) = (700.0, 640.0);
const APP_ID: &str = "dev.spatula.launcher";

pub fn run_desktop() {
    rune::set_app_id(APP_ID);
    // Keep tooling and explicit test roots independent of the user's desktop session.
    let early = !rune::is_headless() && std::env::args_os().len() == 1;
    if early
        && std::env::var_os("SPATULA_CONFIGURATION_SOURCE").is_none()
        && !rune::single_instance(APP_ID)
    {
        return;
    }

    let spec = AppSpec::<LauncherState> {
        min_size: Some(MIN_WINDOW_SIZE),
        scenes: SCENES,
        fonts: &[FONT_PLUS_JAKARTA_SANS],
        families: (FONT_FAMILY, FONT_FAMILY),
        on_key: Some(on_key),
        ..AppSpec::new("Spatula", DEFAULT_WINDOW_SIZE, default_state, view)
    };

    let tray = TrayController::empty();
    let app = App::new(spec)
        .color_scheme(ColorScheme::Dark)
        .keep_running()
        .release_gpu_when_closed()
        .prewarm_effects(true)
        .on_close_request(|state, tx| state.on_close_request(tx));

    let handle = app.handle();
    let init_handle = handle.clone();
    let init_tray = tray.clone();
    let tray_for_install = tray.clone();

    tray_for_install.install(handle.clone());

    app.init(move || {
        // Interactive scenes aren't headless, and Rune applies them only after init.
        if early {
            LauncherState::spawn_bootstrap(init_handle.clone());
        }
        LauncherState::new(Some(init_handle), init_tray)
    })
    .on_ready(move |_| {
        if !early {
            handle.update(|state, _| state.start_bootstrap());
        }
    })
    .run();

    tray.shutdown();
}

fn default_state() -> LauncherState {
    LauncherState::new(None, TrayController::empty())
}
