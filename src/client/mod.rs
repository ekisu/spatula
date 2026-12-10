#[cfg(any(
    target_os = "linux",
    all(windows, feature = "windows-client-config-proxy")
))]
mod config_proxy;
mod settings;
mod supervisor;

#[cfg(any(
    target_os = "linux",
    all(windows, feature = "windows-client-config-proxy")
))]
pub(crate) use config_proxy::launch_lease_is_free;
pub use config_proxy::run_client_config_proxy_if_invoked;
#[cfg(any(
    target_os = "linux",
    all(windows, feature = "windows-client-config-proxy")
))]
pub(crate) use config_proxy::{ClientConfigProxy, ProxyError};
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
