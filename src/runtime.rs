//! Managed Linux Wine runtime and prefix provisioning.
//!
//! Owns the bounded, verified acquisition of the TFT-specific Wine runtime
//! (download, digest check, safe extraction, strict state), and on Linux the
//! provisioning of the launcher-managed Wine prefix including the
//! byte-verified DXVK/VKD3D graphics payload. Non-Linux builds get a no-op
//! prefix path; the launch-side platform integration lives in `crate::platform`.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(target_os = "linux")]
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::config::{PreferencesFailure, StorageLayout};
use crate::error::{FailureCode, LauncherError};
use crate::operation::{CancellationToken, OperationProgress, ProgressStage};

const MAX_RUNTIME_ARTIFACT_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const MAX_RUNTIME_EXTRACTED_BYTES: u64 = 32 * 1024 * 1024 * 1024;
const MAX_RUNTIME_ENTRIES: usize = 100_000;
const MAX_RUNTIME_STATE_BYTES: u64 = 16 * 1024;
const MAX_RUNTIME_RELEASE_METADATA_BYTES: usize = 1024 * 1024;
const MAX_RUNTIME_CHECKSUM_BYTES: usize = 64 * 1024;
const MAX_RUNTIME_ID_LENGTH: usize = 128;
const MAX_RUNTIME_VERSION_LENGTH: usize = 128;
const STATE_FILE_MODE: u32 = 0o600;
const RUNTIME_DIRECTORY_MODE: u32 = 0o755;
static UNIQUE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Release metadata must come from the approved runtime release source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeRelease {
    release_id: String,
    version: String,
    artifact_url: Url,
    artifact_size: u64,
    artifact_sha256: [u8; 32],
}

impl RuntimeRelease {
    pub fn new(
        release_id: impl Into<String>,
        version: impl Into<String>,
        artifact_url: impl AsRef<str>,
        artifact_size: u64,
        artifact_sha256: impl AsRef<str>,
    ) -> Result<Self, LauncherError> {
        let release_id = release_id.into();
        let version = version.into();
        validate_identity(&release_id, MAX_RUNTIME_ID_LENGTH)?;
        validate_identity(&version, MAX_RUNTIME_VERSION_LENGTH)?;

        let artifact_url = Url::parse(artifact_url.as_ref())
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        validate_runtime_url(&artifact_url)?;
        if artifact_size == 0 || artifact_size > MAX_RUNTIME_ARTIFACT_BYTES {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }

        let artifact_sha256 = parse_digest(artifact_sha256.as_ref())?;
        Ok(Self {
            release_id,
            version,
            artifact_url,
            artifact_size,
            artifact_sha256,
        })
    }

    pub fn release_id(&self) -> &str {
        &self.release_id
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn artifact_url(&self) -> &Url {
        &self.artifact_url
    }

    pub fn artifact_size(&self) -> u64 {
        self.artifact_size
    }

    pub fn artifact_sha256(&self) -> String {
        hex_digest(&self.artifact_sha256)
    }
}

pub const RUNTIME_RELEASE_URL: &str =
    "https://api.github.com/repos/ekisu/teamfight-tactics-nix/releases/latest";

#[derive(Clone, Debug)]
pub struct RuntimeReleaseCandidate {
    release_id: String,
    version: String,
    artifact_name: String,
    artifact_url: Url,
    artifact_size: u64,
    checksum_url: Url,
    checksum_size: u64,
}

impl RuntimeReleaseCandidate {
    pub fn checksum_url(&self) -> &Url {
        &self.checksum_url
    }

    pub fn checksum_size(&self) -> u64 {
        self.checksum_size
    }

    pub fn resolve_checksum(&self, bytes: &[u8]) -> Result<RuntimeRelease, LauncherError> {
        if bytes.len() > MAX_RUNTIME_CHECKSUM_BYTES {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let mut fields = std::str::from_utf8(bytes)
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?
            .split_whitespace();
        let digest = fields
            .next()
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        if let Some(name) = fields.next()
            && name.strip_prefix('*').unwrap_or(name) != self.artifact_name
        {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        if fields.next().is_some() {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        RuntimeRelease::new(
            self.release_id.clone(),
            self.version.clone(),
            self.artifact_url.as_str(),
            self.artifact_size,
            digest,
        )
    }
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    size: u64,
}

pub fn parse_github_latest_release(bytes: &[u8]) -> Result<RuntimeReleaseCandidate, LauncherError> {
    if bytes.len() > MAX_RUNTIME_RELEASE_METADATA_BYTES {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let release: GithubRelease = serde_json::from_slice(bytes)
        .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    validate_identity(&release.tag_name, MAX_RUNTIME_VERSION_LENGTH)?;

    let tarballs: Vec<&GithubAsset> = release
        .assets
        .iter()
        .filter(|asset| asset.name.ends_with(".tar.gz"))
        .collect();
    let checksums: Vec<&GithubAsset> = release
        .assets
        .iter()
        .filter(|asset| asset.name.ends_with(".sha256"))
        .collect();
    if tarballs.len() != 1 || checksums.len() != 1 {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let artifact = tarballs[0];
    let checksum = checksums[0];
    validate_asset_name(&artifact.name)?;
    validate_asset_name(&checksum.name)?;
    let artifact_url = Url::parse(&artifact.browser_download_url)
        .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    let checksum_url = Url::parse(&checksum.browser_download_url)
        .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    validate_runtime_url(&artifact_url)?;
    validate_runtime_url(&checksum_url)?;
    if artifact.size == 0
        || artifact.size > MAX_RUNTIME_ARTIFACT_BYTES
        || checksum.size == 0
        || checksum.size > MAX_RUNTIME_CHECKSUM_BYTES as u64
    {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    Ok(RuntimeReleaseCandidate {
        release_id: release.tag_name.clone(),
        version: release.tag_name,
        artifact_name: artifact.name.clone(),
        artifact_url,
        artifact_size: artifact.size,
        checksum_url,
        checksum_size: checksum.size,
    })
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeState {
    release_id: String,
    version: String,
    artifact_sha256: String,
}

impl RuntimeState {
    pub fn from_release(release: &RuntimeRelease) -> Self {
        Self {
            release_id: release.release_id.clone(),
            version: release.version.clone(),
            artifact_sha256: release.artifact_sha256(),
        }
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self, LauncherError> {
        if bytes.len() as u64 > MAX_RUNTIME_STATE_BYTES {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let state: Self = serde_json::from_slice(bytes)
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        validate_identity(&state.release_id, MAX_RUNTIME_ID_LENGTH)?;
        validate_identity(&state.version, MAX_RUNTIME_VERSION_LENGTH)?;
        let digest = parse_digest(&state.artifact_sha256)?;
        if hex_digest(&digest) != state.artifact_sha256 {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        Ok(state)
    }

    pub fn release_id(&self) -> &str {
        &self.release_id
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn artifact_sha256(&self) -> &str {
        &self.artifact_sha256
    }

    fn matches_release(&self, release: &RuntimeRelease) -> bool {
        self.release_id == release.release_id
            && self.version == release.version
            && self.artifact_sha256 == release.artifact_sha256()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RuntimeStatus {
    Missing,
    Ready(RuntimeState),
    UpdateAvailable {
        installed: RuntimeState,
        available: RuntimeRelease,
    },
    Invalid,
}

/// Per-substage wall time for one runtime acquisition and prefix bootstrap,
/// used to identify the dominant Wine critical path. `resolve` is release
/// discovery, `download` the verified artifact transfer (hashed as bytes are
/// written), `digest` any retained-partial rehash before resuming, `extract`
/// the verified tar extraction, `validate` the runtime tree check, `promote`
/// the rename and state persistence, `wineboot` the prefix bootstrap process,
/// and `graphics` the DXVK/VKD3D payload install.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RuntimeTimings {
    pub resolve: Duration,
    pub download: Duration,
    pub digest: Duration,
    pub extract: Duration,
    pub validate: Duration,
    pub promote: Duration,
    pub wineboot: Duration,
    pub graphics: Duration,
}

impl RuntimeTimings {
    pub fn total(&self) -> Duration {
        self.resolve
            + self.download
            + self.digest
            + self.extract
            + self.validate
            + self.promote
            + self.wineboot
            + self.graphics
    }
}

impl std::fmt::Display for RuntimeTimings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "resolve={:.2}s download={:.2}s digest={:.2}s extract={:.2}s validate={:.2}s promote={:.2}s wineboot={:.2}s graphics={:.2}s",
            self.resolve.as_secs_f64(),
            self.download.as_secs_f64(),
            self.digest.as_secs_f64(),
            self.extract.as_secs_f64(),
            self.validate.as_secs_f64(),
            self.promote.as_secs_f64(),
            self.wineboot.as_secs_f64(),
            self.graphics.as_secs_f64(),
        )
    }
}

/// The network boundary for runtime artifacts. Release discovery is separate so
/// callers cannot accidentally treat a mutable endpoint as trusted metadata.
pub trait RuntimeArtifactSource: Send + Sync {
    fn download(
        &self,
        url: &Url,
        expected_size: u64,
        start: u64,
        sink: &mut dyn Write,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<(), LauncherError>;
}

pub trait RuntimeReleaseSource: Send + Sync {
    fn latest(&self, cancellation: &CancellationToken) -> Result<RuntimeRelease, LauncherError>;
}

#[derive(Clone, Debug)]
pub struct RuntimeManager {
    storage: StorageLayout,
}

impl RuntimeManager {
    pub fn new(storage: StorageLayout) -> Self {
        Self { storage }
    }

    pub fn status(
        &self,
        available: Option<&RuntimeRelease>,
    ) -> Result<RuntimeStatus, LauncherError> {
        self.validate_storage()?;
        let runtime_exists = match fs::symlink_metadata(self.storage.wine_runtime()) {
            Ok(metadata) => Some(metadata),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(_) => return Err(LauncherError::of(FailureCode::Filesystem)),
        };
        let state = match self.load_state() {
            Ok(state) => state,
            Err(failure)
                if matches!(
                    failure.classification(),
                    FailureCode::UntrustedRelease | FailureCode::UnsafePath
                ) =>
            {
                return Ok(RuntimeStatus::Invalid);
            }
            Err(error) => return Err(error),
        };

        match (runtime_exists, state) {
            (None, None) => Ok(RuntimeStatus::Missing),
            (Some(_), Some(state)) if self.valid_runtime_tree() => {
                if let Some(available) = available {
                    if state.matches_release(available) {
                        Ok(RuntimeStatus::Ready(state))
                    } else {
                        Ok(RuntimeStatus::UpdateAvailable {
                            installed: state,
                            available: available.clone(),
                        })
                    }
                } else {
                    Ok(RuntimeStatus::Ready(state))
                }
            }
            _ => Ok(RuntimeStatus::Invalid),
        }
    }

    pub fn wine_binary(&self) -> Result<PathBuf, LauncherError> {
        match self.status(None)? {
            RuntimeStatus::Ready(_) => Ok(self.storage.wine_runtime().join("bin/wine")),
            RuntimeStatus::Missing
            | RuntimeStatus::UpdateAvailable { .. }
            | RuntimeStatus::Invalid => Err(LauncherError::of(FailureCode::RuntimeUnavailable)),
        }
    }

    pub fn install(
        &self,
        release: &RuntimeRelease,
        source: &dyn RuntimeArtifactSource,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
        mut timings: Option<&mut RuntimeTimings>,
    ) -> Result<RuntimeState, LauncherError> {
        match self.status(None)? {
            RuntimeStatus::Missing => {}
            RuntimeStatus::Ready(state) if state.matches_release(release) => return Ok(state),
            RuntimeStatus::Ready(_)
            | RuntimeStatus::UpdateAvailable { .. }
            | RuntimeStatus::Invalid => {
                return Err(LauncherError::of(FailureCode::RuntimeUnavailable));
            }
        }
        cancellation.check()?;

        let wine_root = self.storage.wine();
        ensure_directory(&wine_root)?;
        let generation = unique_suffix();
        let artifact = wine_root.join(format!(
            ".runtime-{}.tar.gz.part",
            release.artifact_sha256()
        ));
        let staging = wine_root.join(format!("runtime.staging-{generation}"));
        let state = RuntimeState::from_release(release);

        let result = (|| {
            download_verified_artifact(
                &artifact,
                release,
                source,
                cancellation,
                progress,
                timings.as_deref_mut(),
            )?;

            fs::create_dir(&staging).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            let extracted = Instant::now();
            extract_archive(&artifact, &staging, cancellation, progress)?;
            configure_step(progress, 1, 5)?;
            let validated = Instant::now();
            validate_runtime_tree_at(&staging)?;
            configure_step(progress, 2, 5)?;
            cancellation.check()?;
            let promoted = Instant::now();

            fs::rename(&staging, self.storage.wine_runtime())
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            configure_step(progress, 3, 5)?;
            if let Err(error) = self.write_state(&state) {
                let _ = fs::remove_dir_all(self.storage.wine_runtime());
                return Err(error);
            }
            configure_step(progress, 4, 5)?;
            sync_directory(&wine_root)?;
            configure_step(progress, 5, 5)?;
            if let Some(timings) = timings {
                timings.extract = extracted.elapsed();
                timings.validate = validated.elapsed();
                timings.promote = promoted.elapsed();
            }
            Ok(state)
        })();

        if result.is_err() {
            let _ = fs::remove_dir_all(&staging);
        } else {
            let _ = fs::remove_file(&artifact);
        }
        result
    }

    pub fn ensure_latest(
        &self,
        release_source: &dyn RuntimeReleaseSource,
        artifact_source: &dyn RuntimeArtifactSource,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
        timings: Option<&mut RuntimeTimings>,
    ) -> Result<RuntimeState, LauncherError> {
        let mut local = RuntimeTimings::default();
        let record: &mut RuntimeTimings = match timings {
            Some(timings) => timings,
            None => &mut local,
        };
        cancellation.check()?;
        progress(OperationProgress {
            stage: ProgressStage::Download,
            completed: 0,
            total: Some(1),
        });
        let resolved = Instant::now();
        let release = release_source.latest(cancellation)?;
        record.resolve = resolved.elapsed();
        cancellation.check()?;
        let state = match self.status(Some(&release))? {
            RuntimeStatus::Ready(state) => state,
            RuntimeStatus::Missing => self.install(
                &release,
                artifact_source,
                cancellation,
                progress,
                Some(&mut *record),
            )?,
            RuntimeStatus::UpdateAvailable { .. } | RuntimeStatus::Invalid => {
                return Err(LauncherError::of(FailureCode::RuntimeUnavailable));
            }
        };
        log::info!("runtime acquisition timings: {record}");
        Ok(state)
    }

    #[cfg(target_os = "linux")]
    pub fn ensure_prefix(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
        timings: Option<&mut RuntimeTimings>,
    ) -> Result<(), LauncherError> {
        let mut local = RuntimeTimings::default();
        let record: &mut RuntimeTimings = match timings {
            Some(timings) => timings,
            None => &mut local,
        };
        cancellation.check()?;
        self.validate_storage()?;
        let prefix = self.storage.wine_prefix();
        let runtime = self.storage.wine_runtime();
        if prefix_is_ready(&prefix) {
            let graphics_started = Instant::now();
            if !graphics_payload_installed(&runtime, &prefix) {
                bootstrap_step(progress, 1, 2)?;
                install_graphics_payload(&runtime, &prefix)?;
                bootstrap_step(progress, 2, 2)?;
            }
            ensure_shader_cache_directories(&prefix)?;
            record.graphics = graphics_started.elapsed();
            log::info!("runtime prefix timings: {record}");
            return Ok(());
        }
        match fs::symlink_metadata(&prefix) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err(LauncherError::of(FailureCode::UnsafePath));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir_all(&prefix)
                    .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
                set_mode(&prefix, 0o700)?;
            }
            Err(_) => return Err(LauncherError::of(FailureCode::Filesystem)),
        }
        configure_step(progress, 1, 4)?;
        ensure_prefix_directory(&prefix.join("drive_c"))?;
        configure_step(progress, 2, 4)?;
        ensure_drive_link_support(&prefix)?;
        configure_step(progress, 3, 4)?;
        ensure_drive_links(&prefix)?;
        configure_step(progress, 4, 4)?;

        let wine = self.wine_binary()?;
        let wineboot_started = Instant::now();
        let mut child = prefix_bootstrap_command(&wine, &prefix)
            .spawn()
            .map_err(|_| LauncherError::of(FailureCode::RuntimeUnavailable))?;
        let deadline = Instant::now() + Duration::from_secs(180);
        let mut prefix_ready_observed = false;
        loop {
            if cancellation.is_cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(LauncherError::of(FailureCode::Cancelled));
            }
            if !prefix_ready_observed && prefix_is_ready(&prefix) {
                prefix_ready_observed = true;
                bootstrap_step(progress, 1, 2)?;
            }
            if let Some(status) = child
                .try_wait()
                .map_err(|_| LauncherError::of(FailureCode::RuntimeUnavailable))?
            {
                if status.success() && prefix_is_ready(&prefix) {
                    if !prefix_ready_observed {
                        bootstrap_step(progress, 1, 2)?;
                    }
                    record.wineboot = wineboot_started.elapsed();
                    let graphics_started = Instant::now();
                    install_graphics_payload(&runtime, &prefix)?;
                    ensure_shader_cache_directories(&prefix)?;
                    record.graphics = graphics_started.elapsed();
                    bootstrap_step(progress, 2, 2)?;
                    log::info!("runtime prefix timings: {record}");
                    return Ok(());
                }
                return Err(LauncherError::of(FailureCode::RuntimeUnavailable));
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(LauncherError::of(FailureCode::RuntimeUnavailable));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    #[cfg(not(target_os = "linux"))]
    pub fn ensure_prefix(
        &self,
        _cancellation: &CancellationToken,
        _progress: &mut dyn FnMut(OperationProgress),
        _timings: Option<&mut RuntimeTimings>,
    ) -> Result<(), LauncherError> {
        Ok(())
    }

    fn load_state(&self) -> Result<Option<RuntimeState>, LauncherError> {
        let path = self.storage.wine_runtime_state();
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(LauncherError::of(FailureCode::Filesystem)),
        };
        let mut bytes = Vec::new();
        Read::by_ref(&mut file)
            .take(MAX_RUNTIME_STATE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        if bytes.len() as u64 > MAX_RUNTIME_STATE_BYTES {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        RuntimeState::from_json(&bytes).map(Some)
    }

    fn write_state(&self, state: &RuntimeState) -> Result<(), LauncherError> {
        let path = self.storage.wine_runtime_state();
        let parent = path
            .parent()
            .ok_or(LauncherError::of(FailureCode::UnsafePath))?
            .to_path_buf();
        let temporary_path = parent.join(format!(".runtime-state-{0}.tmp", unique_suffix()));
        let bytes =
            serde_json::to_vec(state).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        let mut file = private_create_new(&temporary_path)?;
        let result = (|| {
            file.write_all(&bytes)
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            file.flush()
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            file.sync_all()
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            drop(file);
            fs::rename(&temporary_path, &path)
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            sync_directory(&parent)
        })();
        if result.is_err() {
            let _ = fs::remove_file(temporary_path);
        }
        result
    }

    fn valid_runtime_tree(&self) -> bool {
        validate_runtime_tree_at(&self.storage.wine_runtime()).is_ok()
    }

    fn validate_storage(&self) -> Result<(), LauncherError> {
        self.storage
            .validate_for_selection()
            .map_err(|failure| match failure {
                PreferencesFailure::UnsafePath | PreferencesFailure::NonUnicodePath => {
                    LauncherError::of(FailureCode::UnsafePath)
                }
                PreferencesFailure::Permission | PreferencesFailure::Io => {
                    LauncherError::of(FailureCode::Filesystem)
                }
                PreferencesFailure::Malformed
                | PreferencesFailure::UnsupportedSchema(_)
                | PreferencesFailure::Oversized => LauncherError::of(FailureCode::UntrustedRelease),
            })
    }
}

fn download_verified_artifact(
    artifact: &Path,
    release: &RuntimeRelease,
    source: &dyn RuntimeArtifactSource,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(OperationProgress),
    mut timings: Option<&mut RuntimeTimings>,
) -> Result<(), LauncherError> {
    reject_runtime_artifact_symlink(artifact)?;
    let mut retained = fs::metadata(artifact)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    if retained > release.artifact_size() {
        fs::remove_file(artifact).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        retained = 0;
    }

    let mut hasher = Sha256::new();
    let digest_started = Instant::now();
    if retained > 0 {
        let mut existing =
            File::open(artifact).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        let mut completed = 0_u64;
        let mut buffer = [0_u8; 64 * 1024];
        while completed < retained {
            cancellation.check()?;
            let read = existing
                .read(&mut buffer)
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            if read == 0 {
                return Err(LauncherError::of(FailureCode::Filesystem));
            }
            completed += read as u64;
            hasher.update(&buffer[..read]);
            progress(OperationProgress {
                stage: ProgressStage::Download,
                completed,
                total: Some(release.artifact_size()),
            });
        }
    }
    if let Some(timings) = timings.as_mut() {
        timings.digest = digest_started.elapsed();
    }

    let download_started = Instant::now();
    if retained < release.artifact_size() {
        let mut options = OpenOptions::new();
        options.write(true).create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(STATE_FILE_MODE);
        }
        let mut file = options
            .open(artifact)
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        let mut sink = DigestWriter {
            inner: &mut file,
            hasher: &mut hasher,
        };
        source.download(
            release.artifact_url(),
            release.artifact_size(),
            retained,
            &mut sink,
            cancellation,
            progress,
        )?;
        file.flush()
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        file.sync_all()
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        retained = fs::metadata(artifact)
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?
            .len();
    }
    if let Some(timings) = timings.as_mut() {
        timings.download = download_started.elapsed();
    }
    cancellation.check()?;
    if retained != release.artifact_size()
        || hasher.finalize().as_slice() != release.artifact_sha256
    {
        fs::remove_file(artifact).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    progress(OperationProgress {
        stage: ProgressStage::VerifyArtifact,
        completed: release.artifact_size(),
        total: Some(release.artifact_size()),
    });
    Ok(())
}

struct DigestWriter<'a, W> {
    inner: &'a mut W,
    hasher: &'a mut Sha256,
}

impl<W: Write> Write for DigestWriter<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(bytes)?;
        self.hasher.update(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn reject_runtime_artifact_symlink(path: &Path) -> Result<(), LauncherError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(LauncherError::of(FailureCode::UnsafePath))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(LauncherError::of(FailureCode::Filesystem)),
    }
}

fn configure_step(
    progress: &mut dyn FnMut(OperationProgress),
    completed: u64,
    total: u64,
) -> Result<(), LauncherError> {
    progress(OperationProgress {
        stage: ProgressStage::Configure,
        completed,
        total: Some(total),
    });
    Ok(())
}

fn bootstrap_step(
    progress: &mut dyn FnMut(OperationProgress),
    completed: u64,
    total: u64,
) -> Result<(), LauncherError> {
    progress(OperationProgress {
        stage: ProgressStage::Bootstrap,
        completed,
        total: Some(total),
    });
    Ok(())
}

/// The uncompressed size of a single-member gzip stream, read from the ISIZE
/// field of its trailer (the last four bytes of the stream, little-endian,
/// total length mod 2^32). Exact for the standard `tar -czf` runtime artifact.
/// Returns `None` when the trailer is absent or unusable so extraction can fall
/// back to reporting no byte progress.
fn gzip_uncompressed_size(artifact: &Path) -> Option<u64> {
    use std::io::{Seek, SeekFrom};
    let mut file = File::open(artifact).ok()?;
    let length = file.metadata().ok()?.len();
    if length < 4 {
        return None;
    }
    file.seek(SeekFrom::End(-4)).ok()?;
    let mut trailer = [0_u8; 4];
    file.read_exact(&mut trailer).ok()?;
    let isize = u64::from(u32::from_le_bytes(trailer));
    (isize > 0 && isize < MAX_RUNTIME_EXTRACTED_BYTES).then_some(isize)
}

fn extract_archive(
    artifact: &Path,
    destination: &Path,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(OperationProgress),
) -> Result<(), LauncherError> {
    let file = File::open(artifact).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    let decoder = GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    let mut seen = BTreeSet::new();
    let mut entry_count = 0_usize;
    let mut extracted_bytes = 0_u64;
    let extract_total = gzip_uncompressed_size(artifact);
    let mut completed = 0_u64;
    let entries = archive
        .entries()
        .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    let mut symlink_targets = Vec::new();

    for entry in entries {
        cancellation.check()?;
        entry_count = entry_count
            .checked_add(1)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        if entry_count > MAX_RUNTIME_ENTRIES {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let mut entry = entry.map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        let path = entry
            .path()
            .map_err(|_| LauncherError::of(FailureCode::UnsafePath))?
            .into_owned();
        let target = match safe_archive_target(destination, &path) {
            Ok(target) => target,
            Err(error) => {
                log::warn!("rejecting runtime archive entry path={}", path.display());
                return Err(error);
            }
        };
        let entry_type = entry.header().entry_type();
        if let Some(total) = extract_total {
            let size = entry.header().size().unwrap_or(0);
            completed = completed
                .checked_add(512)
                .and_then(|value| value.checked_add(size.div_ceil(512).saturating_mul(512)))
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
            progress(OperationProgress {
                stage: ProgressStage::Extract,
                completed: completed.min(total),
                total: Some(total),
            });
        }
        if entry_type.is_dir() && target == destination {
            continue;
        }
        if entry_type.is_symlink() || entry_type.is_hard_link() {
            if entry_type.is_hard_link() {
                continue;
            }
            let link_name = entry
                .link_name()
                .map_err(|_| LauncherError::of(FailureCode::UnsafePath))?
                .ok_or(LauncherError::of(FailureCode::UnsafePath))?
                .into_owned();
            let resolved_target = match safe_symlink_target(destination, &target, &link_name) {
                Ok(target) => target,
                Err(error) => {
                    log::warn!(
                        "rejecting runtime archive symlink path={} target={}",
                        path.display(),
                        link_name.display()
                    );
                    return Err(error);
                }
            };
            if !seen.insert(target.clone()) {
                return Err(LauncherError::of(FailureCode::UnsafePath));
            }
            let parent = target
                .parent()
                .ok_or(LauncherError::of(FailureCode::UnsafePath))?;
            fs::create_dir_all(parent).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            ensure_no_symlink_ancestors(destination, &target)?;
            create_internal_symlink(&link_name, &target)?;
            symlink_targets.push(resolved_target);
            continue;
        }
        if !seen.insert(target.clone()) {
            return Err(LauncherError::of(FailureCode::UnsafePath));
        }
        ensure_no_symlink_ancestors(destination, &target)?;

        if entry_type.is_dir() {
            if target.exists() {
                return Err(LauncherError::of(FailureCode::UnsafePath));
            }
            fs::create_dir_all(&target).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            set_mode(
                &target,
                entry.header().mode().unwrap_or(RUNTIME_DIRECTORY_MODE),
            )?;
        } else if entry_type.is_file() {
            let size = entry
                .header()
                .size()
                .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
            extracted_bytes = extracted_bytes
                .checked_add(size)
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
            if extracted_bytes > MAX_RUNTIME_EXTRACTED_BYTES {
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
            let parent = target
                .parent()
                .ok_or(LauncherError::of(FailureCode::UnsafePath))?;
            fs::create_dir_all(parent).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            ensure_no_symlink_ancestors(destination, &target)?;
            let mut output = private_create_new(&target)?;
            copy_archive_file(&mut entry, &mut output, cancellation)?;
            output
                .flush()
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            #[cfg(not(target_os = "linux"))]
            output
                .sync_all()
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            drop(output);
            set_mode(
                &target,
                entry.header().mode().unwrap_or(RUNTIME_DIRECTORY_MODE),
            )?;
        } else {
            log::warn!(
                "rejecting runtime archive special entry path={} type={:?}",
                path.display(),
                entry_type
            );
            return Err(LauncherError::of(FailureCode::UnsafePath));
        }
    }
    for target in symlink_targets {
        if let Err(error) = resolve_internal_path(destination, &target) {
            log::warn!(
                "rejecting runtime archive broken internal symlink target={}",
                target.display()
            );
            return Err(error);
        }
    }
    #[cfg(target_os = "linux")]
    sync_filesystem(destination)?;
    Ok(())
}

fn copy_archive_file(
    input: &mut impl Read,
    output: &mut impl Write,
    cancellation: &CancellationToken,
) -> Result<(), LauncherError> {
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        cancellation.check()?;
        let read = input
            .read(&mut buffer)
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        if read == 0 {
            return Ok(());
        }
        output
            .write_all(&buffer[..read])
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    }
}

fn validate_runtime_tree_at(runtime: &Path) -> Result<(), LauncherError> {
    if !is_directory(runtime) {
        return Err(LauncherError::of(FailureCode::RuntimeUnavailable));
    }
    let bin = runtime.join("bin");
    if !is_directory(&bin) {
        return Err(LauncherError::of(FailureCode::RuntimeUnavailable));
    }
    for executable in ["wine", "wineserver"] {
        let path = bin.join(executable);
        if !is_internal_regular_file(runtime, &path) {
            return Err(LauncherError::of(FailureCode::RuntimeUnavailable));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path)
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?
                .permissions()
                .mode();
            if mode & 0o111 == 0 {
                return Err(LauncherError::of(FailureCode::RuntimeUnavailable));
            }
        }
    }
    Ok(())
}

fn safe_archive_target(destination: &Path, path: &Path) -> Result<PathBuf, LauncherError> {
    if path.as_os_str().is_empty() {
        return Err(LauncherError::of(FailureCode::UnsafePath));
    }
    let mut target = destination.to_path_buf();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(name) => target.push(name),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(LauncherError::of(FailureCode::UnsafePath));
            }
        }
    }
    if !target.starts_with(destination) {
        return Err(LauncherError::of(FailureCode::UnsafePath));
    }
    Ok(target)
}

fn safe_symlink_target(
    destination: &Path,
    link_path: &Path,
    link_name: &Path,
) -> Result<PathBuf, LauncherError> {
    if link_name.is_absolute()
        || link_name
            .components()
            .any(|component| matches!(component, Component::Prefix(_)))
    {
        return Err(LauncherError::of(FailureCode::UnsafePath));
    }
    let mut resolved = link_path
        .parent()
        .ok_or(LauncherError::of(FailureCode::UnsafePath))?
        .to_path_buf();
    for component in link_name.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(name) => resolved.push(name),
            Component::ParentDir => {
                if !resolved.pop() || !resolved.starts_with(destination) {
                    return Err(LauncherError::of(FailureCode::UnsafePath));
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(LauncherError::of(FailureCode::UnsafePath));
            }
        }
    }
    if resolved.starts_with(destination) {
        Ok(resolved)
    } else {
        Err(LauncherError::of(FailureCode::UnsafePath))
    }
}

fn create_internal_symlink(link_name: &Path, target: &Path) -> Result<(), LauncherError> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(link_name, target)
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(link_name, target)
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (link_name, target);
        Err(LauncherError::of(FailureCode::RuntimeUnavailable))
    }
}

fn resolve_internal_path(destination: &Path, path: &Path) -> Result<PathBuf, LauncherError> {
    let mut current = path.to_path_buf();
    for _ in 0..64 {
        let metadata = fs::symlink_metadata(&current)
            .map_err(|_| LauncherError::of(FailureCode::UnsafePath))?;
        if !metadata.file_type().is_symlink() {
            return Ok(current);
        }
        let link_name =
            fs::read_link(&current).map_err(|_| LauncherError::of(FailureCode::UnsafePath))?;
        current = safe_symlink_target(destination, &current, &link_name)?;
    }
    Err(LauncherError::of(FailureCode::UnsafePath))
}

fn is_internal_regular_file(destination: &Path, path: &Path) -> bool {
    resolve_internal_path(destination, path)
        .ok()
        .and_then(|resolved| fs::metadata(resolved).ok())
        .is_some_and(|metadata| metadata.is_file())
}

fn ensure_no_symlink_ancestors(destination: &Path, target: &Path) -> Result<(), LauncherError> {
    let relative = target
        .strip_prefix(destination)
        .map_err(|_| LauncherError::of(FailureCode::UnsafePath))?;
    let mut current = destination.to_path_buf();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(LauncherError::of(FailureCode::UnsafePath));
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(LauncherError::of(FailureCode::UnsafePath));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(_) => return Err(LauncherError::of(FailureCode::Filesystem)),
        }
    }
    Ok(())
}

fn ensure_directory(path: &Path) -> Result<(), LauncherError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            Err(LauncherError::of(FailureCode::UnsafePath))
        }
        Ok(_) => {
            set_mode(path, RUNTIME_DIRECTORY_MODE)?;
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(path).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            set_mode(path, RUNTIME_DIRECTORY_MODE)
        }
        Err(_) => Err(LauncherError::of(FailureCode::Filesystem)),
    }
}

#[cfg(target_os = "linux")]
fn ensure_prefix_directory(path: &Path) -> Result<(), LauncherError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            Err(LauncherError::of(FailureCode::UnsafePath))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(path).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            set_mode(path, 0o700)
        }
        Err(_) => Err(LauncherError::of(FailureCode::Filesystem)),
    }
}

/// Runs wineboot, then waits for the prefix's wineserver (and the Wine services it
/// keeps alive) to exit, so a launch right after preparation does not find the
/// prefix still in use. Both commands share one Wine environment.
#[cfg(target_os = "linux")]
const WINEBOOT_AND_WAIT: &str = r#""$1" wineboot -u; status=$?; "$2" -w; exit $status"#;

#[cfg(target_os = "linux")]
fn prefix_bootstrap_command(wine: &Path, prefix: &Path) -> std::process::Command {
    let mut command = Command::new(crate::platform::wine_shell());
    command
        .args(["-c", WINEBOOT_AND_WAIT, "sh"])
        .arg(wine)
        .arg(wine.with_file_name("wineserver"))
        // Prefix setup is shared by Live and PBE; neither install is required.
        .current_dir(prefix)
        .env("WINEPREFIX", prefix)
        .env("WINEDEBUG", "-all")
        .env("WINEDLLOVERRIDES", "mscoree,mshtml=")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

#[cfg(target_os = "linux")]
fn prefix_is_ready(prefix: &Path) -> bool {
    is_directory(prefix)
        && is_directory(&prefix.join("drive_c"))
        && fs::symlink_metadata(prefix.join("system.reg"))
            .is_ok_and(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
        && expected_drive_link(&prefix.join("dosdevices/c:"), Path::new("../drive_c"))
        && expected_drive_link(&prefix.join("dosdevices/z:"), Path::new("/"))
}

/// Shader cache directories referenced by `DXVK_STATE_CACHE_PATH` and
/// `VKD3D_SHADER_CACHE_PATH` on Linux launches. vkd3d-proton does not create a
/// missing cache parent directory, so ensure both exist inside the prefix.
#[cfg(target_os = "linux")]
const SHADER_CACHE_DIRECTORIES: &[&str] = &["dxvk-cache", "vkd3d-cache"];

#[cfg(target_os = "linux")]
fn ensure_shader_cache_directories(prefix: &Path) -> Result<(), LauncherError> {
    for name in SHADER_CACHE_DIRECTORIES {
        ensure_prefix_directory(&prefix.join(name))?;
    }
    Ok(())
}

/// x64 graphics DLLs installed into `drive_c/windows/system32`, matching the
/// validated prefix recipe from the Linux launch findings.
#[cfg(target_os = "linux")]
const SYSTEM32_DXVK_X64: &[&str] = &["d3d9.dll", "d3d10core.dll", "d3d11.dll", "dxgi.dll"];
#[cfg(target_os = "linux")]
const SYSTEM32_VKD3D_X64: &[&str] = &["d3d12.dll", "d3d12core.dll"];
/// x86 graphics DLLs installed into `drive_c/windows/syswow64` (DXVK only).
#[cfg(target_os = "linux")]
const SYSWOW64_DXVK_X86: &[&str] = &["d3d9.dll", "d3d10core.dll", "d3d11.dll", "dxgi.dll"];

#[cfg(target_os = "linux")]
fn graphics_payload_installed(runtime: &Path, prefix: &Path) -> bool {
    let system32 = prefix.join("drive_c/windows/system32");
    let syswow64 = prefix.join("drive_c/windows/syswow64");
    SYSTEM32_DXVK_X64.iter().all(|name| {
        payload_file_matches(
            &runtime.join("share/dxvk/x64").join(name),
            &system32.join(name),
        )
    }) && SYSTEM32_VKD3D_X64.iter().all(|name| {
        payload_file_matches(
            &runtime.join("share/vkd3d-proton/x64").join(name),
            &system32.join(name),
        )
    }) && SYSWOW64_DXVK_X86.iter().all(|name| {
        payload_file_matches(
            &runtime.join("share/dxvk/x32").join(name),
            &syswow64.join(name),
        )
    })
}

/// The destination DLL matches the managed runtime's payload byte-for-byte.
#[cfg(target_os = "linux")]
fn payload_file_matches(source: &Path, destination: &Path) -> bool {
    let (Ok(mut source), Ok(mut destination)) = (File::open(source), File::open(destination))
    else {
        return false;
    };
    let Ok(source_metadata) = source.metadata() else {
        return false;
    };
    let Ok(destination_metadata) = destination.metadata() else {
        return false;
    };
    if !source_metadata.is_file() || !destination_metadata.is_file() {
        return false;
    }
    if source_metadata.len() != destination_metadata.len() {
        return false;
    }
    let mut source_buffer = [0_u8; 64 * 1024];
    let mut destination_buffer = [0_u8; 64 * 1024];
    loop {
        let source_read = source.read(&mut source_buffer).map_err(|_| ()).ok();
        let destination_read = destination
            .read(&mut destination_buffer)
            .map_err(|_| ())
            .ok();
        let (Some(source_read), Some(destination_read)) = (source_read, destination_read) else {
            return false;
        };
        if source_read != destination_read {
            return false;
        }
        if source_read == 0 {
            return true;
        }
        if source_buffer[..source_read] != destination_buffer[..destination_read] {
            return false;
        }
    }
}

#[cfg(target_os = "linux")]
fn install_graphics_payload(runtime: &Path, prefix: &Path) -> Result<(), LauncherError> {
    let system32 = prefix.join("drive_c/windows/system32");
    let syswow64 = prefix.join("drive_c/windows/syswow64");
    ensure_payload_directory(&system32)?;
    ensure_payload_directory(&syswow64)?;
    for name in SYSTEM32_DXVK_X64 {
        install_payload_file(
            &runtime.join("share/dxvk/x64").join(name),
            &system32.join(name),
        )?;
    }
    for name in SYSTEM32_VKD3D_X64 {
        install_payload_file(
            &runtime.join("share/vkd3d-proton/x64").join(name),
            &system32.join(name),
        )?;
    }
    for name in SYSWOW64_DXVK_X86 {
        install_payload_file(
            &runtime.join("share/dxvk/x32").join(name),
            &syswow64.join(name),
        )?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn ensure_payload_directory(path: &Path) -> Result<(), LauncherError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            Err(LauncherError::of(FailureCode::UnsafePath))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(path).map_err(|_| LauncherError::of(FailureCode::Filesystem))
        }
        Err(_) => Err(LauncherError::of(FailureCode::Filesystem)),
    }
}

#[cfg(target_os = "linux")]
fn install_payload_file(source: &Path, destination: &Path) -> Result<(), LauncherError> {
    if payload_file_matches(source, destination) {
        return Ok(());
    }
    reflink_or_copy(source, destination)?;
    payload_file_matches(source, destination)
        .then_some(())
        .ok_or(LauncherError::of(FailureCode::Filesystem))
}

/// Copy a graphics payload file, preferring a same-filesystem reflink (FICLONE)
/// and falling back to a plain copy when the filesystem does not support it.
#[cfg(target_os = "linux")]
fn reflink_or_copy(source: &Path, destination: &Path) -> Result<(), LauncherError> {
    use std::os::fd::AsRawFd;

    const FICLONE: libc::c_ulong = 0x4004_9409;
    let source_metadata =
        fs::metadata(source).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    let input = File::open(source).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    if let Ok(output) = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
    {
        let cloned = unsafe { libc::ioctl(output.as_raw_fd(), FICLONE, input.as_raw_fd()) } == 0;
        drop(output);
        if cloned && fs::set_permissions(destination, source_metadata.permissions()).is_ok() {
            return Ok(());
        }
        let _ = fs::remove_file(destination);
    }
    fs::copy(source, destination).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn ensure_drive_link_support(prefix: &Path) -> Result<(), LauncherError> {
    let dosdevices = prefix.join("dosdevices");
    match fs::symlink_metadata(&dosdevices) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(LauncherError::of(FailureCode::UnsafePath));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(&dosdevices).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        }
        Err(_) => return Err(LauncherError::of(FailureCode::Filesystem)),
    }
    let probe = dosdevices.join(format!(".spatula-drive-probe-{}:", unique_suffix()));
    std::os::unix::fs::symlink(prefix.join("drive_c"), &probe)
        .map_err(|_| LauncherError::of(FailureCode::UnsafePath))?;
    fs::remove_file(probe).map_err(|_| LauncherError::of(FailureCode::Filesystem))
}

#[cfg(target_os = "linux")]
fn ensure_drive_links(prefix: &Path) -> Result<(), LauncherError> {
    let dosdevices = prefix.join("dosdevices");
    ensure_drive_link(&dosdevices.join("c:"), Path::new("../drive_c"))?;
    ensure_drive_link(&dosdevices.join("z:"), Path::new("/"))
}

#[cfg(target_os = "linux")]
fn ensure_drive_link(path: &Path, target: &Path) -> Result<(), LauncherError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            if fs::read_link(path).map_err(|_| LauncherError::of(FailureCode::UnsafePath))?
                == target
            {
                Ok(())
            } else {
                Err(LauncherError::of(FailureCode::UnsafePath))
            }
        }
        Ok(_) => Err(LauncherError::of(FailureCode::UnsafePath)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            std::os::unix::fs::symlink(target, path)
                .map_err(|_| LauncherError::of(FailureCode::UnsafePath))
        }
        Err(_) => Err(LauncherError::of(FailureCode::Filesystem)),
    }
}

#[cfg(target_os = "linux")]
fn expected_drive_link(path: &Path, target: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| {
        metadata.file_type().is_symlink()
            && fs::read_link(path).is_ok_and(|actual| actual == target)
    })
}

fn private_create_new(path: &Path) -> Result<File, LauncherError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(STATE_FILE_MODE);
    }
    options
        .open(path)
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))
}

fn is_directory(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
}

fn set_mode(path: &Path, mode: u32) -> Result<(), LauncherError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o777))
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Ok(())
    }
}

fn sync_directory(path: &Path) -> Result<(), LauncherError> {
    #[cfg(unix)]
    {
        File::open(path)
            .and_then(|directory| directory.sync_all())
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// Flush the staged runtime tree to disk with a single filesystem-wide sync
/// instead of one fsync per extracted file. The staged tree must be durable
/// before it is renamed into place, and a single `syncfs` provides that
/// barrier; per-file fsync dominates extraction wall time on spinning media.
#[cfg(target_os = "linux")]
fn sync_filesystem(path: &Path) -> Result<(), LauncherError> {
    use std::os::fd::AsRawFd;
    let file = File::open(path).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    let synced = unsafe { libc::syncfs(file.as_raw_fd()) } == 0;
    if synced {
        Ok(())
    } else {
        Err(LauncherError::of(FailureCode::Filesystem))
    }
}

fn validate_identity(value: &str, maximum: usize) -> Result<(), LauncherError> {
    if value.is_empty()
        || value.len() > maximum
        || value.bytes().any(|byte| byte.is_ascii_control())
        || value.contains('/')
        || value.contains('\\')
    {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    Ok(())
}

fn validate_asset_name(value: &str) -> Result<(), LauncherError> {
    if value.is_empty()
        || value.len() > MAX_RUNTIME_ID_LENGTH
        || value.bytes().any(|byte| byte.is_ascii_control())
        || value.contains('/')
        || value.contains('\\')
    {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    Ok(())
}

fn validate_runtime_url(url: &Url) -> Result<(), LauncherError> {
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || !matches!(url.port(), None | Some(443))
        || url.fragment().is_some()
    {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    Ok(())
}

fn parse_digest(value: &str) -> Result<[u8; 32], LauncherError> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let mut digest = [0_u8; 32];
    for (index, slot) in digest.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    }
    Ok(digest)
}

fn hex_digest(digest: &[u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unique_suffix() -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let counter = UNIQUE_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{}-{timestamp}-{counter}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    use tempfile::TempDir;

    #[cfg(target_os = "linux")]
    #[test]
    fn prefix_bootstrap_does_not_require_a_pbe_install() {
        let root = TempDir::new().unwrap();
        let prefix = root.path().join("wine/prefix");
        fs::create_dir_all(&prefix).unwrap();
        let wine = root.path().join("wine/runtime/bin/wine");
        let command = prefix_bootstrap_command(&wine, &prefix);
        assert_eq!(command.get_current_dir(), Some(prefix.as_path()));
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(command.get_program(), crate::platform::wine_shell());
        assert_eq!(args.len(), 5);
        assert_eq!(
            args[..3],
            ["-c", WINEBOOT_AND_WAIT, "sh"].map(std::ffi::OsStr::new)
        );
        assert_eq!(args[3], wine.as_os_str());
        assert_eq!(
            args[4],
            root.path().join("wine/runtime/bin/wineserver").as_os_str()
        );
        assert!(!root.path().join("installs/pbe").exists());
        assert!(
            command
                .get_envs()
                .any(|(key, value)| { key == "WINEPREFIX" && value == Some(prefix.as_os_str()) })
        );
    }

    struct MemorySource {
        bytes: Vec<u8>,
    }

    impl RuntimeArtifactSource for MemorySource {
        fn download(
            &self,
            _url: &Url,
            _expected_size: u64,
            start: u64,
            sink: &mut dyn Write,
            cancellation: &CancellationToken,
            progress: &mut dyn FnMut(OperationProgress),
        ) -> Result<(), LauncherError> {
            cancellation.check()?;
            let start = usize::try_from(start)
                .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
            sink.write_all(
                self.bytes
                    .get(start..)
                    .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?,
            )
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            progress(OperationProgress {
                stage: ProgressStage::Download,
                completed: self.bytes.len() as u64,
                total: Some(self.bytes.len() as u64),
            });
            Ok(())
        }
    }

    struct MemoryReleaseSource {
        release: RuntimeRelease,
    }

    impl RuntimeReleaseSource for MemoryReleaseSource {
        fn latest(
            &self,
            cancellation: &CancellationToken,
        ) -> Result<RuntimeRelease, LauncherError> {
            cancellation.check()?;
            Ok(self.release.clone())
        }
    }

    fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let output = Vec::new();
        let encoder = flate2::write::GzEncoder::new(output, flate2::Compression::fast());
        let mut builder = tar::Builder::new(encoder);
        for (path, contents) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, *path, Cursor::new(*contents))
                .unwrap();
        }
        let encoder = builder.into_inner().unwrap();
        encoder.finish().unwrap()
    }

    fn raw_archive(path: &[u8], contents: &[u8]) -> Vec<u8> {
        let mut header = [0_u8; 512];
        header[..path.len()].copy_from_slice(path);
        header[156] = b'0';
        write_octal(&mut header[100..108], 0o755);
        write_octal(&mut header[124..136], contents.len() as u64);
        header[148..156].fill(b' ');
        let checksum: u64 = header.iter().map(|byte| u64::from(*byte)).sum();
        let checksum_text = format!("{checksum:06o}\0 ");
        header[148..156].copy_from_slice(checksum_text.as_bytes());

        let mut tar = Vec::from(header);
        tar.extend_from_slice(contents);
        tar.resize(tar.len().div_ceil(512) * 512, 0);
        tar.resize(tar.len() + 1024, 0);
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&tar).unwrap();
        encoder.finish().unwrap()
    }

    fn symlink_archive() -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        header.set_mode(0o755);
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_cksum();
        builder
            .append_link(&mut header, "lib/wine-link", "../bin/wine")
            .unwrap();
        for (path, contents) in [
            ("bin/wine", b"wine".as_slice()),
            ("bin/wineserver", b"server".as_slice()),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder
                .append_data(&mut header, path, Cursor::new(contents))
                .unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    fn write_octal(destination: &mut [u8], value: u64) {
        let text = format!("{value:o}");
        let start = destination.len() - text.len() - 1;
        destination[start..start + text.len()].copy_from_slice(text.as_bytes());
        destination[destination.len() - 1] = 0;
    }

    fn release(bytes: &[u8]) -> RuntimeRelease {
        let digest = Sha256::digest(bytes);
        let mut digest_bytes = [0_u8; 32];
        digest_bytes.copy_from_slice(&digest);
        RuntimeRelease::new(
            "wine-11.4",
            "11.4",
            "https://releases.example.test/wine.tar.gz",
            bytes.len() as u64,
            hex_digest(&digest_bytes),
        )
        .unwrap()
    }

    fn manager() -> (TempDir, RuntimeManager) {
        let temporary = TempDir::new().unwrap();
        let storage = StorageLayout::new(temporary.path().join("data")).unwrap();
        let manager = RuntimeManager::new(storage);
        (temporary, manager)
    }

    #[test]
    fn installs_verified_runtime_atomically() {
        let archive = archive(&[("bin/wine", b"wine"), ("bin/wineserver", b"server")]);
        let release = release(&archive);
        let (_temporary, manager) = manager();
        let source = MemorySource { bytes: archive };
        let cancellation = CancellationToken::new();

        let state = manager
            .install(&release, &source, &cancellation, &mut |_| {}, None)
            .unwrap();

        assert_eq!(state.release_id(), "wine-11.4");
        assert!(manager.wine_binary().unwrap().is_file());
        assert!(matches!(
            manager.status(None).unwrap(),
            RuntimeStatus::Ready(_)
        ));
    }

    #[test]
    fn resumes_a_digest_addressed_runtime_partial() {
        struct ResumeSource {
            bytes: Vec<u8>,
            observed_start: AtomicU64,
        }

        impl RuntimeArtifactSource for ResumeSource {
            fn download(
                &self,
                _url: &Url,
                _expected_size: u64,
                start: u64,
                sink: &mut dyn Write,
                _cancellation: &CancellationToken,
                _progress: &mut dyn FnMut(OperationProgress),
            ) -> Result<(), LauncherError> {
                self.observed_start.store(start, Ordering::SeqCst);
                sink.write_all(&self.bytes[start as usize..])
                    .map_err(|_| LauncherError::of(FailureCode::Filesystem))
            }
        }

        let archive = archive(&[("bin/wine", b"wine"), ("bin/wineserver", b"server")]);
        let release = release(&archive);
        let (_temporary, manager) = manager();
        fs::create_dir_all(manager.storage.wine()).unwrap();
        let retained = archive.len() / 2;
        let artifact = manager.storage.wine().join(format!(
            ".runtime-{}.tar.gz.part",
            release.artifact_sha256()
        ));
        fs::write(&artifact, &archive[..retained]).unwrap();
        let source = ResumeSource {
            bytes: archive,
            observed_start: AtomicU64::new(0),
        };

        manager
            .install(
                &release,
                &source,
                &CancellationToken::new(),
                &mut |_| {},
                None,
            )
            .unwrap();

        assert_eq!(
            source.observed_start.load(Ordering::SeqCst),
            retained as u64
        );
        assert!(!artifact.exists());
        assert!(manager.wine_binary().unwrap().is_file());
    }

    #[test]
    fn gzip_trailer_reports_the_decompressed_size() {
        let archive = archive(&[("bin/wine", b"wine"), ("bin/wineserver", b"server")]);
        let temporary = TempDir::new().unwrap();
        let artifact = temporary.path().join("runtime.tar.gz");
        fs::write(&artifact, &archive).unwrap();

        let mut decoder = GzDecoder::new(File::open(&artifact).unwrap());
        let mut decompressed = Vec::new();
        decoder.read_to_end(&mut decompressed).unwrap();

        assert_eq!(
            gzip_uncompressed_size(&artifact),
            Some(decompressed.len() as u64)
        );
    }

    #[test]
    fn install_emits_extract_and_configure_progress() {
        let archive = archive(&[("bin/wine", b"wine"), ("bin/wineserver", b"server")]);
        let release = release(&archive);
        let (_temporary, manager) = manager();
        let source = MemorySource { bytes: archive };
        let mut seen = Vec::new();

        manager
            .install(
                &release,
                &source,
                &CancellationToken::new(),
                &mut |event| seen.push(event),
                None,
            )
            .unwrap();

        let extract = seen
            .iter()
            .find(|event| event.stage == ProgressStage::Extract)
            .expect("extraction reports progress");
        let total = extract.total.expect("extraction carries a total");
        assert!(extract.completed > 0);
        assert!(extract.completed <= total);
        assert!(seen.iter().any(|event| {
            event.stage == ProgressStage::Configure
                && event.completed == 5
                && event.total == Some(5)
        }));
    }

    #[test]
    fn ensure_latest_discovers_and_installs_a_missing_runtime() {
        let archive = archive(&[("bin/wine", b"wine"), ("bin/wineserver", b"server")]);
        let release = release(&archive);
        let (_temporary, manager) = manager();
        let source = MemorySource { bytes: archive };
        let release_source = MemoryReleaseSource {
            release: release.clone(),
        };

        manager
            .ensure_latest(
                &release_source,
                &source,
                &CancellationToken::new(),
                &mut |_| {},
                None,
            )
            .unwrap();

        assert!(matches!(
            manager.status(Some(&release)).unwrap(),
            RuntimeStatus::Ready(_)
        ));
    }

    #[test]
    fn records_runtime_substage_timings() {
        let archive = archive(&[("bin/wine", b"wine"), ("bin/wineserver", b"server")]);
        let release = release(&archive);
        let (_temporary, manager) = manager();
        let source = MemorySource { bytes: archive };
        let release_source = MemoryReleaseSource {
            release: release.clone(),
        };
        let mut timings = RuntimeTimings::default();

        manager
            .ensure_latest(
                &release_source,
                &source,
                &CancellationToken::new(),
                &mut |_| {},
                Some(&mut timings),
            )
            .unwrap();

        assert!(timings.resolve > Duration::ZERO);
        assert!(timings.download > Duration::ZERO);
        assert!(timings.extract > Duration::ZERO);
        assert!(timings.validate > Duration::ZERO);
        assert!(timings.promote > Duration::ZERO);
        assert_eq!(timings.wineboot, Duration::ZERO);
        assert_eq!(timings.graphics, Duration::ZERO);
        assert!(timings.total() >= timings.resolve + timings.download);
    }

    #[test]
    fn github_release_parser_requires_one_archive_and_matching_checksum() {
        let metadata = br#"{
            "tag_name":"wine-11.4",
            "assets":[
                {"name":"wine.tar.gz","browser_download_url":"https://github.com/example/wine.tar.gz","size":42},
                {"name":"wine.tar.gz.sha256","browser_download_url":"https://github.com/example/wine.tar.gz.sha256","size":80}
            ]
        }"#;
        let candidate = parse_github_latest_release(metadata).unwrap();
        let digest = "0000000000000000000000000000000000000000000000000000000000000000";
        let release = candidate
            .resolve_checksum(format!("{digest}  wine.tar.gz\n").as_bytes())
            .unwrap();
        assert_eq!(release.release_id(), "wine-11.4");
        assert_eq!(release.artifact_size(), 42);

        assert_eq!(
            candidate.resolve_checksum(format!("{digest}  other.tar.gz\n").as_bytes()),
            Err(LauncherError::of(FailureCode::UntrustedRelease))
        );
    }

    #[test]
    fn runtime_revision_is_not_mistaken_for_the_installed_upstream_version() {
        let metadata = br#"{
            "tag_name":"wine-11.15-r1",
            "assets":[
                {"name":"wine-11.15-r1-x86_64-linux.tar.gz","browser_download_url":"https://github.com/example/wine-11.15-r1-x86_64-linux.tar.gz","size":42},
                {"name":"wine-11.15-r1-x86_64-linux.tar.gz.sha256","browser_download_url":"https://github.com/example/wine-11.15-r1-x86_64-linux.tar.gz.sha256","size":120}
            ]
        }"#;
        let digest = "0000000000000000000000000000000000000000000000000000000000000000";
        let revised = parse_github_latest_release(metadata)
            .unwrap()
            .resolve_checksum(format!("{digest}  wine-11.15-r1-x86_64-linux.tar.gz\n").as_bytes())
            .unwrap();
        let upstream = RuntimeRelease::new(
            "wine-11.15",
            "wine-11.15",
            "https://github.com/example/wine.tar.gz",
            42,
            digest,
        )
        .unwrap();

        assert_eq!(revised.release_id(), "wine-11.15-r1");
        assert_eq!(revised.version(), "wine-11.15-r1");
        assert!(!RuntimeState::from_release(&upstream).matches_release(&revised));
        assert!(RuntimeState::from_release(&revised).matches_release(&revised));
    }

    #[test]
    fn digest_failure_leaves_no_runtime() {
        let archive = archive(&[("bin/wine", b"wine"), ("bin/wineserver", b"server")]);
        let mut release = release(&archive);
        release.artifact_sha256 = [0xaa; 32];
        let (_temporary, manager) = manager();
        let source = MemorySource { bytes: archive };

        assert_eq!(
            manager.install(
                &release,
                &source,
                &CancellationToken::new(),
                &mut |_| {},
                None
            ),
            Err(LauncherError::of(FailureCode::UntrustedRelease))
        );
        assert!(matches!(
            manager.status(None).unwrap(),
            RuntimeStatus::Missing
        ));
        assert!(fs::read_dir(manager.storage.wine()).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tar.gz.part")
        }));
    }

    #[test]
    fn traversal_entry_is_rejected_before_writing_outside_staging() {
        let archive = raw_archive(b"../escape", b"nope");
        let release = release(&archive);
        let (temporary, manager) = manager();
        let source = MemorySource { bytes: archive };
        let destination = temporary.path().join("staging");
        fs::create_dir(&destination).unwrap();
        assert_eq!(
            safe_archive_target(&destination, Path::new("../escape")),
            Err(LauncherError::of(FailureCode::UnsafePath))
        );

        assert!(matches!(
            manager.install(
                &release,
                &source,
                &CancellationToken::new(),
                &mut |_| {},
                None
            ),
            Err(failure)
                if matches!(
                    failure.classification(),
                    FailureCode::UnsafePath | FailureCode::UntrustedRelease
                )
        ));
        assert!(!temporary.path().join("escape").exists());
        assert!(matches!(
            manager.status(None).unwrap(),
            RuntimeStatus::Missing
        ));
    }

    #[test]
    fn state_rejects_unknown_fields_and_noncanonical_digest() {
        assert_eq!(
            RuntimeState::from_json(
                br#"{"release_id":"r","version":"v","artifact_sha256":"0000000000000000000000000000000000000000000000000000000000000000","extra":true}"#,
            ),
            Err(LauncherError::of(FailureCode::UntrustedRelease))
        );
        assert_eq!(
            RuntimeState::from_json(
                br#"{"release_id":"r","version":"v","artifact_sha256":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}"#,
            ),
            Err(LauncherError::of(FailureCode::UntrustedRelease))
        );
    }

    #[test]
    fn symlink_entry_is_not_materialized() {
        let archive = symlink_archive();
        let release = release(&archive);
        let (_temporary, manager) = manager();
        let source = MemorySource { bytes: archive };

        manager
            .install(
                &release,
                &source,
                &CancellationToken::new(),
                &mut |_| {},
                None,
            )
            .unwrap();
        assert!(
            fs::metadata(manager.wine_binary().unwrap())
                .unwrap()
                .is_file()
        );
        assert!(
            fs::symlink_metadata(manager.storage.wine_runtime().join("lib/wine-link"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(matches!(
            manager.status(None).unwrap(),
            RuntimeStatus::Ready(_)
        ));
    }

    #[test]
    fn cancellation_prevents_download() {
        let archive = archive(&[("bin/wine", b"wine"), ("bin/wineserver", b"server")]);
        let release = release(&archive);
        let (_temporary, manager) = manager();
        let source = MemorySource { bytes: archive };
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        assert_eq!(
            manager.install(&release, &source, &cancellation, &mut |_| {}, None),
            Err(LauncherError::of(FailureCode::Cancelled))
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn payload_match_compares_bytes_not_just_length() {
        let temporary = TempDir::new().unwrap();
        let source = temporary.path().join("source.dll");
        let destination = temporary.path().join("destination.dll");
        fs::write(&source, b"AAAA").unwrap();
        fs::write(&destination, b"BBBB").unwrap();
        assert!(!payload_file_matches(&source, &destination));
        fs::write(&destination, b"AAAA").unwrap();
        assert!(payload_file_matches(&source, &destination));
        assert!(!payload_file_matches(
            &source,
            &temporary.path().join("missing.dll")
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn payload_install_writes_and_verifies_destination() {
        let temporary = TempDir::new().unwrap();
        let source = temporary.path().join("source.dll");
        let destination = temporary.path().join("destination.dll");
        fs::write(&source, b"payload-bytes").unwrap();

        install_payload_file(&source, &destination).unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"payload-bytes");
        assert!(payload_file_matches(&source, &destination));

        fs::write(&destination, b"stale").unwrap();
        install_payload_file(&source, &destination).unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"payload-bytes");

        install_payload_file(&source, &destination).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ensure_prefix_creates_shader_cache_directories_for_ready_prefix() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let (_temporary, manager) = manager();
        let runtime = manager.storage.wine_runtime();
        let prefix = manager.storage.wine_prefix();

        for name in SYSTEM32_DXVK_X64 {
            let path = runtime.join("share/dxvk/x64").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, name.as_bytes()).unwrap();
        }
        for name in SYSTEM32_VKD3D_X64 {
            let path = runtime.join("share/vkd3d-proton/x64").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, name.as_bytes()).unwrap();
        }
        for name in SYSWOW64_DXVK_X86 {
            let path = runtime.join("share/dxvk/x32").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, name.as_bytes()).unwrap();
        }

        fs::create_dir_all(prefix.join("drive_c")).unwrap();
        fs::create_dir_all(prefix.join("dosdevices")).unwrap();
        fs::write(prefix.join("system.reg"), b"reg").unwrap();
        symlink("../drive_c", prefix.join("dosdevices/c:")).unwrap();
        symlink("/", prefix.join("dosdevices/z:")).unwrap();
        install_graphics_payload(&runtime, &prefix).unwrap();

        assert!(!prefix.join("dxvk-cache").exists());
        assert!(!prefix.join("vkd3d-cache").exists());

        manager
            .ensure_prefix(&CancellationToken::new(), &mut |_| {}, None)
            .unwrap();

        for name in SHADER_CACHE_DIRECTORIES {
            let cache_dir = prefix.join(name);
            let metadata = fs::symlink_metadata(&cache_dir).unwrap();
            assert!(metadata.is_dir());
            assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ensure_shader_cache_directories_rejects_symlinks_and_files() {
        use std::os::unix::fs::symlink;

        let temporary = TempDir::new().unwrap();
        let file_prefix = temporary.path().join("file-prefix");
        fs::create_dir_all(&file_prefix).unwrap();
        fs::write(file_prefix.join("dxvk-cache"), b"not-a-dir").unwrap();
        assert_eq!(
            ensure_shader_cache_directories(&file_prefix),
            Err(LauncherError::of(FailureCode::UnsafePath))
        );

        let symlink_prefix = temporary.path().join("symlink-prefix");
        let outside = temporary.path().join("outside");
        fs::create_dir_all(&symlink_prefix).unwrap();
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, symlink_prefix.join("vkd3d-cache")).unwrap();
        assert_eq!(
            ensure_shader_cache_directories(&symlink_prefix),
            Err(LauncherError::of(FailureCode::UnsafePath))
        );
    }
}
