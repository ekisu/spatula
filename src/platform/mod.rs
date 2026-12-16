use std::path::{Component, Path, PathBuf};

mod browser;
mod evidence;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

pub use browser::{EmbeddedBrowserBroker, is_embedded_browser_invocation, run_embedded_browser};
#[cfg(target_os = "linux")]
pub use linux::{
    GameScope, NativePlatform, NativeProcess, ScopeUnavailable, is_managed_prefix_idle,
    is_managed_prefix_running, is_managed_prefix_window_visible, managed_prefix_in_use,
    stop_managed_prefix,
};
#[cfg(windows)]
pub use windows::{
    NativePlatform, NativeProcess, is_managed_install_running, is_managed_install_window_visible,
    stop_managed_install,
};

#[cfg(not(any(target_os = "linux", windows)))]
compile_error!("Spatula currently implements startup only for Windows and Linux");

// Nix builds supply an absolute FHS entry point with the same argv as sh.
#[cfg(target_os = "linux")]
pub(crate) fn wine_shell() -> &'static str {
    option_env!("SPATULA_WINE_SHELL").unwrap_or("sh")
}

#[cfg(target_os = "linux")]
pub(crate) fn program_on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|directory| directory.join(program).is_file())
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostPlatform {
    Windows,
    Linux,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LaunchRuntime {
    Native,
    Wine { binary: PathBuf, prefix: PathBuf },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaunchConfiguration {
    runtime: LaunchRuntime,
    evidence_log: PathBuf,
}

impl LaunchConfiguration {
    pub fn windows(evidence_log: impl Into<PathBuf>) -> Self {
        Self {
            runtime: LaunchRuntime::Native,
            evidence_log: evidence_log.into(),
        }
    }

    pub fn linux_wine(
        wine_binary: impl Into<PathBuf>,
        wine_prefix: impl Into<PathBuf>,
        evidence_log: impl Into<PathBuf>,
    ) -> Self {
        Self {
            runtime: LaunchRuntime::Wine {
                binary: wine_binary.into(),
                prefix: wine_prefix.into(),
            },
            evidence_log: evidence_log.into(),
        }
    }

    pub fn validate_for(&self, host: HostPlatform) -> Result<(), ConfigurationError> {
        match (&self.runtime, host) {
            (LaunchRuntime::Native, HostPlatform::Windows)
            | (LaunchRuntime::Wine { .. }, HostPlatform::Linux) => {}
            _ => return Err(ConfigurationError::WrongRuntime),
        }
        validate_absolute(&self.evidence_log)?;
        if let LaunchRuntime::Wine { binary, prefix } = &self.runtime {
            validate_absolute(binary)?;
            validate_absolute(prefix)?;
            if binary == prefix || binary.starts_with(prefix) {
                return Err(ConfigurationError::InvalidPath);
            }
        }
        Ok(())
    }

    pub fn prerequisites(&self, host: HostPlatform) -> PrerequisiteReport {
        let mut missing = Vec::new();
        if self.validate_for(host).is_err() {
            missing.push(Prerequisite::ValidLaunchConfiguration);
            return PrerequisiteReport { missing };
        }
        if let LaunchRuntime::Wine { binary, prefix } = &self.runtime {
            if !binary.is_file() {
                missing.push(Prerequisite::WineBinary);
            }
            if !prefix.is_dir() {
                missing.push(Prerequisite::WinePrefix);
            }
        }
        PrerequisiteReport { missing }
    }

    fn evidence_log(&self) -> &Path {
        &self.evidence_log
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfigurationError {
    WrongRuntime,
    InvalidPath,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Prerequisite {
    ValidLaunchConfiguration,
    WineBinary,
    WinePrefix,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PrerequisiteReport {
    pub missing: Vec<Prerequisite>,
}

impl PrerequisiteReport {
    pub fn is_ready(&self) -> bool {
        self.missing.is_empty()
    }
}

fn validate_absolute(path: &Path) -> Result<(), ConfigurationError> {
    if !path.is_absolute()
        || path.parent().is_none()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return Err(ConfigurationError::InvalidPath);
    }
    Ok(())
}

fn validate_start_paths(executable: &Path, working_directory: &Path) -> Result<(), ()> {
    validate_absolute(executable).map_err(|_| ())?;
    validate_absolute(working_directory).map_err(|_| ())?;
    if executable != working_directory.join("TFTClient.exe")
        || !executable.is_file()
        || !working_directory.is_dir()
    {
        return Err(());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configurations_are_explicitly_platform_specific() {
        let native = LaunchConfiguration::windows("/tmp/TFT.log");
        assert_eq!(
            native.validate_for(HostPlatform::Linux),
            Err(ConfigurationError::WrongRuntime)
        );

        let wine = LaunchConfiguration::linux_wine(
            "/opt/wine/bin/wine",
            "/home/user/.local/share/spatula/prefix",
            "/home/user/.local/share/spatula/prefix/drive_c/users/user/AppData/Local/TFT/Saved/Logs/TFT.log",
        );
        assert_eq!(
            wine.validate_for(HostPlatform::Windows),
            Err(ConfigurationError::WrongRuntime)
        );
        assert_eq!(wine.validate_for(HostPlatform::Linux), Ok(()));
    }

    #[test]
    fn paths_must_be_absolute_and_lexically_normal() {
        let relative =
            LaunchConfiguration::linux_wine("wine", "/home/user/prefix", "/home/user/TFT.log");
        assert_eq!(
            relative.validate_for(HostPlatform::Linux),
            Err(ConfigurationError::InvalidPath)
        );

        let traversing = LaunchConfiguration::linux_wine(
            "/opt/wine/bin/wine",
            "/home/user/../other/prefix",
            "/home/user/TFT.log",
        );
        assert_eq!(
            traversing.validate_for(HostPlatform::Linux),
            Err(ConfigurationError::InvalidPath)
        );
    }
}
