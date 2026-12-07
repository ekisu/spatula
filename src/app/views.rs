use std::f32::consts::PI;

use rune::{
    Color, Cursor, Cx, El, Key, KeyEvent, LoopSpec, SurfaceFit, Tx, col, el, row, spacer, text,
};

use crate::config::{CloseWindowAction, OnGameLaunch, PreferencesFailure};
use crate::operation::{OperationPhase, OperationRequest, ProgressStage};

use super::model::{AppModel, ChannelState};
use super::state::{
    AccountSetup, ActiveModal, ActivePopover, BootstrapState, DraftValidation,
    ESTIMATED_INSTALL_BYTES, InstallIntent, InstallLocationModal, LauncherState, RegionNotice,
    SceneScreen, activity_label, format_bytes_short, format_elapsed_minutes, phase_label,
    release_version_short, track_badge_label,
};
use super::theme::{
    colors, font, font_tnum, icon_chevron_down, icon_close, icon_download, icon_folder, icon_gear,
    icon_menu, icon_play, icon_refresh, icon_riot, icon_spatula, icon_stop, icon_wrench,
};

pub fn view(state: &LauncherState, cx: &mut Cx<LauncherState>) -> El {
    cx.foreground(colors::ink());
    cx.press_cursor(Cursor::Pointer);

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
                    .hit()
                    .on_press(|s: &mut LauncherState| {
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
    match &state.active_modal {
        ActiveModal::None => {}
        ActiveModal::Settings => {
            root = root.child(modal_wrapper("settings-modal", settings_modal(state)));
        }
        ActiveModal::InstallLocation(modal) => {
            root = root.child(modal_wrapper(
                "install-location-modal",
                install_location_modal(modal),
            ));
        }
        ActiveModal::RegionMismatch(notice) => {
            root = root.child(modal_wrapper(
                "region-mismatch-modal",
                region_mismatch_modal(*notice),
            ));
        }
    }

    root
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
            AccountSetup::Confirmed => ResolvedScreen::Main,
        },
    }
}

// ---------------------------------------------------------------------------
// Top Bar
// ---------------------------------------------------------------------------

fn top_bar(state: &LauncherState, show_account: bool, show_channel: bool) -> El {
    let mut left = row()
        .key("brand")
        .items_center()
        .gap(10.0)
        .child(icon_spatula(24.0))
        .child(
            text("Spatula")
                .font(font(16.0, 700.0))
                .color(colors::ink())
                .text_shadow(0.0, 1.0, 6.0, colors::shadow_dark()),
        );

    if show_channel {
        let badge = track_badge_label(state.current_track());
        left = left.child(
            row()
                .key("channel-pill")
                .h(24.0)
                .px(10.0)
                .center()
                .radius(999.0)
                .backdrop_blur(12.0)
                .fill(colors::glass())
                .border(1.0, colors::border())
                .child(
                    text(badge)
                        .font(font(11.5, 600.0))
                        .color(colors::ink_muted()),
                ),
        );
    }

    let mut right = row().key("top-actions").items_center().gap(8.0);
    if show_account && let Some(account) = state.account_display() {
        let active = state.active_popover == ActivePopover::Account;
        right = right.child(
            row()
                .key("account-pill")
                .role("button")
                .label(format!("Account {account}"))
                .hit()
                .cursor(Cursor::Pointer)
                .h(36.0)
                .px(14.0)
                .gap(8.0)
                .items_center()
                .radius(999.0)
                .backdrop_blur(14.0)
                .fill(if active {
                    colors::glass_hover()
                } else {
                    colors::glass()
                })
                .hover_fill(colors::glass_hover())
                .press_fill(colors::glass_press())
                .border(
                    1.0,
                    if active {
                        colors::border_strong()
                    } else {
                        colors::border()
                    },
                )
                .on_press(|s: &mut LauncherState| {
                    s.active_popover = if s.active_popover == ActivePopover::Account {
                        ActivePopover::None
                    } else {
                        ActivePopover::Account
                    };
                })
                .child(
                    text(account)
                        .font(font(13.0, 600.0))
                        .color(colors::ink())
                        .max_w(180.0)
                        .truncate(),
                )
                .child(icon_chevron_down(14.0, colors::ink_muted())),
        );
    }

    right = right.child(
        row()
            .key("settings-btn")
            .role("button")
            .label("Settings")
            .hit()
            .cursor(Cursor::Pointer)
            .size(36.0, 36.0)
            .center()
            .radius(999.0)
            .backdrop_blur(14.0)
            .fill(colors::glass())
            .hover_fill(colors::glass_hover())
            .press_fill(colors::glass_press())
            .border(1.0, colors::border())
            .on_press(|s: &mut LauncherState| {
                s.active_popover = ActivePopover::None;
                s.active_modal = ActiveModal::Settings;
            })
            .child(icon_gear(17.0, colors::ink())),
    );

    row()
        .key("topbar")
        .w_full()
        .h(72.0)
        .px(28.0)
        .items_center()
        .justify_between()
        .child(left)
        .child(right)
}

// ---------------------------------------------------------------------------
// Screen 00 · Loading / Bootstrap Error
// ---------------------------------------------------------------------------

fn loading_chrome(state: &LauncherState) -> El {
    let show_account = state.account_display().is_some();
    let show_channel = state.preloaded_track.is_some();
    col()
        .key("launcher-shell")
        .w_full()
        .h_full()
        .justify_between()
        .child(top_bar(state, show_account, show_channel))
        .child(
            row()
                .key("bottom-dock")
                .w_full()
                .px(32.0)
                .pb(30.0)
                .items_end()
                .justify_between()
                .gap(24.0)
                .child(hero_title_block(
                    "Teamfight Tactics",
                    None,
                    colors::ink_muted(),
                ))
                .child(
                    row()
                        .key("idle-actions")
                        .items_center()
                        .gap(10.0)
                        .child(subdued_pill("Checking…")),
                ),
        )
}

fn bootstrap_error_chrome(state: &LauncherState) -> El {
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

// ---------------------------------------------------------------------------
// Screen 01 · Signed Out (Timeless Runeterra art, zero slop, no install path)
// ---------------------------------------------------------------------------

fn signed_out_chrome(state: &LauncherState) -> El {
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

// ---------------------------------------------------------------------------
// Screen 02 · Resuming Session (Silent ssid check)
// ---------------------------------------------------------------------------

fn resuming_chrome(state: &LauncherState) -> El {
    let show_channel = state.preloaded_track.is_some() || state.runtime_config().is_some();
    col()
        .key("launcher-shell")
        .w_full()
        .h_full()
        .justify_between()
        .child(top_bar(state, true, show_channel))
        .child(
            row()
                .key("bottom-dock")
                .w_full()
                .px(32.0)
                .pb(30.0)
                .items_end()
                .justify_between()
                .gap(24.0)
                .child(hero_title_block(
                    "Teamfight Tactics",
                    None,
                    colors::ink_muted(),
                ))
                .child(
                    row()
                        .key("idle-actions")
                        .items_center()
                        .gap(10.0)
                        .child(subdued_pill("Checking…")),
                ),
        )
}

// ---------------------------------------------------------------------------
// Screens 03, 05, 06, 07, 08, 11 · Main Launcher
// ---------------------------------------------------------------------------

fn main_launcher_chrome(state: &LauncherState) -> El {
    let model = state.current_model();
    let running_mins = state.running_minutes();
    let starting = state.is_starting_game();

    let (subtitle, subtitle_color) = main_subtitle(model.as_ref(), running_mins, starting);

    let dock_right = if let Some(mins) = running_mins {
        running_dock(state, mins)
    } else if starting {
        starting_dock()
    } else if let Some(m) = &model {
        let verifying_files = m.operation.phase == OperationPhase::VerifyingInstallation
            && m.operation
                .progress
                .is_some_and(|p| p.stage == ProgressStage::Verify);
        if m.operation.phase.is_active()
            && (m.operation.request != Some(OperationRequest::Inspect) || verifying_files)
        {
            progress_dock(state, m)
        } else {
            idle_dock(state, m)
        }
    } else {
        subdued_pill("Checking…")
    };

    col()
        .key("launcher-shell")
        .w_full()
        .h_full()
        .justify_between()
        .child(top_bar(state, true, true))
        .child(
            row()
                .key("bottom-dock")
                .w_full()
                .px(32.0)
                .pb(30.0)
                .items_end()
                .justify_between()
                .gap(24.0)
                .child(hero_title_block(
                    "Teamfight Tactics",
                    subtitle.as_deref(),
                    subtitle_color,
                ))
                .child(dock_right),
        )
}

fn main_subtitle(
    model: Option<&AppModel>,
    running_minutes: Option<u64>,
    starting: bool,
) -> (Option<String>, Color) {
    if let Some(mins) = running_minutes {
        return (
            Some(format!("Running · {}", format_elapsed_minutes(mins))),
            colors::success_ink(),
        );
    }
    let Some(m) = model else {
        return (None, colors::ink_muted());
    };
    let version = m
        .channel
        .installed_version
        .as_deref()
        .or(m.channel.current_version.as_deref())
        .map(release_version_short);
    // Keep the left side calm while the right dock already displays active progress / Starting TFT / Checking.
    if starting || m.operation.phase.is_active() {
        return (version, colors::ink_muted());
    }
    if m.operation.phase == OperationPhase::Failed
        && let Some(failure) = &m.operation.failure
    {
        return (Some(failure.to_string()), colors::danger());
    }
    match m.channel.state {
        ChannelState::Current => (version, colors::ink_muted()),
        ChannelState::Absent => (Some("Not installed".to_owned()), colors::ink_muted()),
        ChannelState::Outdated => {
            let text = m
                .channel
                .current_version
                .as_deref()
                .map(|v| format!("Update available · {}", release_version_short(v)))
                .unwrap_or_else(|| "Update available".to_owned());
            (Some(text), colors::accent_light())
        }
        ChannelState::Damaged | ChannelState::Interrupted => (
            Some("Installation needs repair".to_owned()),
            colors::danger(),
        ),
        ChannelState::Offline => (Some("Offline".to_owned()), colors::ink_muted()),
        ChannelState::Foreign => (
            Some("Folder managed elsewhere".to_owned()),
            colors::danger(),
        ),
        ChannelState::Checking => (version, colors::ink_muted()),
        ChannelState::Unknown | ChannelState::Installed => (version, colors::ink_muted()),
    }
}

fn idle_dock(state: &LauncherState, model: &AppModel) -> El {
    let mut actions = row().key("idle-actions").items_center().gap(10.0);

    match model.channel.state {
        ChannelState::Current => {
            actions = actions.child(gold_cta_button(
                "primary-cta",
                "Play",
                Some(icon_play(16.0, colors::accent_ink())),
                |s, _| s.request_primary_action(),
            ));
        }
        ChannelState::Absent => {
            actions = actions.child(gold_cta_button(
                "primary-cta",
                "Install",
                Some(icon_download(17.0, colors::accent_ink())),
                |s, _| s.request_primary_action(),
            ));
        }
        ChannelState::Outdated => {
            actions = actions.child(gold_cta_button(
                "primary-cta",
                "Update",
                Some(icon_download(17.0, colors::accent_ink())),
                |s, _| s.request_primary_action(),
            ));
        }
        ChannelState::Damaged => {
            actions = actions.child(gold_cta_button(
                "primary-cta",
                "Repair",
                Some(icon_wrench(16.0, colors::accent_ink())),
                |s, _| s.request_primary_action(),
            ));
        }
        ChannelState::Interrupted => {
            actions = actions.child(gold_cta_button(
                "primary-cta",
                "Resume repair",
                Some(icon_wrench(16.0, colors::accent_ink())),
                |s, _| s.request_primary_action(),
            ));
        }
        ChannelState::Offline => {
            actions = actions.child(glass_cta_button(
                "primary-cta",
                "Retry",
                Some(icon_refresh(16.0, colors::ink())),
                |s, _| s.request_primary_action(),
            ));
        }
        ChannelState::Foreign => {
            actions = actions.child(glass_cta_button(
                "primary-cta",
                "Choose folder",
                Some(icon_folder(16.0, colors::ink())),
                |s, _| s.request_primary_action(),
            ));
        }
        ChannelState::Checking => {
            actions = actions.child(subdued_pill("Checking…"));
        }
        ChannelState::Unknown | ChannelState::Installed => {
            actions = actions.child(glass_cta_button(
                "primary-cta",
                "Check for updates",
                Some(icon_refresh(16.0, colors::ink())),
                |s, _| s.request_primary_action(),
            ));
        }
    }

    // Secondary game options menu button (`≡`)
    if !matches!(
        model.channel.state,
        ChannelState::Absent | ChannelState::Foreign | ChannelState::Checking
    ) {
        let menu_open = state.active_popover == ActivePopover::GameMenu;
        actions = actions.child(
            row()
                .key("game-menu-btn")
                .role("button")
                .label("Game options")
                .hit()
                .cursor(Cursor::Pointer)
                .size(50.0, 50.0)
                .center()
                .radius(999.0)
                .backdrop_blur(16.0)
                .fill(if menu_open {
                    colors::glass_hover()
                } else {
                    colors::glass()
                })
                .hover_fill(colors::glass_hover())
                .press_fill(colors::glass_press())
                .border(
                    1.0,
                    if menu_open {
                        colors::border_strong()
                    } else {
                        colors::border()
                    },
                )
                .shadow(6.0, 18.0, colors::shadow_dark())
                .on_press(|s: &mut LauncherState| {
                    s.active_popover = if s.active_popover == ActivePopover::GameMenu {
                        ActivePopover::None
                    } else {
                        ActivePopover::GameMenu
                    };
                })
                .child(icon_menu(18.0, colors::ink())),
        );
    }

    actions
}

fn progress_dock(state: &LauncherState, model: &AppModel) -> El {
    const NORMALIZED_PROGRESS_SCALE: u64 = 1_000_000;

    let progress = model.operation.progress;
    let stage = activity_label(model.operation.phase, progress.map(|p| p.stage));
    let fraction = progress.and_then(|p| {
        p.total
            .filter(|&t| t > 0)
            .map(|t| (p.completed as f32 / t as f32).clamp(0.0, 1.0))
    });
    let pct_text = fraction
        .map(|f| format!("{:.0}%", f * 100.0))
        .unwrap_or_else(|| "…".to_owned());

    let channel_context = || {
        let track = track_badge_label(model.track);
        match model
            .channel
            .current_version
            .as_deref()
            .or(model.channel.installed_version.as_deref())
            .map(release_version_short)
        {
            Some(ver) => format!("{track} · {ver}"),
            None => track,
        }
    };

    let (summary_text, details_progress) = match progress {
        Some(p) if p.total == Some(NORMALIZED_PROGRESS_SCALE) => {
            (channel_context(), pct_text.clone())
        }
        Some(p) if p.stage == ProgressStage::Download => {
            let formatted = match p.total {
                Some(total) => format!(
                    "{} / {}",
                    format_bytes_short(p.completed),
                    format_bytes_short(total)
                ),
                None => format_bytes_short(p.completed),
            };
            (formatted.clone(), formatted)
        }
        Some(p) => {
            let formatted = match p.total {
                Some(total) => format!("{} / {}", p.completed, total),
                None => pct_text.clone(),
            };
            (formatted.clone(), formatted)
        }
        None => (
            phase_label(model.operation.phase).to_owned(),
            pct_text.clone(),
        ),
    };

    let mut stack = col().key("progress-stack").items_end().gap(10.0);

    if state.details_expanded {
        let release = model
            .channel
            .current_version
            .as_deref()
            .map(release_version_short)
            .unwrap_or_else(|| "Latest".to_owned());
        stack = stack.child(
            col()
                .key("progress-details-card")
                .w(320.0)
                .padding(14.0)
                .gap(8.0)
                .radius(14.0)
                .backdrop_blur(18.0)
                .fill(colors::glass_strong())
                .border(1.0, colors::border())
                .shadow(10.0, 28.0, colors::shadow_dark())
                .child(detail_kv("Stage", stage))
                .child(detail_kv("Progress", &details_progress))
                .child(detail_kv("Channel", &track_badge_label(model.track)))
                .child(detail_kv("Release", &release)),
        );
    }

    let bar_fill_frac = fraction.unwrap_or(0.32);

    let dock_card = col()
        .key("progress-dock")
        .w(320.0)
        .px(18.0)
        .pt(14.0)
        .pb(10.0)
        .gap(10.0)
        .radius(16.0)
        .backdrop_blur(18.0)
        .fill(colors::glass_strong())
        .border(1.0, colors::border())
        .shadow(10.0, 28.0, colors::shadow_dark())
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .child(text(stage).font(font(13.5, 600.0)).color(colors::ink()))
                .child(
                    text(pct_text)
                        .font(font_tnum(13.0, 600.0))
                        .color(colors::accent_light()),
                ),
        )
        // Progress track + champagne gold fill
        .child(
            el().key("progress-track")
                .w_full()
                .h(6.0)
                .radius(999.0)
                .fill(colors::surface_subtle_hover())
                .clip_rounded(999.0)
                .child(
                    el().key("progress-fill")
                        .w_frac(bar_fill_frac)
                        .h_full()
                        .radius(999.0)
                        .gradient(colors::accent_light(), colors::accent()),
                ),
        )
        .child(
            row()
                .w_full()
                .mt(-2.0)
                .items_center()
                .justify_between()
                .child(
                    text(summary_text)
                        .font(font_tnum(12.0, 500.0))
                        .color(colors::ink_muted()),
                )
                .child(
                    row()
                        .items_center()
                        .gap(4.0)
                        .mr(-8.0)
                        .child(
                            row()
                                .key("toggle-details")
                                .role("button")
                                .label(if state.details_expanded {
                                    "Hide details"
                                } else {
                                    "Details"
                                })
                                .hit()
                                .cursor(Cursor::Pointer)
                                .h(24.0)
                                .px(8.0)
                                .center()
                                .radius(6.0)
                                .hover_group()
                                .hover_fill(colors::surface_ghost_hover())
                                .press_fill(colors::surface_ghost_press())
                                .press_color(colors::ink())
                                .on_press(|s: &mut LauncherState| {
                                    s.details_expanded = !s.details_expanded;
                                })
                                .child(
                                    text(if state.details_expanded {
                                        "Hide details"
                                    } else {
                                        "Details"
                                    })
                                    .font(font(12.0, 600.0))
                                    .color(colors::ink_muted())
                                    .group_color(colors::ink()),
                                ),
                        )
                        .child(
                            row()
                                .key("cancel-op")
                                .role("button")
                                .label("Cancel")
                                .hit()
                                .cursor(Cursor::Pointer)
                                .h(24.0)
                                .px(8.0)
                                .center()
                                .radius(6.0)
                                .hover_group()
                                .hover_fill(colors::danger_surface())
                                .press_fill(colors::danger_surface_hover())
                                .press_color(colors::danger_hover())
                                .on_press_tx(|s: &mut LauncherState, tx: &mut Tx| {
                                    s.cancel_active_operation(tx);
                                })
                                .child(
                                    text("Cancel")
                                        .font(font(12.0, 600.0))
                                        .color(colors::danger())
                                        .group_color(colors::danger_hover()),
                                ),
                        ),
                ),
        );

    stack.child(dock_card)
}

fn starting_dock() -> El {
    row()
        .key("starting-dock")
        .items_center()
        .gap(10.0)
        .child(
            col()
                .min_w(196.0)
                .h(50.0)
                .px(22.0)
                .center()
                .gap(6.0)
                .radius(999.0)
                .backdrop_blur(16.0)
                .fill(colors::glass_strong())
                .border(1.0, colors::border())
                .shadow(6.0, 20.0, colors::shadow_dark())
                .child(
                    text("Starting TFT…")
                        .font(font(14.0, 600.0))
                        .color(colors::ink()),
                )
                .child(
                    el().w(120.0)
                        .h(3.0)
                        .radius(999.0)
                        .fill(colors::surface_subtle_hover())
                        .clip_rounded(999.0)
                        .child(
                            el().w_frac(0.45)
                                .h_full()
                                .radius(999.0)
                                .gradient(colors::accent_light(), colors::accent())
                                .looping(LoopSpec::slide(1.4, [-0.5, 0.0], [1.6, 0.0])),
                        ),
                ),
        )
        .child(glass_pill_button("cancel-launch", "Cancel", |s, tx| {
            s.cancel_active_operation(tx);
        }))
}

fn running_dock(state: &LauncherState, _minutes: u64) -> El {
    let stopping = state.is_stopping_game();
    row()
        .key("running-dock")
        .items_center()
        .gap(10.0)
        .child(
            row()
                .key("running-status-pill")
                .h(50.0)
                .px(22.0)
                .center()
                .radius(999.0)
                .backdrop_blur(16.0)
                .fill(colors::success_surface())
                .border(1.0, colors::success_border())
                .child(
                    text(if stopping { "Stopping…" } else { "Running" })
                        .font(font(14.5, 650.0))
                        .color(colors::success_ink()),
                ),
        )
        .child(
            row()
                .key("stop-game-btn")
                .role("button")
                .label("Stop")
                .hit()
                .cursor(Cursor::Pointer)
                .h(50.0)
                .px(22.0)
                .gap(8.0)
                .center()
                .radius(999.0)
                .backdrop_blur(16.0)
                .fill(colors::danger_surface())
                .hover_fill(colors::danger_surface_hover())
                .border(1.0, colors::danger_border())
                .press_scale(0.98)
                .on_press_tx(|s: &mut LauncherState, tx: &mut Tx| {
                    s.request_stop_game(tx);
                })
                .child(icon_stop(14.0, colors::danger()))
                .child(text("Stop").font(font(14.5, 650.0)).color(colors::danger())),
        )
}

// ---------------------------------------------------------------------------
// Popovers (Account & Game Menu)
// ---------------------------------------------------------------------------

fn account_popover(state: &LauncherState) -> El {
    let account = state
        .account_display()
        .unwrap_or_else(|| "Riot Account".to_owned());
    let channel = track_badge_label(state.current_track());

    col()
        .key("account-popover")
        .pin(None, Some(64.0), Some(72.0), None)
        .w(244.0)
        .py(8.0)
        .radius(14.0)
        .backdrop_blur(22.0)
        .fill(colors::glass_strong())
        .border(1.0, colors::border_strong())
        .shadow(14.0, 36.0, colors::shadow_dark())
        .child(
            col()
                .px(14.0)
                .py(8.0)
                .gap(2.0)
                .child(
                    text(account)
                        .font(font(13.5, 650.0))
                        .color(colors::ink())
                        .truncate(),
                )
                .child(
                    text(channel)
                        .font(font(12.0, 500.0))
                        .color(colors::ink_muted()),
                ),
        )
        .child(popover_divider())
        .child(popover_item(
            "menu-switch-account",
            "Switch account",
            colors::ink(),
            |s, _| s.start_sign_in(),
        ))
        .child(popover_item(
            "menu-clear-signin",
            "Clear sign-in data",
            colors::danger(),
            |s, _| s.request_clear_sign_in_data(),
        ))
}

fn game_menu_popover(state: &LauncherState) -> El {
    let disabled = state.running_game.is_some();
    col()
        .key("game-menu-popover")
        .pin(None, None, Some(32.0), Some(90.0))
        .w(224.0)
        .py(8.0)
        .radius(14.0)
        .backdrop_blur(22.0)
        .fill(colors::glass_strong())
        .border(1.0, colors::border_strong())
        .shadow(14.0, 36.0, colors::shadow_dark())
        .child(popover_item(
            "menu-check-updates",
            "Check for updates",
            if disabled {
                colors::ink_subtle()
            } else {
                colors::ink()
            },
            |s, _| s.dispatch_operation(OperationRequest::Inspect),
        ))
        .child(popover_item(
            "menu-verify",
            "Verify installation",
            if disabled {
                colors::ink_subtle()
            } else {
                colors::ink()
            },
            |s, _| s.dispatch_operation(OperationRequest::Verify),
        ))
        .child(popover_item(
            "menu-repair",
            "Repair installation",
            if disabled {
                colors::ink_subtle()
            } else {
                colors::ink()
            },
            |s, _| s.dispatch_operation(OperationRequest::Repair),
        ))
        .child(popover_divider())
        .child(popover_item(
            "menu-open-folder",
            "Open install folder",
            colors::ink(),
            |s, tx| {
                s.active_popover = ActivePopover::None;
                s.open_install_folder(tx);
            },
        ))
        .child(popover_item(
            "menu-open-logs",
            "Open logs",
            colors::ink(),
            |s, tx| {
                s.active_popover = ActivePopover::None;
                s.open_logs_folder(tx);
            },
        ))
}

fn popover_divider() -> El {
    el().w_full().h(1.0).my(6.0).fill(colors::divider())
}

fn popover_item(
    key: &'static str,
    label: &'static str,
    color: Color,
    on_press: impl Fn(&mut LauncherState, &mut Tx) + 'static,
) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .hit()
        .cursor(Cursor::Pointer)
        .w_full()
        .h(36.0)
        .px(14.0)
        .items_center()
        .hover_fill(colors::surface_subtle_hover())
        .on_press_tx(on_press)
        .child(text(label).font(font(13.0, 550.0)).color(color))
}

// ---------------------------------------------------------------------------
// Modals (Install Location Prompt, Settings, Region Mismatch)
// ---------------------------------------------------------------------------

fn modal_wrapper(key: &'static str, card: El) -> El {
    el().key(key)
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(colors::modal_scrim())
        .center()
        .padding(24.0)
        .hit()
        .on_press(|s: &mut LauncherState| {
            s.active_modal = ActiveModal::None;
        })
        .child(card)
}

fn install_location_modal(modal: &InstallLocationModal) -> El {
    let title = match modal.intent {
        InstallIntent::FirstInstall => "Install Teamfight Tactics",
        InstallIntent::ChangeFolder => "Change install folder",
        InstallIntent::RegionSwitch(_) => "Choose folder for account region",
    };
    let confirm_label = match modal.intent {
        InstallIntent::FirstInstall => "Install",
        InstallIntent::ChangeFolder | InstallIntent::RegionSwitch(_) => "Save",
    };
    let avail_text = modal
        .available_bytes
        .map(format_bytes_short)
        .unwrap_or_else(|| "—".to_owned());
    let req_text = format!("~{}", format_bytes_short(ESTIMATED_INSTALL_BYTES));

    let validation_msg = match (&modal.error, &modal.validation) {
        (Some(err), _) => Some((err.clone(), colors::danger())),
        (None, DraftValidation::Checking) => {
            Some(("Checking folder…".to_owned(), colors::ink_muted()))
        }
        (None, DraftValidation::Invalid(failure)) => {
            Some((validation_message(*failure).to_owned(), colors::danger()))
        }
        _ => None,
    };

    let can_confirm = modal.can_confirm();

    let mut body = col()
        .key("install-modal-card")
        .w_full()
        .max_w(520.0)
        .padding(24.0)
        .gap(18.0)
        .radius(18.0)
        .backdrop_blur(24.0)
        .fill(colors::glass_strong())
        .border(1.0, colors::border_strong())
        .shadow(18.0, 48.0, colors::shadow_dark())
        .hit()
        .on_press(|_: &mut LauncherState| {})
        // Header
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .child(text(title).font(font(18.0, 700.0)).color(colors::ink()))
                .child(modal_close_button()),
        )
        // Install folder row
        .child(
            col()
                .w_full()
                .gap(8.0)
                .child(
                    text("Install location")
                        .font(font(12.5, 600.0))
                        .color(colors::ink_muted()),
                )
                .child(
                    row()
                        .w_full()
                        .gap(10.0)
                        .items_center()
                        .child(
                            row()
                                .grow(1.0)
                                .min_w(0.0)
                                .h(40.0)
                                .px(14.0)
                                .items_center()
                                .radius(10.0)
                                .fill(colors::surface_subtle())
                                .border(1.0, colors::border())
                                .child(
                                    text(modal.draft_path.display().to_string())
                                        .font(font(13.0, 500.0))
                                        .color(colors::ink())
                                        .truncate_middle(),
                                ),
                        )
                        .child(small_glass_button(
                            "browse-folder",
                            if modal.picking_folder {
                                "Opening…"
                            } else {
                                "Browse"
                            },
                            |s, _| s.pick_install_folder(),
                        )),
                ),
        )
        // Disk space row
        .child(
            row()
                .w_full()
                .px(14.0)
                .py(10.0)
                .radius(10.0)
                .fill(colors::surface_subtle())
                .justify_between()
                .items_center()
                .child(
                    row()
                        .gap(6.0)
                        .child(
                            text("Required")
                                .font(font(12.5, 500.0))
                                .color(colors::ink_muted()),
                        )
                        .child(
                            text(req_text)
                                .font(font_tnum(12.5, 650.0))
                                .color(colors::ink()),
                        ),
                )
                .child(
                    row()
                        .gap(6.0)
                        .child(
                            text("Available")
                                .font(font(12.5, 500.0))
                                .color(colors::ink_muted()),
                        )
                        .child(
                            text(avail_text)
                                .font(font_tnum(12.5, 650.0))
                                .color(colors::ink()),
                        ),
                ),
        );

    if let Some((msg, color)) = validation_msg {
        body = body.child(text(msg).font(font(12.5, 500.0)).color(color).wrap());
    }

    let confirm_btn = if can_confirm {
        row()
            .key("confirm-install-location")
            .role("button")
            .label(confirm_label)
            .hit()
            .cursor(Cursor::Pointer)
            .h(40.0)
            .px(22.0)
            .center()
            .radius(999.0)
            .gradient(colors::accent_light(), colors::accent())
            .hover_brightness(1.06)
            .press_scale(0.98)
            .on_press(|s: &mut LauncherState| s.confirm_install_location())
            .child(
                text(confirm_label)
                    .font(font(13.5, 700.0))
                    .color(colors::accent_ink()),
            )
    } else {
        row()
            .key("confirm-install-location")
            .h(40.0)
            .px(22.0)
            .center()
            .radius(999.0)
            .fill(colors::surface_subtle())
            .child(
                text(if modal.applying {
                    "Saving…"
                } else {
                    confirm_label
                })
                .font(font(13.5, 650.0))
                .color(colors::ink_subtle()),
            )
    };

    body.child(
        row()
            .w_full()
            .justify_end()
            .gap(10.0)
            .child(small_glass_button(
                "cancel-install-location",
                "Cancel",
                |s, _| {
                    s.active_modal = ActiveModal::None;
                },
            ))
            .child(confirm_btn),
    )
}

fn settings_modal(state: &LauncherState) -> El {
    let on_launch = state.on_game_launch();
    let close_act = state.close_action();
    let install_path = state.install_root_display();
    let account = state.account_display();
    let running = state.running_game.is_some();

    let content = col()
        .w_full()
        .gap(20.0)
        // Section 1 · Launcher
        .child(
            col()
                .w_full()
                .gap(12.0)
                .child(section_heading("Launcher"))
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(16.0)
                        .child(
                            text("On game launch")
                                .font(font(13.5, 550.0))
                                .color(colors::ink()),
                        )
                        .child(segmented_pair(
                            "launch-tray",
                            "Minimize to tray",
                            on_launch == OnGameLaunch::MinimizeToTray,
                            |s, _| s.set_on_game_launch(OnGameLaunch::MinimizeToTray),
                            "launch-keep",
                            "Keep open",
                            on_launch == OnGameLaunch::KeepOpen,
                            |s, _| s.set_on_game_launch(OnGameLaunch::KeepOpen),
                        )),
                )
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(16.0)
                        .child(
                            text("Close window")
                                .font(font(13.5, 550.0))
                                .color(colors::ink()),
                        )
                        .child(segmented_pair(
                            "close-tray",
                            "Send to tray",
                            close_act == CloseWindowAction::SendToTray,
                            |s, _| s.set_close_action(CloseWindowAction::SendToTray),
                            "close-quit",
                            "Quit",
                            close_act == CloseWindowAction::Quit,
                            |s, _| s.set_close_action(CloseWindowAction::Quit),
                        )),
                ),
        )
        .child(el().w_full().h(1.0).fill(colors::divider()))
        // Section 2 · Game
        .child(
            col()
                .w_full()
                .gap(12.0)
                .child(section_heading("Game"))
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(12.0)
                        .child(
                            col()
                                .grow(1.0)
                                .min_w(0.0)
                                .gap(3.0)
                                .child(
                                    text("Install folder")
                                        .font(font(13.5, 550.0))
                                        .color(colors::ink()),
                                )
                                .child(
                                    text(install_path)
                                        .font(font(12.0, 500.0))
                                        .color(colors::ink_muted())
                                        .truncate_middle(),
                                ),
                        )
                        .child(
                            row()
                                .gap(8.0)
                                .child(small_glass_button(
                                    "settings-change-dir",
                                    "Change",
                                    |s, _| {
                                        s.open_install_location(InstallIntent::ChangeFolder);
                                    },
                                ))
                                .child(small_glass_button("settings-open-dir", "Open", |s, tx| {
                                    s.open_install_folder(tx);
                                })),
                        ),
                )
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(12.0)
                        .child(
                            text("Installation")
                                .font(font(13.5, 550.0))
                                .color(colors::ink()),
                        )
                        .child(
                            row()
                                .gap(8.0)
                                .child(small_glass_button_enabled(
                                    "settings-verify",
                                    "Verify",
                                    !running,
                                    |s, _| {
                                        s.active_modal = ActiveModal::None;
                                        s.dispatch_operation(OperationRequest::Verify);
                                    },
                                ))
                                .child(small_glass_button_enabled(
                                    "settings-repair",
                                    "Repair",
                                    !running,
                                    |s, _| {
                                        s.active_modal = ActiveModal::None;
                                        s.dispatch_operation(OperationRequest::Repair);
                                    },
                                )),
                        ),
                ),
        )
        .child(el().w_full().h(1.0).fill(colors::divider()))
        // Section 3 · Account
        .child(
            col()
                .w_full()
                .gap(12.0)
                .child(section_heading("Account"))
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(12.0)
                        .child(
                            col()
                                .grow(1.0)
                                .min_w(0.0)
                                .gap(2.0)
                                .child(
                                    text(account.unwrap_or_else(|| "Not signed in".to_owned()))
                                        .font(font(13.5, 600.0))
                                        .color(colors::ink())
                                        .truncate(),
                                )
                                .child(
                                    text(track_badge_label(state.current_track()))
                                        .font(font(12.0, 500.0))
                                        .color(colors::ink_muted()),
                                ),
                        )
                        .child(
                            row()
                                .gap(8.0)
                                .child(small_glass_button(
                                    "settings-switch-acct",
                                    "Switch",
                                    |s, _| {
                                        s.active_modal = ActiveModal::None;
                                        s.start_sign_in();
                                    },
                                ))
                                .child(small_danger_button(
                                    "settings-clear-signin",
                                    "Clear sign-in data",
                                    |s, _| s.request_clear_sign_in_data(),
                                )),
                        ),
                ),
        );

    col()
        .key("settings-card")
        .w_full()
        .max_w(560.0)
        .padding(24.0)
        .gap(18.0)
        .radius(18.0)
        .backdrop_blur(24.0)
        .fill(colors::glass_strong())
        .border(1.0, colors::border_strong())
        .shadow(18.0, 48.0, colors::shadow_dark())
        .hit()
        .on_press(|_: &mut LauncherState| {})
        // Header
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    text("Settings")
                        .font(font(19.0, 700.0))
                        .color(colors::ink()),
                )
                .child(modal_close_button()),
        )
        .child(content)
        // Quiet footer
        .child(
            row()
                .w_full()
                .pt(12.0)
                .border_sides([1.0, 0.0, 0.0, 0.0], colors::divider())
                .justify_between()
                .items_center()
                .child(
                    text(format!("Spatula {}", env!("CARGO_PKG_VERSION")))
                        .font(font(11.5, 500.0))
                        .color(colors::ink_subtle()),
                )
                .child(
                    text(track_badge_label(state.current_track()))
                        .font(font(11.5, 500.0))
                        .color(colors::ink_subtle()),
                ),
        )
}

fn region_mismatch_modal(notice: RegionNotice) -> El {
    col()
        .key("region-mismatch-card")
        .w_full()
        .max_w(460.0)
        .padding(24.0)
        .gap(18.0)
        .radius(18.0)
        .backdrop_blur(24.0)
        .fill(colors::glass_strong())
        .border(1.0, colors::border_strong())
        .shadow(18.0, 48.0, colors::shadow_dark())
        .hit()
        .on_press(|_: &mut LauncherState| {})
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    text("Account region changed")
                        .font(font(18.0, 700.0))
                        .color(colors::ink()),
                )
                .child(modal_close_button()),
        )
        .child(
            col()
                .w_full()
                .padding(14.0)
                .gap(8.0)
                .radius(12.0)
                .fill(colors::surface_subtle())
                .child(detail_kv("Signed-in account", notice.account.id()))
                .child(detail_kv("Installed folder", notice.installed.id())),
        )
        .child(
            row()
                .w_full()
                .justify_end()
                .gap(10.0)
                .child(small_glass_button(
                    "region-switch-acct",
                    "Switch account",
                    |s, _| {
                        s.active_modal = ActiveModal::None;
                        s.start_sign_in();
                    },
                ))
                .child(
                    row()
                        .key("region-choose-folder")
                        .role("button")
                        .label("Choose folder")
                        .hit()
                        .cursor(Cursor::Pointer)
                        .h(38.0)
                        .px(18.0)
                        .center()
                        .radius(999.0)
                        .gradient(colors::accent_light(), colors::accent())
                        .hover_brightness(1.06)
                        .press_scale(0.98)
                        .on_press(move |s: &mut LauncherState| {
                            s.open_install_location(InstallIntent::RegionSwitch(notice.account));
                        })
                        .child(
                            text("Choose folder")
                                .font(font(13.0, 700.0))
                                .color(colors::accent_ink()),
                        ),
                ),
        )
}

// ---------------------------------------------------------------------------
// Shared Primitives
// ---------------------------------------------------------------------------

fn hero_title_block(title: &str, subtitle: Option<&str>, subtitle_color: Color) -> El {
    let mut block = col()
        .key("hero-title-block")
        .grow(1.0)
        .min_w(0.0)
        .gap(6.0)
        .child(
            text(title)
                .font(font(34.0, 750.0))
                .color(colors::ink())
                .text_shadow(0.0, 2.0, 14.0, colors::shadow_dark()),
        );
    if let Some(sub) = subtitle {
        block = block.child(
            text(sub)
                .font(font_tnum(13.5, 550.0))
                .color(subtitle_color)
                .text_shadow(0.0, 1.0, 8.0, colors::shadow_dark())
                .truncate(),
        );
    }
    block
}

fn gold_cta_button(
    key: &'static str,
    label: &'static str,
    icon: Option<El>,
    on_press: impl Fn(&mut LauncherState, &mut Tx) + 'static,
) -> El {
    let mut btn = row()
        .key(key)
        .role("button")
        .label(label)
        .hit()
        .cursor(Cursor::Pointer)
        .min_w(176.0)
        .h(50.0)
        .px(28.0)
        .gap(10.0)
        .center()
        .radius(999.0)
        .gradient(colors::accent_light(), colors::accent())
        .hover_brightness(1.06)
        .press_scale(0.98)
        .shadow(8.0, 26.0, colors::accent_glow())
        .shadow(4.0, 14.0, colors::shadow_dark())
        .on_press_tx(on_press);
    if let Some(ic) = icon {
        btn = btn.child(ic);
    }
    btn.child(
        text(label)
            .font(font(15.0, 700.0))
            .color(colors::accent_ink()),
    )
}

fn glass_cta_button(
    key: &'static str,
    label: &'static str,
    icon: Option<El>,
    on_press: impl Fn(&mut LauncherState, &mut Tx) + 'static,
) -> El {
    let mut btn = row()
        .key(key)
        .role("button")
        .label(label)
        .hit()
        .cursor(Cursor::Pointer)
        .min_w(160.0)
        .h(50.0)
        .px(26.0)
        .gap(10.0)
        .center()
        .radius(999.0)
        .backdrop_blur(16.0)
        .fill(colors::glass_strong())
        .hover_fill(colors::glass_hover())
        .press_fill(colors::glass_press())
        .border(1.0, colors::border_strong())
        .press_scale(0.98)
        .shadow(6.0, 20.0, colors::shadow_dark())
        .on_press_tx(on_press);
    if let Some(ic) = icon {
        btn = btn.child(ic);
    }
    btn.child(text(label).font(font(14.5, 650.0)).color(colors::ink()))
}

fn glass_pill_button(
    key: &'static str,
    label: &'static str,
    on_press: impl Fn(&mut LauncherState, &mut Tx) + 'static,
) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .hit()
        .cursor(Cursor::Pointer)
        .h(50.0)
        .px(22.0)
        .center()
        .radius(999.0)
        .backdrop_blur(16.0)
        .fill(colors::glass_strong())
        .hover_fill(colors::glass_hover())
        .press_fill(colors::glass_press())
        .border(1.0, colors::border())
        .press_scale(0.98)
        .on_press_tx(on_press)
        .child(text(label).font(font(14.0, 600.0)).color(colors::ink()))
}

fn subdued_pill(label: &'static str) -> El {
    row()
        .key("subdued-pill")
        .min_w(160.0)
        .h(50.0)
        .px(24.0)
        .center()
        .radius(999.0)
        .backdrop_blur(16.0)
        .fill(colors::glass())
        .border(1.0, colors::border())
        .child(
            text(label)
                .font(font(14.0, 600.0))
                .color(colors::ink_muted()),
        )
}

fn small_glass_button(
    key: &'static str,
    label: &'static str,
    on_press: impl Fn(&mut LauncherState, &mut Tx) + 'static,
) -> El {
    small_glass_button_enabled(key, label, true, on_press)
}

fn small_glass_button_enabled(
    key: &'static str,
    label: &'static str,
    enabled: bool,
    on_press: impl Fn(&mut LauncherState, &mut Tx) + 'static,
) -> El {
    let base = row()
        .key(key)
        .role("button")
        .label(label)
        .h(36.0)
        .px(14.0)
        .center()
        .radius(10.0)
        .fill(colors::surface_subtle())
        .border(1.0, colors::border())
        .child(text(label).font(font(12.5, 600.0)).color(if enabled {
            colors::ink()
        } else {
            colors::ink_subtle()
        }));
    if enabled {
        base.hit()
            .cursor(Cursor::Pointer)
            .hover_fill(colors::surface_subtle_hover())
            .on_press_tx(on_press)
    } else {
        base
    }
}

fn small_danger_button(
    key: &'static str,
    label: &'static str,
    on_press: impl Fn(&mut LauncherState, &mut Tx) + 'static,
) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .hit()
        .cursor(Cursor::Pointer)
        .h(36.0)
        .px(14.0)
        .center()
        .radius(10.0)
        .fill(colors::danger_surface())
        .hover_fill(colors::danger_surface_hover())
        .border(1.0, colors::danger_border())
        .on_press_tx(on_press)
        .child(text(label).font(font(12.5, 600.0)).color(colors::danger()))
}

#[allow(clippy::too_many_arguments)]
fn segmented_pair(
    left_key: &'static str,
    left_label: &'static str,
    left_active: bool,
    on_left: impl Fn(&mut LauncherState, &mut Tx) + 'static,
    right_key: &'static str,
    right_label: &'static str,
    right_active: bool,
    on_right: impl Fn(&mut LauncherState, &mut Tx) + 'static,
) -> El {
    row()
        .padding(3.0)
        .gap(3.0)
        .radius(10.0)
        .fill(colors::surface_subtle())
        .border(1.0, colors::border())
        .child(segment_item(left_key, left_label, left_active, on_left))
        .child(segment_item(right_key, right_label, right_active, on_right))
}

fn segment_item(
    key: &'static str,
    label: &'static str,
    active: bool,
    on_press: impl Fn(&mut LauncherState, &mut Tx) + 'static,
) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .hit()
        .cursor(Cursor::Pointer)
        .h(30.0)
        .px(12.0)
        .center()
        .radius(7.0)
        .fill(if active {
            colors::accent().alpha(0.18)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(if active {
            colors::accent().alpha(0.24)
        } else {
            colors::surface_subtle_hover()
        })
        .border(
            1.0,
            if active {
                colors::accent().alpha(0.45)
            } else {
                Color::TRANSPARENT
            },
        )
        .on_press_tx(on_press)
        .child(
            text(label)
                .font(font(12.0, if active { 650.0 } else { 550.0 }))
                .color(if active {
                    colors::accent_light()
                } else {
                    colors::ink_muted()
                }),
        )
}

fn modal_close_button() -> El {
    row()
        .key("modal-close")
        .role("button")
        .label("Close")
        .hit()
        .cursor(Cursor::Pointer)
        .size(32.0, 32.0)
        .center()
        .radius(999.0)
        .fill(colors::surface_subtle())
        .hover_fill(colors::surface_subtle_hover())
        .on_press(|s: &mut LauncherState| {
            s.active_modal = ActiveModal::None;
        })
        .child(icon_close(15.0, colors::ink_muted()))
}

fn section_heading(title: &'static str) -> El {
    text(title)
        .font(font(11.5, 700.0))
        .color(colors::ink_subtle())
}

fn detail_kv(label: &str, value: &str) -> El {
    row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(12.0)
        .child(
            text(label)
                .font(font(12.0, 500.0))
                .color(colors::ink_muted()),
        )
        .child(spacer())
        .child(
            text(value)
                .font(font_tnum(12.0, 600.0))
                .color(colors::ink())
                .truncate(),
        )
}

fn validation_message(failure: PreferencesFailure) -> &'static str {
    match failure {
        PreferencesFailure::UnsafePath => "Choose an absolute folder outside Riot Games.",
        PreferencesFailure::NonUnicodePath => "Choose a folder path with valid Unicode characters.",
        PreferencesFailure::Permission => {
            "Spatula does not have permission to write to this folder."
        }
        PreferencesFailure::Io => "Spatula could not access this folder.",
        PreferencesFailure::Malformed
        | PreferencesFailure::UnsupportedSchema(_)
        | PreferencesFailure::Oversized => "Choose a valid folder.",
    }
}

#[cfg(test)]
mod tests {
    use rune::{Env, Key, KeyEvent, Mods, Runtime};

    use super::{on_key, view};
    use crate::app::state::{ActiveModal, ActivePopover, LauncherState, SCENES};
    use crate::app::tray::TrayController;
    use crate::config::{CloseWindowAction, OnGameLaunch};

    fn runtime_for_scene(scene_name: &str, size: (f32, f32)) -> Runtime<LauncherState> {
        let mut state = LauncherState::new(None, TrayController::empty());
        let (_, setup) = SCENES
            .iter()
            .find(|(name, _)| *name == scene_name)
            .expect("scene must exist");
        setup(&mut state);
        let mut rt = Runtime::new(state, view, size, Env::new(true, 1.0));
        rt.on_key = Some(on_key);
        rt.frame(0.0);
        rt
    }

    #[test]
    fn signed_out_screen_has_no_install_folder_widget() {
        let rt = runtime_for_scene("signed-out", (1100.0, 720.0));
        assert!(rt.find("sign-in-btn").is_some());
        assert!(rt.find("install-location-modal").is_none());
        assert!(rt.find("account-pill").is_none());
    }

    #[test]
    fn settings_modal_toggles_tray_preferences_and_dismisses_on_escape() {
        let mut rt = runtime_for_scene("ready", (1100.0, 720.0));
        assert!(rt.find("settings-card").is_none());

        let (sx, sy) = rt.find("settings-btn").expect("settings button");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        rt.frame(0.0);
        assert!(rt.find("settings-card").is_some());

        let (kx, ky) = rt.find("launch-keep").expect("Keep open toggle");
        rt.pointer_down(kx, ky);
        rt.pointer_up(kx, ky);
        rt.frame(0.0);
        assert_eq!(rt.state.on_game_launch(), OnGameLaunch::KeepOpen);

        let (qx, qy) = rt.find("close-quit").expect("Quit toggle");
        rt.pointer_down(qx, qy);
        rt.pointer_up(qx, qy);
        rt.frame(0.0);
        assert_eq!(rt.state.close_action(), CloseWindowAction::Quit);

        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        rt.frame(0.0);
        assert!(matches!(rt.state.active_modal, ActiveModal::None));
    }

    #[test]
    fn install_button_opens_install_location_prompt() {
        let mut rt = runtime_for_scene("install", (1100.0, 720.0));
        let (ix, iy) = rt.find("primary-cta").expect("Install button");
        rt.pointer_down(ix, iy);
        rt.pointer_up(ix, iy);
        rt.frame(0.0);
        assert!(matches!(
            rt.state.active_modal,
            ActiveModal::InstallLocation(_)
        ));
        assert!(rt.find("install-modal-card").is_some());
    }

    #[test]
    fn popovers_and_updating_details_toggle_cleanly() {
        let mut rt = runtime_for_scene("ready", (700.0, 640.0));
        let (ax, ay) = rt.find("account-pill").expect("Account pill");
        rt.pointer_down(ax, ay);
        rt.pointer_up(ax, ay);
        rt.frame(0.0);
        assert_eq!(rt.state.active_popover, ActivePopover::Account);
        assert!(rt.find("account-popover").is_some());

        let mut updating = runtime_for_scene("updating", (700.0, 640.0));
        assert!(updating.state.details_expanded);
        let (dx, dy) = updating.find("toggle-details").expect("Details toggle");
        updating.pointer_down(dx, dy);
        updating.pointer_up(dx, dy);
        updating.frame(0.0);
        assert!(!updating.state.details_expanded);
    }

    #[test]
    fn inspect_verification_upgrades_from_checking_pill_to_determinate_progress_dock() {
        use crate::app::model::AppModel;
        use crate::app::state::SceneScreen;
        use crate::channel::ReleaseTrack;
        use crate::operation::{
            OperationPhase, OperationProgress, OperationRequest, OperationSnapshot, ProgressStage,
        };
        use crate::updater::{HealthReport, InstallationHealth};

        let render = |request: OperationRequest,
                      phase: OperationPhase,
                      progress: Option<OperationProgress>,
                      health: Option<HealthReport>| {
            let mut state = LauncherState::new(None, TrayController::empty());
            let (_, setup) = SCENES
                .iter()
                .find(|(name, _)| *name == "ready")
                .expect("ready scene must exist");
            setup(&mut state);
            let mut snap = OperationSnapshot::idle();
            snap.operation_id = Some(9);
            snap.request = Some(request);
            snap.phase = phase;
            snap.progress = progress;
            snap.health = health;
            snap.current_release_version =
                Some("rls-19.1.0.6072346.Set19.Shipping.live".to_owned());
            let mock = state.scene_mock.as_mut().expect("scene mock");
            mock.screen = SceneScreen::Main;
            mock.starting = false;
            mock.model = AppModel::from_snapshot_for(snap, ReleaseTrack::pbe());
            let mut rt = Runtime::new(state, view, (1100.0, 720.0), Env::new(true, 1.0));
            rt.on_key = Some(on_key);
            rt.frame(0.0);
            rt
        };

        // Fast metadata/cache-hit inspect stays calm on the Checking pill.
        let fast_inspect = render(
            OperationRequest::Inspect,
            OperationPhase::VerifyingInstallation,
            Some(OperationProgress {
                stage: ProgressStage::Inspect,
                completed: 500_000,
                total: Some(1_000_000),
            }),
            None,
        );
        assert!(fast_inspect.find("progress-dock").is_none());
        assert!(fast_inspect.find("idle-actions").is_some());

        // Disk-hashing inspect switches to the determinate progress dock with Cancel.
        let disk_inspect = render(
            OperationRequest::Inspect,
            OperationPhase::VerifyingInstallation,
            Some(OperationProgress {
                stage: ProgressStage::Verify,
                completed: 420_000,
                total: Some(1_000_000),
            }),
            None,
        );
        assert!(disk_inspect.find("progress-dock").is_some());
        assert!(disk_inspect.find("progress-fill").is_some());
        assert!(disk_inspect.find("cancel-op").is_some());
        assert!(disk_inspect.find("toggle-details").is_some());

        // Play (`Run`) on a Current install shows progress-dock if it falls back to disk hashing.
        let current = Some(HealthReport {
            classification: InstallationHealth::Current,
            missing: Vec::new(),
            damaged: Vec::new(),
            obsolete: Vec::new(),
        });
        let disk_run = render(
            OperationRequest::Run,
            OperationPhase::VerifyingInstallation,
            Some(OperationProgress {
                stage: ProgressStage::Verify,
                completed: 740_000,
                total: Some(1_000_000),
            }),
            current,
        );
        assert!(disk_run.find("progress-dock").is_some());
        assert!(disk_run.find("starting-dock").is_none());
    }
}
