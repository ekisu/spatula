use super::components::{small_glass_button, small_glass_button_enabled};
use super::dialogs::modal_card;
use crate::app::state::{ActiveModal, InstallIntent, LauncherState, track_badge_label};
use crate::app::theme::{colors, font};
use crate::config::{CloseWindowAction, OnGameLaunch};
use crate::operation::OperationRequest;
use rune::{Color, Cursor, El, Tx, col, el, row, text};

pub(super) fn settings_modal(state: &LauncherState) -> El {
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
                .child(setting_choice(
                    "On game launch",
                    segment_item(
                        "launch-tray",
                        "Minimize to tray",
                        on_launch == OnGameLaunch::MinimizeToTray,
                        |s, _| s.set_on_game_launch(OnGameLaunch::MinimizeToTray),
                    ),
                    segment_item(
                        "launch-keep",
                        "Keep open",
                        on_launch == OnGameLaunch::KeepOpen,
                        |s, _| s.set_on_game_launch(OnGameLaunch::KeepOpen),
                    ),
                ))
                .child(setting_choice(
                    "Close window",
                    segment_item(
                        "close-tray",
                        "Send to tray",
                        close_act == CloseWindowAction::SendToTray,
                        |s, _| s.set_close_action(CloseWindowAction::SendToTray),
                    ),
                    segment_item(
                        "close-quit",
                        "Quit",
                        close_act == CloseWindowAction::Quit,
                        |s, _| s.set_close_action(CloseWindowAction::Quit),
                    ),
                )),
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
                                        s.start_switch_account();
                                    },
                                ))
                                .child(small_danger_button(
                                    "settings-logout",
                                    "Log out",
                                    |s, _| s.request_logout(),
                                )),
                        ),
                ),
        );

    modal_card("settings-card", 560.0, "Settings", 19.0)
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

fn small_danger_button(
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
        .h(36.0)
        .px(14.0)
        .center()
        .radius(10.0)
        .fill(colors::danger_surface())
        .hover_fill(colors::danger_surface_hover())
        .border(1.0, colors::danger_border())
        .on_press(on_press)
        .child(text(label).font(font(12.5, 600.0)).color(colors::danger()))
}

fn setting_choice(title: &'static str, left: El, right: El) -> El {
    row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(16.0)
        .child(text(title).font(font(13.5, 550.0)).color(colors::ink()))
        .child(
            row()
                .padding(3.0)
                .gap(3.0)
                .radius(10.0)
                .fill(colors::surface_subtle())
                .border(1.0, colors::border())
                .child(left)
                .child(right),
        )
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
        .focusable(true)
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
        .on_press(on_press)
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

fn section_heading(title: &'static str) -> El {
    text(title)
        .font(font(11.5, 700.0))
        .color(colors::ink_subtle())
}
