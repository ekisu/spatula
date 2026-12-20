use super::components::small_glass_button;
use super::dialogs::modal_card;
use crate::app::state::{
    ActiveModal, DraftValidation, ESTIMATED_INSTALL_BYTES, InstallIntent, InstallLocationModal,
    LauncherState, format_bytes_short,
};
use crate::app::theme::{colors, font, font_tnum};
use crate::config::PreferencesFailure;
use rune::{Cursor, El, col, row, text};

pub(super) fn install_location_modal(modal: &InstallLocationModal) -> El {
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

    let mut body = modal_card("install-modal-card", 520.0, title, 18.0)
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
            .focusable(true)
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
