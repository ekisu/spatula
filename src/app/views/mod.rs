mod account;
mod components;
mod dialogs;
mod install;
mod main_screen;
mod popovers;
mod progress;
mod settings;
#[cfg(test)]
mod tests;

use self::account::{bootstrap_error_chrome, loading_chrome, resuming_chrome, signed_out_chrome};
use self::dialogs::{modal_layer, modal_scrim, region_mismatch_modal};
use self::install::install_location_modal;
use self::main_screen::main_launcher_chrome;
use self::popovers::{account_popover, game_menu_popover};
use self::settings::settings_modal;
use crate::app::state::{
    AccountSetup, ActiveModal, ActivePopover, BootstrapState, LauncherState, SceneScreen,
};
use crate::app::theme::colors;
use rune::{Color, Cursor, Cx, El, Key, KeyEvent, SurfaceFit, Tx, el};
use std::f32::consts::PI;

pub fn view(state: &LauncherState, cx: &mut Cx<LauncherState>) -> El {
    cx.foreground(colors::ink());
    cx.press_cursor(Cursor::Pointer);
    cx.press_on_return();

    let screen = resolve_screen(state);
    let art = match screen {
        ResolvedScreen::SignedOut | ResolvedScreen::BootstrapError => &state.fallback_art,
        ResolvedScreen::Loading | ResolvedScreen::Resuming | ResolvedScreen::Main => {
            &state.hero_art
        }
    };

    let mut root = el()
        .key("root")
        .w_full()
        .h_full()
        .fill(colors::ground())
        // Full-bleed edge-to-edge hero artwork
        .child(
            el().key("hero-artwork")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .pixels_fit(art, SurfaceFit::Fill),
        )
        // Top legibility scrim
        .child(
            el().key("scrim-top")
                .pin(Some(0.0), Some(0.0), Some(0.0), None)
                .h(136.0)
                .linear_gradient(
                    PI,
                    [
                        (0.0, colors::ground().alpha(0.84)),
                        (0.55, colors::ground().alpha(0.36)),
                        (1.0, Color::TRANSPARENT),
                    ],
                ),
        )
        // Bottom legibility scrim
        .child(
            el().key("scrim-bottom")
                .pin(Some(0.0), None, Some(0.0), Some(0.0))
                .h(280.0)
                .linear_gradient(
                    PI,
                    [
                        (0.0, Color::TRANSPARENT),
                        (0.38, colors::ground().alpha(0.48)),
                        (0.76, colors::ground().alpha(0.86)),
                        (1.0, colors::ground().alpha(0.96)),
                    ],
                ),
        );

    // Main foreground chrome (top bar + bottom dock / state body)
    let foreground = match screen {
        ResolvedScreen::Loading => loading_chrome(state),
        ResolvedScreen::BootstrapError => bootstrap_error_chrome(state),
        ResolvedScreen::SignedOut => signed_out_chrome(state),
        ResolvedScreen::Resuming => resuming_chrome(state),
        ResolvedScreen::Main => main_launcher_chrome(state),
    };
    root = root.child(foreground);

    // Popovers (click-outside dismiss layer + glass dropdown)
    if state.active_popover != ActivePopover::None {
        root = root
            .child(
                el().key("popover-backdrop")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    // Pressable only to dismiss: keep the arrow cursor.
                    .cursor(Cursor::Default)
                    .hit()
                    .on_background_press(|s: &mut LauncherState| {
                        s.active_popover = ActivePopover::None;
                    }),
            )
            .child(match state.active_popover {
                ActivePopover::Account => account_popover(state),
                ActivePopover::GameMenu => game_menu_popover(state),
                ActivePopover::None => el(),
            });
    }

    // Modals (frosted glass centered dialog over dimmed scrim)
    let modal = match &state.active_modal {
        ActiveModal::None => None,
        ActiveModal::Settings => Some(("settings-modal", settings_modal(state))),
        ActiveModal::InstallLocation(modal) => {
            Some(("install-location-modal", install_location_modal(modal)))
        }
        ActiveModal::RegionMismatch(notice) => {
            Some(("region-mismatch-modal", region_mismatch_modal(*notice)))
        }
    };
    if let Some((key, _)) = &modal {
        root = root.child(modal_scrim(key));
    }
    root.child(modal_layer(modal.map(|(_, card)| card)))
}

pub fn on_key(state: &mut LauncherState, event: &KeyEvent, tx: &mut Tx) -> bool {
    match event.key {
        Key::Escape => state.dismiss_transient(),
        Key::Command('q') => {
            state.request_quit(tx);
            true
        }
        Key::Command('w') => {
            tx.close_window();
            true
        }
        _ => false,
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ResolvedScreen {
    Loading,
    BootstrapError,
    SignedOut,
    Resuming,
    Main,
}

fn resolve_screen(state: &LauncherState) -> ResolvedScreen {
    if let Some(mock) = &state.scene_mock {
        return match mock.screen {
            SceneScreen::SignedOut => ResolvedScreen::SignedOut,
            SceneScreen::Resuming => ResolvedScreen::Resuming,
            SceneScreen::Main => ResolvedScreen::Main,
        };
    }
    match &state.bootstrap {
        BootstrapState::Loading => ResolvedScreen::Loading,
        BootstrapState::Invalid(_) | BootstrapState::ExplicitError(_) => {
            ResolvedScreen::BootstrapError
        }
        BootstrapState::Ready(_) => match &state.account_setup {
            AccountSetup::SignedOut { .. } | AccountSetup::SigningIn { .. } => {
                ResolvedScreen::SignedOut
            }
            AccountSetup::Resuming { .. } => ResolvedScreen::Resuming,
            AccountSetup::Confirmed | AccountSetup::Switching { .. } => ResolvedScreen::Main,
        },
    }
}
