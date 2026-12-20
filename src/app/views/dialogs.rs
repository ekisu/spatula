use super::components::{detail_kv, small_glass_button};
use crate::app::state::{ActiveModal, InstallIntent, LauncherState, RegionNotice};
use crate::app::theme::{colors, font, icon_close};
use rune::{Cursor, El, col, el, row, text};

/// Dims the launcher behind a modal. The modal itself owns outside-dismissal so
/// the backdrop stays visual-only and never becomes an accessible control.
pub(super) fn modal_scrim(key: &'static str) -> El {
    el().key(key)
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(colors::modal_scrim())
        .cursor(Cursor::Default)
}

/// Centers the modal card. The layer stays mounted (and never hit-tests), so the
/// card is the element that fades in and out: a `backdrop_blur` inside a fading
/// ancestor only sees that ancestor's layer, which made the card's frosted glass
/// vanish for the whole exit fade.
pub(super) fn modal_layer(card: Option<El>) -> El {
    let layer = el()
        .key("modal-layer")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .padding(24.0);
    match card {
        Some(card) => layer.child(card),
        None => layer,
    }
}

pub(super) fn modal_card(
    key: &'static str,
    width: f32,
    title: &'static str,
    title_size: f32,
) -> El {
    col()
        .key(key)
        .role("dialog")
        .label(title)
        .w_full()
        .max_w(width)
        .padding(24.0)
        .gap(18.0)
        .radius(18.0)
        .backdrop_blur(24.0)
        .fill(colors::modal_surface())
        .border(1.0, colors::border_strong())
        .shadow(18.0, 48.0, colors::shadow_dark())
        .cursor(Cursor::Default)
        // Rune makes the whole launcher behind the dialog inert to pointer,
        // hover, keyboard and assistive technology, traps Tab inside the card,
        // and dismisses it on Escape or an outside press. Whole-window modality
        // (rather than `modal_scope`) also reports the ARIA `modal` state.
        .modal(true, |s: &mut LauncherState| {
            s.active_modal = ActiveModal::None;
        })
        // Header
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    text(title)
                        .font(font(title_size, 700.0))
                        .color(colors::ink()),
                )
                .child(modal_close_button()),
        )
}

fn modal_close_button() -> El {
    row()
        .key("modal-close")
        .role("button")
        .focusable(true)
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

pub(super) fn region_mismatch_modal(notice: RegionNotice) -> El {
    modal_card(
        "region-mismatch-card",
        460.0,
        "Account region changed",
        18.0,
    )
    .role("alertdialog")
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
                    s.start_account_choice();
                },
            ))
            .child(
                row()
                    .key("region-choose-folder")
                    .role("button")
                    .focusable(true)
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
