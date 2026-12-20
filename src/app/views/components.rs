use crate::app::state::{ActiveModal, ActivePopover, LauncherState, track_badge_label};
use crate::app::theme::{colors, font, font_tnum, icon_chevron_down, icon_gear, icon_spatula};
use rune::{Color, Cursor, El, Tx, col, row, spacer, text};

pub(super) fn top_bar(state: &LauncherState, show_account: bool, show_channel: bool) -> El {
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
                .focusable(true)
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
            .focusable(true)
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

pub(super) fn launcher_shell(
    header: El,
    subtitle: Option<&str>,
    subtitle_color: Color,
    dock_right: El,
) -> El {
    col()
        .key("launcher-shell")
        .w_full()
        .h_full()
        .justify_between()
        .child(header)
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
                    subtitle,
                    subtitle_color,
                ))
                .child(dock_right),
        )
}

pub(super) fn hero_title_block(title: &str, subtitle: Option<&str>, subtitle_color: Color) -> El {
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

pub(super) fn gold_cta_button(
    key: &'static str,
    label: &'static str,
    icon: Option<El>,
    on_press: impl Fn(&mut LauncherState, &mut Tx) + 'static,
) -> El {
    let mut btn = row()
        .key(key)
        .role("button")
        .focusable(true)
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
        .on_press(on_press);
    if let Some(ic) = icon {
        btn = btn.child(ic);
    }
    btn.child(
        text(label)
            .font(font(15.0, 700.0))
            .color(colors::accent_ink()),
    )
}

pub(super) fn glass_cta_button(
    key: &'static str,
    label: &'static str,
    icon: Option<El>,
    on_press: impl Fn(&mut LauncherState, &mut Tx) + 'static,
) -> El {
    let mut btn = row()
        .key(key)
        .role("button")
        .focusable(true)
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
        .on_press(on_press);
    if let Some(ic) = icon {
        btn = btn.child(ic);
    }
    btn.child(text(label).font(font(14.5, 650.0)).color(colors::ink()))
}

pub(super) fn glass_pill_button(
    key: &'static str,
    label: &'static str,
    on_press: impl Fn(&mut LauncherState, &mut Tx) + 'static,
) -> El {
    row()
        .key(key)
        .role("button")
        .focusable(true)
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
        .on_press(on_press)
        .child(text(label).font(font(14.0, 600.0)).color(colors::ink()))
}

pub(super) fn subdued_pill(label: &'static str) -> El {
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

pub(super) fn small_glass_button(
    key: &'static str,
    label: &'static str,
    on_press: impl Fn(&mut LauncherState, &mut Tx) + 'static,
) -> El {
    small_glass_button_enabled(key, label, true, on_press)
}

pub(super) fn small_glass_button_enabled(
    key: &'static str,
    label: &'static str,
    enabled: bool,
    on_press: impl Fn(&mut LauncherState, &mut Tx) + 'static,
) -> El {
    let base = row()
        .key(key)
        .role("button")
        .focusable(enabled)
        .label(label)
        .h(36.0)
        .px(14.0)
        .center()
        .radius(10.0)
        .fill(colors::surface_subtle())
        .border(1.0, colors::border())
        .disabled(!enabled)
        .child(text(label).font(font(12.5, 600.0)).color(if enabled {
            colors::ink()
        } else {
            colors::ink_subtle()
        }));
    if enabled {
        base.hit()
            .cursor(Cursor::Pointer)
            .hover_fill(colors::surface_subtle_hover())
            .on_press(on_press)
    } else {
        base
    }
}

pub(super) fn detail_kv(label: &str, value: &str) -> El {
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
