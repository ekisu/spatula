use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use crate::channel::ReleaseTrack;
use crate::config::RuntimeConfig;
use crate::error::{FailureCode, LauncherError};

pub fn is_managed_game_running(config: &RuntimeConfig, track: ReleaseTrack) -> bool {
    #[cfg(target_os = "linux")]
    {
        let _ = track;
        crate::platform::is_managed_prefix_running(&config.storage.wine_prefix())
    }
    #[cfg(windows)]
    {
        crate::platform::is_managed_install_running(
            &config.storage.channel_install(track.channel()),
        )
    }
}

/// Whether the previous game session fully released the managed runtime: no
/// process remains in it and the client-config proxy dropped the launch lease.
/// Until then a new launch would fail with a process conflict.
pub fn is_managed_game_session_drained(config: &RuntimeConfig, track: ReleaseTrack) -> bool {
    #[cfg(target_os = "linux")]
    {
        let _ = track;
        crate::client::launch_lease_is_free(&config.storage.client_launch_lease())
            && crate::platform::is_managed_prefix_idle(&config.storage.wine_prefix())
    }
    #[cfg(windows)]
    {
        !is_managed_game_running(config, track)
    }
}

pub fn is_managed_game_window_visible(config: &RuntimeConfig, track: ReleaseTrack) -> bool {
    #[cfg(target_os = "linux")]
    {
        let _ = track;
        crate::platform::is_managed_prefix_window_visible(&config.storage.wine_prefix())
    }
    #[cfg(windows)]
    {
        crate::platform::is_managed_install_window_visible(
            &config.storage.channel_install(track.channel()),
        )
    }
}

/// Read-only hint checking whether the current TFT launch has logged its Unreal
/// window/engine-initialized marker in `TFT.log` since `launch_started_at`.
/// Never emits log contents, never gates supervision, and never terminates the game.
pub fn has_game_window_opened_in_log(
    config: &RuntimeConfig,
    launch_started_at: std::time::SystemTime,
) -> bool {
    let log_path = client_log_directory(config).join("TFT.log");
    let Ok(metadata) = std::fs::metadata(&log_path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    // Ignore stale logs from a previous run.
    let threshold = launch_started_at
        .checked_sub(Duration::from_secs(2))
        .unwrap_or(launch_started_at);
    if metadata
        .modified()
        .is_ok_and(|modified| modified < threshold)
    {
        return false;
    }
    const MAX_SCAN_BYTES: u64 = 2 * 1024 * 1024;
    let Ok(file) = std::fs::File::open(&log_path) else {
        return false;
    };
    let mut bytes = Vec::new();
    if file.take(MAX_SCAN_BYTES).read_to_end(&mut bytes).is_err() {
        return false;
    }
    let text = String::from_utf8_lossy(&bytes);
    log_contains_window_open_marker(&text)
}

fn log_contains_window_open_marker(text: &str) -> bool {
    text.contains("LogSlate: Updating window title bar state")
        || text.contains("LogInit: Display: Engine is initialized.")
}

pub fn stop_managed_game(config: &RuntimeConfig, track: ReleaseTrack) -> Result<(), LauncherError> {
    #[cfg(target_os = "linux")]
    {
        let _ = track;
        crate::platform::stop_managed_prefix(&config.storage.wine_prefix())
            .map_err(|_| LauncherError::of(FailureCode::Startup))
    }
    #[cfg(windows)]
    {
        crate::platform::stop_managed_install(&config.storage.channel_install(track.channel()))
            .map_err(|_| LauncherError::of(FailureCode::Startup))
    }
}

pub fn client_log_directory(config: &RuntimeConfig) -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        let users = config.storage.wine_prefix().join("drive_c").join("users");
        if let Ok(entries) = std::fs::read_dir(&users) {
            for entry in entries.flatten() {
                let candidate = entry.path().join("AppData/Local/TFT/Saved/Logs");
                if candidate.is_dir() {
                    return candidate;
                }
            }
        }
        config.storage.client()
    }
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|dir| dir.join("TFT").join("Saved").join("Logs"))
            .filter(|dir| dir.is_dir())
            .unwrap_or_else(|| config.storage.client())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tft_log_window_marker_detects_slate_and_engine_init() {
        assert!(!log_contains_window_open_marker(
            "[0]LogRHI: Using Default RHI: D3D12\n"
        ));
        assert!(log_contains_window_open_marker(
            "[0]LogSlate: Updating window title bar state: overlay mode\n"
        ));
        assert!(log_contains_window_open_marker(
            "[0]LogInit: Display: Engine is initialized. Leaving FEngineLoop::Init()\n"
        ));
    }
}
