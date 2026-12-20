use super::components::detail_kv;
use crate::app::model::AppModel;
use crate::app::state::{
    LauncherState, activity_label, format_bytes_short, phase_label, release_version_short,
    track_badge_label,
};
use crate::app::theme::{colors, font, font_tnum};
use crate::operation::ProgressStage;
use rune::{Cursor, El, Tx, col, el, row, text};

pub(super) fn progress_dock(state: &LauncherState, model: &AppModel) -> El {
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
                                .focusable(true)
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
                                .focusable(true)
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
                                .on_press(|s: &mut LauncherState, tx: &mut Tx| {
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
