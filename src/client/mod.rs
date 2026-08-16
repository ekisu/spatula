mod settings;
mod supervisor;

pub use settings::{
    ClientSettingsPaths, LaunchArguments, RiotGamesApiSettings, SUPPORTED_PBE_LOCALES,
    SettingsError,
};
pub use supervisor::{
    BootstrapState, CleanupStatus, ClientError, ClientFailure, PlatformError, StartupPlatform,
    start_and_supervise,
};
