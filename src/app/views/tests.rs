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

fn find_a11y<'a>(
    node: &'a rune::rune_json::Value,
    key: &str,
) -> Option<&'a rune::rune_json::Value> {
    if node["key"] == key {
        return Some(node);
    }
    node["children"]
        .as_array()?
        .iter()
        .find_map(|child| find_a11y(child, key))
}

fn has_a11y_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node["states"]
        .as_array()
        .is_some_and(|states| states.iter().any(|s| s == state))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|element| element.focused)
        .and_then(|element| element.key)
}

#[test]
fn signed_out_screen_has_no_install_folder_widget() {
    let rt = runtime_for_scene("signed-out", (1100.0, 720.0));
    assert!(rt.find("sign-in-btn").is_some());
    assert!(rt.find("install-location-modal").is_none());
    assert!(rt.find("account-pill").is_none());
}

#[test]
fn modal_keeps_the_arrow_cursor_outside_its_controls() {
    let mut rt = runtime_for_scene("settings", (1100.0, 720.0));
    rt.frame(0.0);
    // Scrim (outside the card) and the card's empty padding dismiss/absorb presses
    // but are not controls.
    rt.pointer_move(40.0, 360.0);
    rt.frame(0.0);
    assert_eq!(rt.cursor(), rune::Cursor::Default, "scrim");
    // The card's center sits between its sections, on no control.
    let (cx, cy) = rt.find("settings-card").expect("settings card");
    rt.pointer_move(cx, cy);
    rt.frame(0.0);
    assert_eq!(rt.cursor(), rune::Cursor::Default, "card body");
    let (kx, ky) = rt.find("launch-keep").expect("Keep open toggle");
    rt.pointer_move(kx, ky);
    rt.frame(0.0);
    assert_eq!(rt.cursor(), rune::Cursor::Pointer, "toggle");
}

#[test]
fn open_popover_keeps_the_arrow_cursor_outside_its_items() {
    let mut rt = runtime_for_scene("ready", (1100.0, 720.0));
    let (mx, my) = rt.find("game-menu-btn").expect("game menu button");
    rt.pointer_down(mx, my);
    rt.pointer_up(mx, my);
    rt.frame(0.0);
    assert!(rt.find("game-menu-popover").is_some());
    rt.pointer_move(40.0, 360.0);
    rt.frame(0.0);
    assert_eq!(rt.cursor(), rune::Cursor::Default, "dismiss backdrop");
    let (ix, iy) = rt.find("menu-verify").expect("menu item");
    rt.pointer_move(ix, iy);
    rt.frame(0.0);
    assert_eq!(rt.cursor(), rune::Cursor::Pointer, "menu item");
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
        snap.current_release_version = Some("rls-19.1.0.6072346.Set19.Shipping.live".to_owned());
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

#[test]
fn account_actions_offer_switch_and_logout_without_clear_sign_in_data() {
    for size in [(1100.0, 720.0), (700.0, 640.0)] {
        let mut popover = runtime_for_scene("popovers", size);
        popover.frame(0.0);
        assert!(popover.find("menu-switch-account").is_some());
        assert!(popover.find("menu-logout").is_some());
        assert!(popover.find("menu-clear-signin").is_none());

        let mut settings = runtime_for_scene("settings", size);
        settings.frame(0.0);
        assert!(settings.find("settings-switch-acct").is_some());
        assert!(settings.find("settings-logout").is_some());
        assert!(settings.find("settings-clear-signin").is_none());
    }
}

#[test]
fn open_modals_trap_focus_and_isolate_background_accessibility() {
    for (scene, card_key, name, role) in [
        ("settings", "settings-card", "Settings", "dialog"),
        (
            "install-prompt",
            "install-modal-card",
            "Install Teamfight Tactics",
            "dialog",
        ),
        (
            "branches",
            "region-mismatch-card",
            "Account region changed",
            "alert-dialog",
        ),
    ] {
        let mut rt = runtime_for_scene(scene, (1100.0, 720.0));
        rt.frame(0.0);
        let tree = rt.accessibility_json();
        let modal = find_a11y(&tree, card_key)
            .unwrap_or_else(|| panic!("{scene}: missing modal {card_key} in a11y tree"));
        assert_eq!(modal["role"], role, "{scene}: modal role");
        assert_eq!(modal["name"], name, "{scene}: modal name");
        assert!(
            has_a11y_state(modal, "modal"),
            "{scene}: modal must report the modal state"
        );
        for background in [
            "settings-btn",
            "game-menu-btn",
            "account-pill",
            "primary-cta",
        ] {
            assert!(
                find_a11y(&tree, background).is_none(),
                "{scene}: background element {background} leaked into the a11y tree"
            );
        }

        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..16 {
            let focus =
                focused_key(&rt).unwrap_or_else(|| panic!("{scene}: no focused modal control"));
            assert!(
                ![
                    "settings-btn",
                    "game-menu-btn",
                    "account-pill",
                    "primary-cta"
                ]
                .contains(&focus.as_str()),
                "{scene}: focus escaped to background control {focus}"
            );
            seen.insert(focus);
            rt.key(KeyEvent {
                key: Key::Tab,
                mods: Mods::default(),
            });
            rt.frame(0.0);
        }
        assert!(
            seen.len() >= 2,
            "{scene}: Tab should cycle controls inside the modal, saw {seen:?}"
        );
    }
}

#[test]
fn opening_settings_prunes_background_and_outside_press_only_dismisses() {
    let mut rt = runtime_for_scene("ready", (1100.0, 720.0));
    rt.frame(0.0);
    let before = rt.accessibility_json();
    assert!(find_a11y(&before, "settings-btn").is_some());
    assert!(find_a11y(&before, "primary-cta").is_some());

    let (sx, sy) = rt.find("settings-btn").expect("settings button");
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(0.0);
    assert!(matches!(rt.state.active_modal, ActiveModal::Settings));
    assert!(rt.find("settings-card").is_some());

    let open = rt.accessibility_json();
    assert!(find_a11y(&open, "settings-card").is_some());
    assert!(find_a11y(&open, "settings-btn").is_none());
    assert!(find_a11y(&open, "primary-cta").is_none());

    // Pressing the background settings button while the dialog is open
    // dismisses the dialog instead of activating that button again.
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(0.0);
    assert!(matches!(rt.state.active_modal, ActiveModal::None));
    assert!(rt.find("settings-card").is_none());
}

#[test]
fn focused_modal_controls_activate_from_keyboard() {
    let mut rt = runtime_for_scene("settings", (1100.0, 720.0));
    rt.update(|_, tx| tx.focus("launch-keep", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("launch-keep"));
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert_eq!(rt.state.on_game_launch(), OnGameLaunch::KeepOpen);

    rt.update(|_, tx| tx.focus("close-quit", true));
    rt.frame(0.0);
    rt.key(KeyEvent {
        key: Key::Text(" ".into()),
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert_eq!(rt.state.close_action(), CloseWindowAction::Quit);
}
