use super::components::{
    glass_cta_button, glass_pill_button, gold_cta_button, launcher_shell, subdued_pill, top_bar,
};
use super::progress::progress_dock;
use crate::app::model::{AppModel, ChannelState};
use crate::app::state::{
    ActivePopover, LauncherState, format_elapsed_minutes, release_version_short,
};
use crate::app::theme::{
    colors, font, icon_download, icon_folder, icon_menu, icon_play, icon_refresh, icon_stop,
    icon_wrench,
};
use crate::operation::{OperationPhase, OperationRequest, ProgressStage};
use rune::{Color, Cursor, Easing, El, LoopSpec, Tx, col, el, row, text};
use std::f32::consts::PI;

pub(super) fn main_launcher_chrome(state: &LauncherState) -> El {
    let model = state.current_model();
    let running_mins = state.running_minutes();
    let starting = state.is_starting_game();

    let (subtitle, subtitle_color) = main_subtitle(model.as_ref(), running_mins, starting);

    let dock_right = if running_mins.is_some() {
        running_dock(state)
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
    launcher_shell(
        top_bar(state, true, true),
        subtitle.as_deref(),
        subtitle_color,
        dock_right,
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

    let label = model.channel.action_label();
    let on_press = |s: &mut LauncherState, _: &mut Tx| s.request_primary_action();
    let gold = |icon| gold_cta_button("primary-cta", label, Some(icon), on_press);
    let glass = |icon| glass_cta_button("primary-cta", label, Some(icon), on_press);
    actions = actions.child(match model.channel.state {
        ChannelState::Current => gold(icon_play(16.0, colors::accent_ink())),
        ChannelState::Absent | ChannelState::Outdated => {
            gold(icon_download(17.0, colors::accent_ink()))
        }
        ChannelState::Damaged | ChannelState::Interrupted => {
            gold(icon_wrench(16.0, colors::accent_ink()))
        }
        ChannelState::Offline | ChannelState::Unknown | ChannelState::Installed => {
            glass(icon_refresh(16.0, colors::ink()))
        }
        ChannelState::Foreign => glass(icon_folder(16.0, colors::ink())),
        ChannelState::Checking => subdued_pill(label),
    });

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
                .focusable(true)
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
                    el().key("starting-track")
                        .w(120.0)
                        .h(3.0)
                        .radius(999.0)
                        .fill(colors::surface_subtle_hover())
                        .clip_rounded(999.0)
                        .child(
                            el().w_frac(0.40)
                                .h_full()
                                .radius(999.0)
                                .linear_gradient(
                                    PI / 2.0,
                                    [
                                        (0.0, Color::TRANSPARENT),
                                        (0.5, colors::accent_light()),
                                        (1.0, Color::TRANSPARENT),
                                    ],
                                )
                                // Offsets are relative to the segment, so both
                                // ends of the sweep sit fully outside the track.
                                .looping(
                                    LoopSpec::slide(1.6, [-1.0, 0.0], [2.5, 0.0])
                                        .easing(Easing::LINEAR),
                                ),
                        ),
                ),
        )
        .child(glass_pill_button("cancel-launch", "Cancel", |s, tx| {
            s.cancel_active_operation(tx);
        }))
}

fn running_dock(state: &LauncherState) -> El {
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
                .focusable(true)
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
                .on_press(|s: &mut LauncherState, tx: &mut Tx| {
                    s.request_stop_game(tx);
                })
                .child(icon_stop(14.0, colors::danger()))
                .child(text("Stop").font(font(14.5, 650.0)).color(colors::danger())),
        )
}
