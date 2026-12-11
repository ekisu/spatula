use crate::app::state::{ActivePopover, LauncherState, track_badge_label};
use crate::app::theme::{colors, font};
use crate::operation::OperationRequest;
use rune::{Color, Cursor, El, Tx, col, el, row, text};

pub(super) fn account_popover(state: &LauncherState) -> El {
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

pub(super) fn game_menu_popover(state: &LauncherState) -> El {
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
