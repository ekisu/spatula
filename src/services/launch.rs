use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use super::UreqSource;
use crate::auth::AuthorizationKey;
use crate::channel::ReleaseTrack;
#[cfg(target_os = "linux")]
use crate::client::{ClientConfigProxy, ProxyError};
use crate::client::{
    ClientError, ClientFailure, ClientSettingsPaths, KeyPairPolicy, RiotGamesApiSettings,
    start_and_supervise,
};
use crate::config::{RuntimeConfig, StorageLayout};
use crate::error::LauncherError;
use crate::operation::{
    CancellationToken, ClientReadiness, OperationAuthorization, OperationProgress,
};
use crate::platform::{LaunchConfiguration, NativePlatform};
use crate::runtime::RuntimeManager;
use crate::updater::HealthReport;

pub struct NativeClientAdapter {
    storage: StorageLayout,
    runtime: RuntimeManager,
    source: Arc<UreqSource>,
    evidence_log: PathBuf,
    settings_paths: ClientSettingsPaths,
    locale: String,
    keypair_policy: KeyPairPolicy,
    track: ReleaseTrack,
    managed_root: PathBuf,
    timeout: Duration,
    poll_interval: Duration,
}

impl NativeClientAdapter {
    pub fn new(config: &RuntimeConfig, source: Arc<UreqSource>) -> Self {
        Self::for_track(config, source, ReleaseTrack::pbe())
    }

    pub fn for_track(config: &RuntimeConfig, source: Arc<UreqSource>, track: ReleaseTrack) -> Self {
        let storage = config.storage.clone();
        Self {
            runtime: RuntimeManager::new(storage.clone()),
            source,
            evidence_log: config
                .capabilities
                .launch_evidence()
                .map(PathBuf::from)
                .unwrap_or_else(|| storage.client().join("TFT.log")),
            settings_paths: ClientSettingsPaths {
                persistence: storage.client_persistence(),
                integration: storage.client_integration(),
                sessions: storage.client_sessions(),
            },
            locale: config.preferences.locale().to_owned(),
            keypair_policy: KeyPairPolicy::for_current_platform(),
            managed_root: storage.channel_install(track.channel()),
            track,
            storage,
            timeout: Duration::from_secs(120),
            poll_interval: Duration::from_millis(250),
        }
    }

    fn launch_with_platform(
        &self,
        platform: &mut NativePlatform,
        client_config_url: &str,
        authorization: OperationAuthorization,
        health: &HealthReport,
        cancellation: &CancellationToken,
        supervising: &mut dyn FnMut(OperationProgress),
    ) -> Result<(), ClientError> {
        let key = authorization
            .downcast::<AuthorizationKey>()
            .map_err(|_| ClientError::before_start(ClientFailure::ProcessStart))?;
        let parent_session_id = fresh_session_id()
            .map_err(|_| ClientError::before_start(ClientFailure::ProcessStart))?;
        let settings = RiotGamesApiSettings::build_with_policy(
            key.expose_secret(),
            &self.locale,
            &parent_session_id,
            &self.settings_paths,
            self.keypair_policy,
            client_config_url,
            self.track,
        )
        .map_err(|_| ClientError::before_start(ClientFailure::ProcessStart))?;
        let arguments = settings.into_launch_arguments();
        start_and_supervise(
            platform,
            &self.managed_root,
            health,
            &arguments,
            cancellation,
            supervising,
            self.timeout,
            self.poll_interval,
        )
    }
}

#[cfg(target_os = "linux")]
fn native_launch_configuration(
    client: &NativeClientAdapter,
) -> Result<LaunchConfiguration, ClientError> {
    let binary = client
        .runtime
        .wine_binary()
        .map_err(|_| ClientError::before_start(ClientFailure::RuntimeUnavailable))?;
    Ok(LaunchConfiguration::linux_wine(
        binary,
        client.storage.wine_prefix(),
        &client.evidence_log,
    ))
}

#[cfg(windows)]
fn native_launch_configuration(
    client: &NativeClientAdapter,
) -> Result<LaunchConfiguration, ClientError> {
    Ok(LaunchConfiguration::windows(&client.evidence_log))
}

impl ClientReadiness for NativeClientAdapter {
    fn acquire_runtime(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<(), LauncherError> {
        #[cfg(target_os = "linux")]
        {
            self.runtime.ensure_latest(
                self.source.as_ref(),
                self.source.as_ref(),
                cancellation,
                progress,
                None,
            )?;
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (cancellation, progress);
        }
        Ok(())
    }

    fn prepare_runtime(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<(), LauncherError> {
        #[cfg(target_os = "linux")]
        {
            self.runtime.ensure_prefix(cancellation, progress, None)?;
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (cancellation, progress);
        }
        Ok(())
    }

    fn launch_and_supervise(
        &self,
        authorization: OperationAuthorization,
        health: &HealthReport,
        cancellation: &CancellationToken,
        supervising: &mut dyn FnMut(OperationProgress),
    ) -> Result<(), ClientError> {
        let configuration = native_launch_configuration(self)?;
        let mut platform = NativePlatform::new(configuration)
            .map_err(|_| ClientError::before_start(ClientFailure::RuntimeUnavailable))?;
        if !platform.prerequisites().is_ready() {
            return Err(ClientError::before_start(ClientFailure::RuntimeUnavailable));
        }
        #[cfg(target_os = "linux")]
        let proxy_runtime = self.storage.wine_prefix();
        // Without a systemd user scope the client cannot be tracked or stopped
        // as a whole; refuse before starting the proxy.
        #[cfg(target_os = "linux")]
        crate::platform::GameScope::for_prefix(&proxy_runtime)
            .map_err(|_| ClientError::before_start(ClientFailure::SessionTrackingUnavailable))?;
        #[cfg(target_os = "linux")]
        let proxy = ClientConfigProxy::start(
            &proxy_runtime,
            &self.storage.client_launch_lease(),
            self.track.channel(),
        )
        .map_err(|failure| match failure {
            ProxyError::Conflict => ClientError::before_start(ClientFailure::ProcessConflict),
            ProxyError::Start | ProxyError::Persistence => {
                ClientError::before_start(ClientFailure::ProcessStart)
            }
        })?;
        #[cfg(target_os = "linux")]
        if crate::platform::managed_prefix_in_use(&proxy_runtime)
            .map_err(|_| ClientError::before_start(ClientFailure::SessionTrackingUnavailable))?
        {
            return Err(ClientError::before_start(ClientFailure::ProcessConflict));
        }
        #[cfg(target_os = "linux")]
        ClientConfigProxy::reset_persistence(&self.settings_paths.persistence)
            .map_err(|_| ClientError::before_start(ClientFailure::ProcessStart))?;
        #[cfg(target_os = "linux")]
        let client_config_url = proxy.url();
        #[cfg(windows)]
        let client_config_url = crate::client::CLIENT_CONFIG_URL;
        let result = self.launch_with_platform(
            &mut platform,
            client_config_url,
            authorization,
            health,
            cancellation,
            supervising,
        );
        #[cfg(target_os = "linux")]
        if result.is_ok() {
            proxy.handoff();
        }
        result
    }
}

fn fresh_session_id() -> Result<String, getrandom::Error> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}
