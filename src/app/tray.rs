use std::sync::{Arc, Mutex};

use rune::{AppHandle, Tray, TrayEvent, TrayItem, TraySpec};

use super::state::LauncherState;
use super::theme::spatula_tray_icon;

#[derive(Clone)]
pub struct TrayController {
    tray: Arc<Mutex<Option<Tray>>>,
    last_running: Arc<Mutex<bool>>,
}

impl TrayController {
    pub fn empty() -> Self {
        Self {
            tray: Arc::new(Mutex::new(None)),
            last_running: Arc::new(Mutex::new(false)),
        }
    }

    pub fn install(&self, handle: AppHandle<LauncherState>) {
        if rune::is_headless() {
            return;
        }
        let spec = TraySpec::new("dev.spatula.launcher", "Spatula", spatula_tray_icon(false))
            .tooltip("Spatula — Teamfight Tactics")
            .menu(build_tray_menu(false));
        match Tray::new(spec, move |event| match event {
            TrayEvent::Activate { token } => {
                if let Some(token) = token {
                    handle.activate(token);
                } else {
                    handle.open();
                }
            }
            TrayEvent::Menu(id) => match id.as_str() {
                "open" => handle.open(),
                "stop" => {
                    handle.update(|state, tx| {
                        state.request_stop_game(tx);
                    });
                }
                "quit" => {
                    handle.update(|state, tx| {
                        state.request_quit(tx);
                    });
                }
                _ => {}
            },
            _ => {}
        }) {
            Ok(tray) => {
                *self.tray.lock().unwrap_or_else(|e| e.into_inner()) = Some(tray);
            }
            Err(error) => {
                log::warn!("system tray unavailable: {error}");
            }
        }
    }

    pub fn sync_game_running(&self, running: bool) {
        let mut last = self.last_running.lock().unwrap_or_else(|e| e.into_inner());
        if *last == running {
            return;
        }
        *last = running;
        drop(last);

        if let Ok(guard) = self.tray.lock()
            && let Some(tray) = guard.as_ref()
        {
            let _ = tray.set_icon(spatula_tray_icon(running));
            tray.set_tooltip(if running {
                "Spatula — Teamfight Tactics is running"
            } else {
                "Spatula — Teamfight Tactics"
            });
            tray.set_menu(build_tray_menu(running));
        }
    }

    pub fn shutdown(&self) {
        drop(self.tray.lock().unwrap_or_else(|e| e.into_inner()).take());
    }
}

fn build_tray_menu(running: bool) -> Vec<TrayItem> {
    if running {
        vec![
            TrayItem::Action {
                id: "status".into(),
                label: "TFT is running".into(),
                enabled: false,
            },
            TrayItem::Separator,
            TrayItem::action("open", "Open Spatula"),
            TrayItem::action("stop", "Stop Teamfight Tactics"),
            TrayItem::Separator,
            TrayItem::action("quit", "Quit Spatula"),
        ]
    } else {
        vec![
            TrayItem::action("open", "Open Spatula"),
            TrayItem::Separator,
            TrayItem::action("quit", "Quit Spatula"),
        ]
    }
}
