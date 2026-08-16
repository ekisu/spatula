use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ureq::ResponseExt;
use url::Url;

use crate::auth::{
    AccountIdentity, AccountIdentityStore, AuthorizationBroker, AuthorizationFailure,
    AuthorizationKey, BrokerFailure, OpaqueBrowserProfile, acquire_authorization, acquire_identity,
};
use crate::client::{
    ClientError, ClientFailure, ClientSettingsPaths, RiotGamesApiSettings, StartupPlatform,
    start_and_supervise,
};
use crate::config::{
    LauncherPaths, LauncherPreferences, PreferencesFailure, RuntimeConfig, StorageLayout,
};
use crate::error::{FailureCode, LauncherError};
use crate::operation::OperationService;
use crate::operation::{
    CancellationToken, ClientReadiness, OperationAuthorization, OperationAuthorizer,
    OperationProgress, OperationTarget, ProgressStage, TargetResolver,
};
use crate::platform::{EmbeddedBrowserBroker, LaunchConfiguration, NativePlatform};
use crate::runtime::{
    RUNTIME_RELEASE_URL, RuntimeArtifactSource, RuntimeManager, RuntimeReleaseSource,
    parse_github_latest_release,
};
use crate::updater::{
    ContentSource, HealthReport, MetadataResponse, PinnedRmanKey, PublicMetadataSource,
    RangeResponse, ReconcileTimings, ReleaseInspector, Updater, inspect_local_install,
};

const BUNDLE_HOST: &str = "teamfighttactics.secure.dyn.riotcdn.net";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HttpTimeouts {
    pub global: Duration,
    pub connect: Duration,
    pub read: Duration,
}

impl Default for HttpTimeouts {
    fn default() -> Self {
        Self {
            global: Duration::from_secs(120),
            connect: Duration::from_secs(15),
            read: Duration::from_secs(30),
        }
    }
}

#[derive(Clone)]
pub struct UreqSource {
    agent: ureq::Agent,
}

impl UreqSource {
    pub fn new(timeouts: HttpTimeouts) -> Result<Self, LauncherError> {
        if timeouts.global.is_zero() || timeouts.connect.is_zero() || timeouts.read.is_zero() {
            return Err(LauncherError::of(FailureCode::MissingPrerequisite));
        }
        let config = ureq::Agent::config_builder()
            .https_only(true)
            .max_redirects(5)
            .timeout_global(Some(timeouts.global))
            .timeout_connect(Some(timeouts.connect))
            .timeout_recv_response(Some(timeouts.read))
            .timeout_recv_body(Some(timeouts.read))
            .build();
        Ok(Self {
            agent: config.into(),
        })
    }
}

impl RuntimeArtifactSource for UreqSource {
    fn download(
        &self,
        url: &Url,
        expected_size: u64,
        start: u64,
        sink: &mut dyn Write,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<(), LauncherError> {
        validate_public_https(url.as_str())?;
        if start > expected_size {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let mut request = self
            .agent
            .get(url.as_str())
            .header("Accept-Encoding", "identity");
        if start > 0 {
            request = request.header("Range", &format!("bytes={start}-{}", expected_size - 1));
        }
        let mut response = request.call().map_err(|failure| {
            map_http_error(failure).note(format!("requesting runtime artifact from {url}"))
        })?;
        let expected_status = if start == 0 { 200 } else { 206 };
        if response.status().as_u16() != expected_status {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let final_url = response.get_uri().to_string();
        validate_runtime_final_url(url, &final_url)?;
        let remaining = expected_size - start;
        validate_content_length(response.headers(), remaining)?;
        if start > 0 {
            let observed = response
                .headers()
                .get("Content-Range")
                .and_then(|value| value.to_str().ok())
                .and_then(parse_content_range)
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
            if observed != (start, expected_size - 1, expected_size) {
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
        }
        let mut reader = response.body_mut().as_reader();
        let mut buffer = [0_u8; 64 * 1024];
        let mut received = 0_u64;
        loop {
            if cancellation.is_cancelled() {
                return Err(LauncherError::of(FailureCode::Cancelled));
            }
            let read = reader.read(&mut buffer).map_err(|source| {
                LauncherError::of(FailureCode::RetryableNetwork)
                    .caused_by(source)
                    .note(format!("downloading runtime artifact from {url}"))
            })?;
            if read == 0 {
                break;
            }
            received = received
                .checked_add(read as u64)
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
            if received > remaining {
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
            sink.write_all(&buffer[..read])
                .map_err(|source| LauncherError::of(FailureCode::Filesystem).caused_by(source))?;
            progress(OperationProgress {
                stage: ProgressStage::Download,
                completed: start + received,
                total: Some(expected_size),
            });
        }
        if received != remaining {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        sink.flush()
            .map_err(|source| LauncherError::of(FailureCode::Filesystem).caused_by(source))
    }
}

impl RuntimeReleaseSource for UreqSource {
    fn latest(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<crate::runtime::RuntimeRelease, LauncherError> {
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        let metadata = <Self as PublicMetadataSource>::get(self, RUNTIME_RELEASE_URL, 1024 * 1024)?;
        if metadata.final_url.as_str() != RUNTIME_RELEASE_URL {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let candidate = parse_github_latest_release(&metadata.bytes)?;
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        let checksum_size = usize::try_from(candidate.checksum_size())
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        let checksum = <Self as PublicMetadataSource>::get(
            self,
            candidate.checksum_url().as_str(),
            checksum_size,
        )?;
        if checksum.bytes.len() as u64 != candidate.checksum_size() {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        validate_runtime_final_url(candidate.checksum_url(), &checksum.final_url)?;
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        candidate.resolve_checksum(&checksum.bytes)
    }
}

impl PublicMetadataSource for UreqSource {
    fn get(&self, url: &str, maximum_bytes: usize) -> Result<MetadataResponse, LauncherError> {
        validate_public_https(url)?;
        if maximum_bytes == 0 {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let mut response = self
            .agent
            .get(url)
            .header("User-Agent", "spatula-launcher")
            .call()
            .map_err(|failure| {
                map_http_error(failure).note(format!("requesting public metadata from {url}"))
            })?;
        let final_url = response.get_uri().to_string();
        validate_public_https(&final_url)?;
        validate_content_length(response.headers(), maximum_bytes as u64)?;
        let bytes = response
            .body_mut()
            .with_config()
            .limit(maximum_bytes as u64 + 1)
            .read_to_vec()
            .map_err(|failure| {
                map_body_error(failure).note(format!("reading response body from {url}"))
            })?;
        if bytes.len() > maximum_bytes {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        Ok(MetadataResponse { final_url, bytes })
    }
}

impl ContentSource for UreqSource {
    fn read_bundle_range(
        &self,
        bundle_id: u64,
        start: u64,
        end: u64,
        sink: &mut dyn Write,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<RangeResponse, LauncherError> {
        let expected = end
            .checked_sub(start)
            .and_then(|value| value.checked_add(1))
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        let url = format!("https://{BUNDLE_HOST}/channels/public/bundles/{bundle_id:016X}.bundle");
        let mut response = self
            .agent
            .get(&url)
            .header("Range", &format!("bytes={start}-{end}"))
            .header("Accept-Encoding", "identity")
            .call()
            .map_err(|failure| {
                map_http_error(failure).note(format!("requesting bundle range {start}-{end}"))
            })?;
        if response.status().as_u16() != 206 || response.get_uri().to_string() != url {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let (observed_start, observed_end, total) = response
            .headers()
            .get("Content-Range")
            .and_then(|value| value.to_str().ok())
            .and_then(parse_content_range)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        if (observed_start, observed_end) != (start, end) || total <= end {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        validate_content_length(response.headers(), expected)?;
        let mut reader = response.body_mut().as_reader();
        let mut buffer = [0_u8; 64 * 1024];
        let mut received = 0_u64;
        loop {
            if cancellation.is_cancelled() {
                return Err(LauncherError::of(FailureCode::Cancelled));
            }
            let read = reader.read(&mut buffer).map_err(|source| {
                LauncherError::of(FailureCode::RetryableNetwork)
                    .caused_by(source)
                    .note(format!(
                        "reading bundle {bundle_id:016X} range {start}-{end}"
                    ))
            })?;
            if read == 0 {
                break;
            }
            received = received
                .checked_add(read as u64)
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
            if received > expected {
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
            sink.write_all(&buffer[..read])
                .map_err(|source| LauncherError::of(FailureCode::Filesystem).caused_by(source))?;
            progress(OperationProgress {
                stage: ProgressStage::Download,
                completed: start + received,
                total: Some(end + 1),
            });
        }
        if received != expected {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        Ok(RangeResponse { start, end, total })
    }

    fn read_release_manifest(
        &self,
        manifest_id: u64,
        cancellation: &CancellationToken,
    ) -> Result<Option<Vec<u8>>, LauncherError> {
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        let url =
            format!("https://{BUNDLE_HOST}/channels/public/releases/{manifest_id:016X}.manifest");
        let response = <Self as PublicMetadataSource>::get(self, &url, 128 * 1024 * 1024 + 4096)?;
        if response.final_url != url {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        Ok(Some(response.bytes))
    }
}

pub struct AuthenticatedReleaseResolver {
    paths: LauncherPaths,
    source: Arc<UreqSource>,
    locale: String,
}

impl AuthenticatedReleaseResolver {
    pub fn new(paths: LauncherPaths, source: Arc<UreqSource>) -> Self {
        Self::with_locale(paths, source, "en_US")
    }

    pub fn with_locale(
        paths: LauncherPaths,
        source: Arc<UreqSource>,
        locale: impl Into<String>,
    ) -> Self {
        Self {
            paths,
            source,
            locale: locale.into(),
        }
    }

    pub fn locale(&self) -> &str {
        &self.locale
    }
}

impl TargetResolver for AuthenticatedReleaseResolver {
    fn resolve(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<Box<dyn OperationTarget>, LauncherError> {
        let key = PinnedRmanKey::load()?;
        let inspector = ReleaseInspector::new(self.source.as_ref(), &key);
        let (release, policy, manifest) = inspector.inspect(cancellation, progress)?;
        validate_release_locale(&self.locale, &policy.available_locales)?;
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        let updater = Updater::from_authenticated(
            self.paths.clone(),
            &release,
            manifest,
            &self.locale,
            &policy.components,
        )?;
        Ok(Box::new(AuthenticatedUpdateTarget {
            updater,
            source: Arc::clone(&self.source),
        }))
    }
}

struct AuthenticatedUpdateTarget {
    updater: Updater,
    source: Arc<UreqSource>,
}

impl OperationTarget for AuthenticatedUpdateTarget {
    fn current_release_version(&self) -> Option<&str> {
        Some(self.updater.current_release_version())
    }

    fn local_installation(
        &self,
    ) -> Result<Option<crate::updater::LocalInstallInspection>, LauncherError> {
        self.updater.inspect_local().map(Some)
    }

    fn inspect(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<HealthReport, LauncherError> {
        self.updater.inspect(cancellation, progress)
    }

    fn reconcile(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
        timings: Option<&mut ReconcileTimings>,
    ) -> Result<HealthReport, LauncherError> {
        self.updater
            .reconcile(self.source.as_ref(), cancellation, progress, timings)
    }

    fn reconcile_with_download_workers(
        &self,
        download_workers: usize,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
        timings: Option<&mut ReconcileTimings>,
    ) -> Result<HealthReport, LauncherError> {
        self.updater.reconcile_with_download_workers(
            self.source.as_ref(),
            download_workers,
            cancellation,
            progress,
            timings,
        )
    }

    fn verify(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<HealthReport, LauncherError> {
        self.updater.verify(cancellation, progress)
    }
}

pub struct BrokerOperationAuthorizer {
    broker: Arc<dyn AuthorizationBroker>,
    profile: OpaqueBrowserProfile,
    timeout: Duration,
    store: AccountIdentityStore,
}

impl BrokerOperationAuthorizer {
    pub fn new(
        broker: Arc<dyn AuthorizationBroker>,
        profile: OpaqueBrowserProfile,
        timeout: Duration,
        store: AccountIdentityStore,
    ) -> Self {
        Self {
            broker,
            profile,
            timeout,
            store,
        }
    }
}

impl OperationAuthorizer for BrokerOperationAuthorizer {
    fn authorize(
        &self,
        cancellation: &CancellationToken,
        on_visible: Option<Box<dyn FnOnce() + Send>>,
    ) -> Result<OperationAuthorization, AuthorizationFailure> {
        acquire_authorization(
            self.broker.as_ref(),
            &self.profile,
            self.timeout,
            cancellation,
            on_visible,
        )
        .map(|key| Box::new(key) as OperationAuthorization)
    }

    fn identity(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<AccountIdentity, AuthorizationFailure> {
        let identity = acquire_identity(
            self.broker.as_ref(),
            &self.profile,
            self.timeout.min(Duration::from_secs(60)),
            cancellation,
        )?;
        if let Err(failure) = self.store.save(&identity) {
            log::warn!("could not persist account identity: {failure}");
        }
        Ok(identity)
    }

    fn clear_sign_in_data(&self) -> Result<(), LauncherError> {
        let _ = self.store.delete();
        self.profile
            .clear_after_close()
            .map_err(|failure| match failure {
                crate::auth::ProfileFailure::UnsafePath => {
                    LauncherError::of(FailureCode::UnsafePath)
                }
                crate::auth::ProfileFailure::InUse => {
                    LauncherError::of(FailureCode::ProcessConflict)
                }
                crate::auth::ProfileFailure::Filesystem => {
                    LauncherError::of(FailureCode::Filesystem)
                }
            })
    }
}

pub struct UnavailableAuthorizer;

impl OperationAuthorizer for UnavailableAuthorizer {
    fn authorize(
        &self,
        _cancellation: &CancellationToken,
        _on_visible: Option<Box<dyn FnOnce() + Send>>,
    ) -> Result<OperationAuthorization, AuthorizationFailure> {
        Err(AuthorizationFailure::Broker(BrokerFailure::Unavailable))
    }
}

pub struct StartupClientAdapter<P: StartupPlatform + Send> {
    platform: Mutex<P>,
    managed_root: std::path::PathBuf,
    settings_paths: ClientSettingsPaths,
    locale: String,
    timeout: Duration,
    poll_interval: Duration,
}

pub struct NativeClientAdapter {
    storage: StorageLayout,
    runtime: RuntimeManager,
    source: Arc<UreqSource>,
    external_wine_binary: Option<PathBuf>,
    evidence_log: PathBuf,
    settings_paths: ClientSettingsPaths,
    locale: String,
    timeout: Duration,
    poll_interval: Duration,
}

impl NativeClientAdapter {
    pub fn new(config: &RuntimeConfig, source: Arc<UreqSource>) -> Self {
        let storage = config.storage.clone();
        Self {
            external_wine_binary: config
                .capabilities
                .external_wine_binary()
                .map(PathBuf::from),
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
            storage,
            timeout: Duration::from_secs(120),
            poll_interval: Duration::from_millis(250),
        }
    }
}

impl<P: StartupPlatform + Send> StartupClientAdapter<P> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        platform: P,
        managed_root: impl Into<std::path::PathBuf>,
        settings_paths: ClientSettingsPaths,
        locale: impl Into<String>,
        timeout: Duration,
        poll_interval: Duration,
    ) -> Self {
        Self {
            platform: Mutex::new(platform),
            managed_root: managed_root.into(),
            settings_paths,
            locale: locale.into(),
            timeout,
            poll_interval,
        }
    }
}

pub fn runtime_config_from_environment() -> Result<RuntimeConfig, LauncherError> {
    match std::env::var("SPATULA_CONFIGURATION_SOURCE").as_deref() {
        Ok("environment") => {}
        Ok(_) | Err(_) => return Err(LauncherError::of(FailureCode::MissingPrerequisite)),
    }
    let data_root = std::env::var_os("SPATULA_DATA_ROOT")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or(LauncherError::of(FailureCode::MissingPrerequisite))?;
    let locale = match std::env::var("SPATULA_LOCALE") {
        Ok(locale) => locale,
        Err(std::env::VarError::NotPresent) => "en_US".to_owned(),
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(LauncherError::of(FailureCode::MissingPrerequisite));
        }
    };
    let preferences = LauncherPreferences::new(data_root, locale).map_err(map_preferences_error)?;
    RuntimeConfig::from_environment(preferences).map_err(map_preferences_error)
}

pub fn operation_service_from_environment() -> Result<OperationService, LauncherError> {
    let config = runtime_config_from_environment()?;
    build_operation_service(&config)
}

pub fn build_operation_service(config: &RuntimeConfig) -> Result<OperationService, LauncherError> {
    let storage = &config.storage;
    let paths = config.launcher_paths();
    let local_installation = inspect_local_install(&paths.managed_root)?;
    let source = Arc::new(UreqSource::new(HttpTimeouts::default())?);
    let profile = OpaqueBrowserProfile::new(
        storage.auth_profile(),
        &[
            paths.managed_root.clone(),
            paths.cache_root.clone(),
            storage.client(),
            storage.wine(),
        ],
    )
    .map_err(|_| {
        log::error!("browser auth profile is not isolated from launcher roots");
        LauncherError::of(FailureCode::UnsafePath)
    })?;
    let account_store = AccountIdentityStore::new(storage.account_identity());
    let account = account_store.load();
    let resolver = Arc::new(AuthenticatedReleaseResolver::with_locale(
        paths,
        Arc::clone(&source),
        config.preferences.locale(),
    ));
    let client = Arc::new(NativeClientAdapter::new(config, Arc::clone(&source)));
    Ok(
        OperationService::with_dependencies_and_local_installation_and_account(
            resolver,
            Arc::new(BrokerOperationAuthorizer::new(
                Arc::new(EmbeddedBrowserBroker),
                profile,
                Duration::from_secs(300),
                account_store,
            )),
            client,
            local_installation,
            account,
        ),
    )
}

fn map_preferences_error(failure: PreferencesFailure) -> LauncherError {
    match failure {
        PreferencesFailure::UnsafePath | PreferencesFailure::NonUnicodePath => {
            LauncherError::of(FailureCode::UnsafePath)
        }
        PreferencesFailure::Permission | PreferencesFailure::Io => {
            LauncherError::of(FailureCode::Filesystem)
        }
        PreferencesFailure::Malformed
        | PreferencesFailure::UnsupportedSchema(_)
        | PreferencesFailure::Oversized => LauncherError::of(FailureCode::MissingPrerequisite),
    }
}

fn validate_release_locale(locale: &str, available: &[String]) -> Result<(), LauncherError> {
    if available.iter().any(|candidate| candidate == locale) {
        Ok(())
    } else {
        Err(LauncherError::of(FailureCode::UntrustedRelease))
    }
}

#[cfg(target_os = "linux")]
fn native_launch_configuration(
    client: &NativeClientAdapter,
) -> Result<LaunchConfiguration, ClientError> {
    let binary = match &client.external_wine_binary {
        Some(binary) => binary.clone(),
        None => client
            .runtime
            .wine_binary()
            .map_err(|_| client_failure(ClientFailure::RuntimeUnavailable))?,
    };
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
            if self.external_wine_binary.is_none() {
                self.runtime.ensure_latest(
                    self.source.as_ref(),
                    self.source.as_ref(),
                    cancellation,
                    progress,
                    None,
                )?;
            }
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
            if self.external_wine_binary.is_none() {
                self.runtime.ensure_prefix(cancellation, progress, None)?;
            }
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
            .map_err(|_| client_failure(ClientFailure::RuntimeUnavailable))?;
        if !platform.prerequisites().is_ready() {
            return Err(client_failure(ClientFailure::RuntimeUnavailable));
        }
        launch_with_platform(
            &mut platform,
            &self.storage.pbe_install(),
            &self.settings_paths,
            &self.locale,
            self.timeout,
            self.poll_interval,
            authorization,
            health,
            cancellation,
            supervising,
        )
    }
}

impl<P> ClientReadiness for StartupClientAdapter<P>
where
    P: StartupPlatform + Send,
    P::Process: Send,
{
    fn launch_and_supervise(
        &self,
        authorization: OperationAuthorization,
        health: &HealthReport,
        cancellation: &CancellationToken,
        supervising: &mut dyn FnMut(OperationProgress),
    ) -> Result<(), ClientError> {
        let mut platform = self
            .platform
            .lock()
            .map_err(|_| client_failure(ClientFailure::Supervision))?;
        launch_with_platform(
            &mut *platform,
            &self.managed_root,
            &self.settings_paths,
            &self.locale,
            self.timeout,
            self.poll_interval,
            authorization,
            health,
            cancellation,
            supervising,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn launch_with_platform<P: StartupPlatform>(
    platform: &mut P,
    managed_root: &std::path::Path,
    settings_paths: &ClientSettingsPaths,
    locale: &str,
    timeout: Duration,
    poll_interval: Duration,
    authorization: OperationAuthorization,
    health: &HealthReport,
    cancellation: &CancellationToken,
    supervising: &mut dyn FnMut(OperationProgress),
) -> Result<(), ClientError> {
    let key = authorization
        .downcast::<AuthorizationKey>()
        .map_err(|_| client_failure(ClientFailure::ProcessStart))?;
    let parent_session_id =
        fresh_session_id().map_err(|_| client_failure(ClientFailure::ProcessStart))?;
    let settings = RiotGamesApiSettings::build(
        key.expose_secret(),
        locale,
        &parent_session_id,
        settings_paths,
    )
    .map_err(|_| client_failure(ClientFailure::ProcessStart))?;
    let arguments = settings.into_launch_arguments();
    start_and_supervise(
        platform,
        managed_root,
        health,
        &arguments,
        cancellation,
        supervising,
        timeout,
        poll_interval,
    )?;
    Ok(())
}

fn fresh_session_id() -> Result<String, getrandom::Error> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn client_failure(failure: ClientFailure) -> ClientError {
    ClientError {
        failure,
        cleanup: crate::client::CleanupStatus::NotNeeded,
    }
}

fn validate_public_https(raw: &str) -> Result<(), LauncherError> {
    let url = Url::parse(raw).map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || url.username() != ""
        || url.password().is_some()
        || !matches!(url.port(), None | Some(443))
        || url.fragment().is_some()
    {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    Ok(())
}

fn validate_runtime_final_url(requested: &Url, final_raw: &str) -> Result<(), LauncherError> {
    let final_url =
        Url::parse(final_raw).map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    validate_public_https(final_raw)?;
    if &final_url == requested {
        return Ok(());
    }
    let github_asset_redirect = requested.host_str() == Some("github.com")
        && final_url
            .host_str()
            .is_some_and(|host| host.ends_with(".githubusercontent.com"));
    if github_asset_redirect {
        Ok(())
    } else {
        Err(LauncherError::of(FailureCode::UntrustedRelease))
    }
}

fn validate_content_length(
    headers: &ureq::http::HeaderMap,
    maximum: u64,
) -> Result<(), LauncherError> {
    if let Some(length) = headers.get("Content-Length") {
        let length = length
            .to_str()
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        if length > maximum {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
    }
    Ok(())
}

fn parse_content_range(value: &str) -> Option<(u64, u64, u64)> {
    let value = value.strip_prefix("bytes ")?;
    let (range, total) = value.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    if total.contains('/') || end.contains('-') {
        return None;
    }
    let parsed = (start.parse().ok()?, end.parse().ok()?, total.parse().ok()?);
    (parsed.0 <= parsed.1 && parsed.2 > parsed.1).then_some(parsed)
}

fn map_http_error(error: ureq::Error) -> LauncherError {
    let code = match error {
        ureq::Error::Timeout(_)
        | ureq::Error::HostNotFound
        | ureq::Error::ConnectionFailed
        | ureq::Error::Io(_)
        | ureq::Error::Tls(_)
        | ureq::Error::Rustls(_) => FailureCode::RetryableNetwork,
        _ => FailureCode::UntrustedRelease,
    };
    LauncherError::of(code).caused_by(error)
}

fn map_body_error(error: ureq::Error) -> LauncherError {
    match error {
        ureq::Error::BodyExceedsLimit(_) => {
            LauncherError::of(FailureCode::UntrustedRelease).caused_by(error)
        }
        other => map_http_error(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_range_parser_is_exact() {
        assert_eq!(parse_content_range("bytes 10-19/20"), Some((10, 19, 20)));
        for invalid in [
            "bytes=10-19/20",
            "Bytes 10-19/20",
            "bytes 19-10/20",
            "bytes 10-19/*",
            "bytes 10-19/19",
            "bytes 10-19/20 extra",
        ] {
            assert_eq!(parse_content_range(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn public_urls_reject_credentials_downgrades_and_nonstandard_ports() {
        assert!(validate_public_https("https://example.com/path").is_ok());
        assert!(validate_public_https("http://example.com/path").is_err());
        assert!(validate_public_https("https://user@example.com/path").is_err());
        assert!(validate_public_https("https://example.com:8443/path").is_err());
        assert!(validate_public_https("https://example.com/path#fragment").is_err());
    }

    #[test]
    fn github_release_asset_redirects_are_narrowly_allowed() {
        let requested = Url::parse("https://github.com/example/release.tar.gz").unwrap();
        assert!(
            validate_runtime_final_url(
                &requested,
                "https://release-assets.githubusercontent.com/example/release.tar.gz"
            )
            .is_ok()
        );
        assert!(
            validate_runtime_final_url(&requested, "https://evil.example/release.tar.gz").is_err()
        );
        assert!(
            validate_runtime_final_url(
                &requested,
                "http://release-assets.githubusercontent.com/release.tar.gz"
            )
            .is_err()
        );
    }

    #[test]
    fn zero_http_timeouts_fail_closed() {
        let timeouts = HttpTimeouts {
            global: Duration::ZERO,
            ..HttpTimeouts::default()
        };
        assert!(matches!(
            UreqSource::new(timeouts),
            Err(failure) if failure.classification() == FailureCode::MissingPrerequisite
        ));
    }

    #[test]
    fn unavailable_authorizer_reports_an_unavailable_broker() {
        assert!(matches!(
            UnavailableAuthorizer.authorize(&CancellationToken::new(), None),
            Err(AuthorizationFailure::Broker(BrokerFailure::Unavailable))
        ));
    }

    #[test]
    fn configured_locale_must_be_available_in_release_policy() {
        let available = vec!["en_US".to_owned(), "pt_BR".to_owned()];

        assert_eq!(validate_release_locale("pt_BR", &available), Ok(()));
        assert_eq!(
            validate_release_locale("ja_JP", &available),
            Err(LauncherError::of(FailureCode::UntrustedRelease))
        );
    }
}
