use super::components::{
    glass_pill_button, gold_cta_button, hero_title_block, launcher_shell, subdued_pill, top_bar,
};
use crate::app::state::{AccountSetup, BootstrapState, LauncherState};
use crate::app::theme::{colors, font, icon_riot, icon_spatula};
use rune::{El, col, row, text};

pub(super) fn loading_chrome(state: &LauncherState) -> El {
    let show_account = state.account_display().is_some();
    let show_channel = state.preloaded_track.is_some();
    checking_shell(state, show_account, show_channel)
}

pub(super) fn resuming_chrome(state: &LauncherState) -> El {
    let show_channel = state.preloaded_track.is_some() || state.runtime_config().is_some();
    checking_shell(state, true, show_channel)
}

fn checking_shell(state: &LauncherState, show_account: bool, show_channel: bool) -> El {
    let actions = row()
        .key("idle-actions")
        .items_center()
        .gap(10.0)
        .child(subdued_pill("Checking…"));
    launcher_shell(
        top_bar(state, show_account, show_channel),
        None,
        colors::ink_muted(),
        actions,
    )
}

pub(super) fn bootstrap_error_chrome(state: &LauncherState) -> El {
    let message = match &state.bootstrap {
        BootstrapState::Invalid(failure) => failure.message(),
        BootstrapState::ExplicitError(err) => err.to_string(),
        _ => "Launcher configuration is unavailable.".to_owned(),
    };
    col()
        .key("error-screen")
        .w_full()
        .h_full()
        .justify_between()
        .child(
            row()
                .w_full()
                .h(72.0)
                .px(28.0)
                .items_center()
                .gap(10.0)
                .child(icon_spatula(24.0))
                .child(text("Spatula").font(font(16.0, 700.0)).color(colors::ink())),
        )
        .child(
            row()
                .w_full()
                .px(28.0)
                .pb(28.0)
                .items_end()
                .justify_between()
                .gap(20.0)
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(6.0)
                        .child(
                            text("Configuration error")
                                .font(font(28.0, 700.0))
                                .color(colors::ink()),
                        )
                        .child(
                            text(message)
                                .font(font(13.5, 500.0))
                                .color(colors::danger())
                                .wrap(),
                        ),
                )
                .child(glass_pill_button("retry-bootstrap", "Retry", |s, _| {
                    s.bootstrap = BootstrapState::Loading;
                    s.start_bootstrap();
                })),
        )
}

pub(super) fn signed_out_chrome(state: &LauncherState) -> El {
    let signing_in = matches!(state.account_setup, AccountSetup::SigningIn { .. });
    let error = match &state.account_setup {
        AccountSetup::SignedOut { error } => error.as_deref(),
        _ => None,
    };

    let action = if signing_in {
        row()
            .gap(10.0)
            .items_center()
            .child(subdued_pill("Waiting for sign-in…"))
            .child(glass_pill_button("cancel-signin", "Cancel", |s, _| {
                s.cancel_sign_in();
            }))
    } else {
        gold_cta_button(
            "sign-in-btn",
            "Sign in with Riot",
            Some(icon_riot(18.0, colors::accent_ink())),
            |s, _| s.start_sign_in(),
        )
    };

    col()
        .key("signed-out-screen")
        .w_full()
        .h_full()
        .justify_between()
        .child(top_bar(state, false, false))
        .child(
            row()
                .key("signed-out-dock")
                .w_full()
                .px(32.0)
                .pb(32.0)
                .items_end()
                .justify_between()
                .gap(24.0)
                .child(hero_title_block(
                    "Teamfight Tactics",
                    error,
                    colors::danger(),
                ))
                .child(action),
        )
}
