#[cfg(target_os = "linux")]
mod config_proxy;
mod settings;
mod supervisor;

#[cfg(target_os = "linux")]
pub use config_proxy::run_client_config_proxy_if_invoked;
#[cfg(target_os = "linux")]
pub(crate) use config_proxy::{ClientConfigProxy, ProxyError, launch_lease_is_free};
pub(crate) use settings::CLIENT_CONFIG_URL;
pub(crate) use settings::KeyPairPolicy;
pub use settings::{
    ClientSettingsPaths, LaunchArguments, RiotGamesApiSettings, SUPPORTED_LIVE_LOCALES,
    SUPPORTED_PBE_LOCALES, SettingsError,
};
pub use supervisor::{
    BootstrapState, CleanupStatus, ClientError, ClientFailure, PlatformError, StartupPlatform,
    start_and_supervise,
};
