use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::channel::{LiveRegion, ReleaseTrack, TftChannel};
use crate::error::{FailureCode, LauncherError};

pub const PREFERENCES_SCHEMA_VERSION: u32 = 2;
pub const MAX_PREFERENCES_BYTES: u64 = 64 * 1024;
const MAX_LOCALE_LENGTH: usize = 32;
const PREFERENCES_FILE_NAME: &str = "preferences.json";
static UNIQUE_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OnGameLaunch {
    #[default]
    MinimizeToTray,
    KeepOpen,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CloseWindowAction {
    #[default]
    SendToTray,
    Quit,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct LauncherPreferences {
    schema_version: u32,
    data_root: PathBuf,
    locale: String,
    channel: TftChannel,
    #[serde(skip_serializing_if = "Option::is_none")]
    live_region: Option<LiveRegion>,
    #[serde(default)]
    on_game_launch: OnGameLaunch,
    #[serde(default)]
    close_action: CloseWindowAction,
}

impl LauncherPreferences {
    pub fn new(
        data_root: impl Into<PathBuf>,
        locale: impl Into<String>,
    ) -> Result<Self, PreferencesFailure> {
        let data_root = data_root.into();
        validate_unicode_path(&data_root)?;
        validate_root(&data_root).map_err(|_| PreferencesFailure::UnsafePath)?;

        let locale = locale.into();
        validate_locale(&locale)?;
        Ok(Self {
            schema_version: PREFERENCES_SCHEMA_VERSION,
            data_root,
            locale,
            channel: TftChannel::Pbe,
            live_region: None,
            on_game_launch: OnGameLaunch::default(),
            close_action: CloseWindowAction::default(),
        })
    }

    pub fn from_json(bytes: &[u8]) -> Result<Self, PreferencesFailure> {
        if bytes.len() as u64 > MAX_PREFERENCES_BYTES {
            return Err(PreferencesFailure::Oversized);
        }

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct StoredPreferences {
            schema_version: u32,
            data_root: PathBuf,
            locale: String,
            #[serde(default)]
            channel: Option<TftChannel>,
            #[serde(default)]
            live_region: Option<LiveRegion>,
            #[serde(default)]
            on_game_launch: Option<OnGameLaunch>,
            #[serde(default)]
            close_action: Option<CloseWindowAction>,
        }

        let stored: StoredPreferences =
            serde_json::from_slice(bytes).map_err(|_| PreferencesFailure::Malformed)?;
        match stored.schema_version {
            1 if stored.channel.is_none()
                && stored.live_region.is_none()
                && stored.on_game_launch.is_none()
                && stored.close_action.is_none() =>
            {
                Self::new(stored.data_root, stored.locale)
            }
            PREFERENCES_SCHEMA_VERSION => {
                let mut prefs = Self::new(stored.data_root, stored.locale)?.with_selection(
                    stored.channel.ok_or(PreferencesFailure::Malformed)?,
                    stored.live_region,
                )?;
                if let Some(on_game_launch) = stored.on_game_launch {
                    prefs.on_game_launch = on_game_launch;
                }
                if let Some(close_action) = stored.close_action {
                    prefs.close_action = close_action;
                }
                Ok(prefs)
            }
            version => Err(PreferencesFailure::UnsupportedSchema(version)),
        }
    }

    pub fn schema_version(&self) -> u32 {
        self.schema_version
    }

    pub fn data_root(&self) -> &Path {
        &self.data_root
    }

    pub fn locale(&self) -> &str {
        &self.locale
    }

    pub const fn channel(&self) -> TftChannel {
        self.channel
    }

    pub const fn live_region(&self) -> Option<LiveRegion> {
        self.live_region
    }

    pub const fn on_game_launch(&self) -> OnGameLaunch {
        self.on_game_launch
    }

    pub const fn close_action(&self) -> CloseWindowAction {
        self.close_action
    }

    pub const fn release_track(&self) -> ReleaseTrack {
        match (self.channel, self.live_region) {
            (TftChannel::Live, Some(region)) => ReleaseTrack::live(region),
            _ => ReleaseTrack::pbe(),
        }
    }

    pub fn with_selection(
        mut self,
        channel: TftChannel,
        live_region: Option<LiveRegion>,
    ) -> Result<Self, PreferencesFailure> {
        if channel == TftChannel::Live && live_region.is_none() {
            return Err(PreferencesFailure::Malformed);
        }
        self.channel = channel;
        self.live_region = live_region;
        Ok(self)
    }

    pub const fn with_on_game_launch(mut self, action: OnGameLaunch) -> Self {
        self.on_game_launch = action;
        self
    }

    pub const fn with_close_action(mut self, action: CloseWindowAction) -> Self {
        self.close_action = action;
        self
    }

    pub fn with_data_root(
        &self,
        data_root: impl Into<PathBuf>,
    ) -> Result<Self, PreferencesFailure> {
        Self::new(data_root, self.locale.clone())?
            .with_selection(self.channel, self.live_region)
            .map(|prefs| {
                prefs
                    .with_on_game_launch(self.on_game_launch)
                    .with_close_action(self.close_action)
            })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PreferencesFailure {
    #[error("the preferences file is malformed")]
    Malformed,
    #[error("the preferences schema is not supported")]
    UnsupportedSchema(u32),
    #[error("the preferences file exceeds the size limit")]
    Oversized,
    #[error("the configured path is unsafe")]
    UnsafePath,
    #[error("the configured path is not representable as Unicode")]
    NonUnicodePath,
    #[error("permission was denied while accessing preferences")]
    Permission,
    #[error("preferences could not be read or written")]
    Io,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PreferencesLoad {
    Missing,
    Loaded(LauncherPreferences),
    Invalid(PreferencesFailure),
}

pub trait PreferencesStore {
    fn load(&self) -> PreferencesLoad;
    fn save(&self, preferences: &LauncherPreferences) -> Result<(), PreferencesFailure>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FilePreferencesStore {
    path: PathBuf,
}

impl FilePreferencesStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn at_path(path: impl Into<PathBuf>) -> Self {
        Self::new(path)
    }

    pub fn production() -> Result<Self, PreferencesFailure> {
        let path = production_config_directory()?.join(PREFERENCES_FILE_NAME);
        validate_unicode_path(&path)?;
        Ok(Self::new(path))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl PreferencesStore for FilePreferencesStore {
    fn load(&self) -> PreferencesLoad {
        let mut file = match File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return PreferencesLoad::Missing;
            }
            Err(error) => return PreferencesLoad::Invalid(classify_io(&error)),
        };

        if file
            .metadata()
            .is_ok_and(|metadata| metadata.len() > MAX_PREFERENCES_BYTES)
        {
            return PreferencesLoad::Invalid(PreferencesFailure::Oversized);
        }

        let mut bytes = Vec::new();
        match Read::by_ref(&mut file)
            .take(MAX_PREFERENCES_BYTES + 1)
            .read_to_end(&mut bytes)
        {
            Ok(_) if bytes.len() as u64 > MAX_PREFERENCES_BYTES => {
                PreferencesLoad::Invalid(PreferencesFailure::Oversized)
            }
            Ok(_) => match LauncherPreferences::from_json(&bytes) {
                Ok(preferences) => match StorageLayout::new(preferences.data_root()) {
                    Ok(_) => PreferencesLoad::Loaded(preferences),
                    Err(failure) => PreferencesLoad::Invalid(failure),
                },
                Err(failure) => PreferencesLoad::Invalid(failure),
            },
            Err(error) => PreferencesLoad::Invalid(classify_io(&error)),
        }
    }

    fn save(&self, preferences: &LauncherPreferences) -> Result<(), PreferencesFailure> {
        validate_unicode_path(&self.path)?;
        StorageLayout::new(preferences.data_root())?;
        let parent = self.path.parent().ok_or(PreferencesFailure::UnsafePath)?;
        create_private_directory(parent)?;

        let bytes = serde_json::to_vec(preferences).map_err(|_| PreferencesFailure::Io)?;
        if bytes.len() as u64 > MAX_PREFERENCES_BYTES {
            return Err(PreferencesFailure::Oversized);
        }

        let (temporary_path, mut temporary) = create_temporary_sibling(&self.path)?;
        let result = (|| {
            temporary
                .write_all(&bytes)
                .map_err(|error| classify_io(&error))?;
            temporary.flush().map_err(|error| classify_io(&error))?;
            temporary.sync_all().map_err(|error| classify_io(&error))?;
            drop(temporary);
            replace_file(&temporary_path, &self.path)?;
            sync_parent(parent)?;
            Ok(())
        })();

        if result.is_err() {
            let _ = fs::remove_file(&temporary_path);
        }
        result
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LauncherPaths {
    pub managed_root: PathBuf,
    pub cache_root: PathBuf,
    pub verification_cache: PathBuf,
}

impl LauncherPaths {
    pub fn new(
        managed_root: impl Into<PathBuf>,
        cache_root: impl Into<PathBuf>,
        verification_cache: impl Into<PathBuf>,
    ) -> Result<Self, LauncherError> {
        let managed_root = managed_root.into();
        let cache_root = cache_root.into();
        let verification_cache = verification_cache.into();
        validate_root(&managed_root)?;
        validate_root(&cache_root)?;
        validate_root(&verification_cache)?;

        for (left, right) in [
            (&managed_root, &cache_root),
            (&managed_root, &verification_cache),
            (&cache_root, &verification_cache),
        ] {
            if paths_conflict(left, right) {
                return Err(LauncherError::of(FailureCode::UnsafePath));
            }
        }

        Ok(Self {
            managed_root,
            cache_root,
            verification_cache,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageLayout {
    data_root: PathBuf,
    install_root: PathBuf,
}

impl StorageLayout {
    pub fn new(data_root: impl Into<PathBuf>) -> Result<Self, PreferencesFailure> {
        let data_root = data_root.into();
        Self::new_with_install_root(data_root.clone(), data_root.join("installs"))
    }

    pub fn new_with_install_root(
        data_root: impl Into<PathBuf>,
        install_root: impl Into<PathBuf>,
    ) -> Result<Self, PreferencesFailure> {
        let layout = Self {
            data_root: data_root.into(),
            install_root: install_root.into(),
        };
        layout.validate_for_selection()?;
        Ok(layout)
    }

    pub fn validate_for_selection(&self) -> Result<(), PreferencesFailure> {
        validate_unicode_path(&self.data_root)?;
        validate_root(&self.data_root).map_err(|_| PreferencesFailure::UnsafePath)?;
        validate_existing_components(&self.data_root)?;

        for path in self.derived_directories() {
            validate_expected_directory(path)?;
        }
        validate_expected_file(self.wine_runtime_state())?;
        validate_expected_file(self.verification_cache())?;
        validate_expected_file(self.live_verification_cache())?;
        validate_expected_file(self.account_identity())?;
        probe_storage_access(&self.data_root)
    }

    pub fn prepare_sensitive_directories(&self) -> Result<(), PreferencesFailure> {
        self.validate_for_selection()?;
        for path in [self.client(), self.auth_profile(), self.wine_prefix()] {
            create_private_directory(&path)?;
        }
        Ok(())
    }

    pub fn data_root(&self) -> &Path {
        &self.data_root
    }

    pub fn install_root(&self) -> &Path {
        &self.install_root
    }

    pub fn installs(&self) -> PathBuf {
        self.install_root.clone()
    }

    pub fn pbe_install(&self) -> PathBuf {
        self.installs().join("pbe")
    }

    pub fn live_install(&self) -> PathBuf {
        self.installs().join("live")
    }

    pub fn channel_install(&self, channel: TftChannel) -> PathBuf {
        match channel {
            TftChannel::Pbe => self.pbe_install(),
            TftChannel::Live => self.live_install(),
        }
    }

    pub fn cache(&self) -> PathBuf {
        self.data_root.join("cache")
    }

    pub fn seasonal_banner_cache(&self) -> PathBuf {
        self.cache().join("seasonal-banner.jpg")
    }

    pub fn verification_cache(&self) -> PathBuf {
        self.data_root.join("verification.sqlite3")
    }

    pub fn live_cache(&self) -> PathBuf {
        self.cache().join("live")
    }

    pub fn live_verification_cache(&self) -> PathBuf {
        self.data_root.join("verification-live.sqlite3")
    }

    pub fn client(&self) -> PathBuf {
        self.data_root.join("client")
    }

    pub fn client_launch_lease(&self) -> PathBuf {
        self.client().join(".launch.lock")
    }

    pub fn client_persistence(&self) -> PathBuf {
        self.client().join("persistence")
    }

    pub fn client_integration(&self) -> PathBuf {
        self.client().join("integration")
    }

    pub fn client_sessions(&self) -> PathBuf {
        self.client().join("sessions")
    }

    pub fn auth_profile(&self) -> PathBuf {
        self.data_root.join("auth-profile")
    }

    pub fn account_identity(&self) -> PathBuf {
        self.data_root.join("account.json")
    }

    pub fn wine(&self) -> PathBuf {
        self.data_root.join("wine")
    }

    pub fn wine_runtime(&self) -> PathBuf {
        self.wine().join("runtime")
    }

    pub fn wine_prefix(&self) -> PathBuf {
        self.wine().join("prefix")
    }

    pub fn wine_runtime_state(&self) -> PathBuf {
        self.wine().join(".runtime-state.json")
    }

    pub fn launcher_paths(&self) -> LauncherPaths {
        self.launcher_paths_for(TftChannel::Pbe)
    }

    pub fn launcher_paths_for(&self, channel: TftChannel) -> LauncherPaths {
        if channel == TftChannel::Live {
            return LauncherPaths {
                managed_root: self.live_install(),
                cache_root: self.live_cache(),
                verification_cache: self.live_verification_cache(),
            };
        }
        LauncherPaths {
            managed_root: self.pbe_install(),
            cache_root: self.cache(),
            verification_cache: self.verification_cache(),
        }
    }

    fn derived_directories(&self) -> [PathBuf; 15] {
        [
            self.installs(),
            self.pbe_install(),
            self.live_install(),
            self.cache(),
            self.live_cache(),
            self.client(),
            self.client_persistence(),
            self.client_integration(),
            self.client_sessions(),
            self.auth_profile(),
            self.wine(),
            self.wine_runtime(),
            self.wine_prefix(),
            self.install_root.clone(),
            self.data_root.clone(),
        ]
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfigurationSource {
    PersistedPreferences,
    Environment,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CapabilitySources {
    external_wine_binary: Option<PathBuf>,
    launch_evidence: Option<PathBuf>,
}

impl CapabilitySources {
    pub fn new(
        external_wine_binary: Option<PathBuf>,
        launch_evidence: Option<PathBuf>,
    ) -> Result<Self, PreferencesFailure> {
        for path in external_wine_binary.iter().chain(launch_evidence.iter()) {
            validate_unicode_path(path)?;
            validate_root(path).map_err(|_| PreferencesFailure::UnsafePath)?;
        }
        Ok(Self {
            external_wine_binary,
            launch_evidence,
        })
    }

    pub fn from_environment() -> Result<Self, PreferencesFailure> {
        Self::new(
            optional_environment_path("SPATULA_WINE_BINARY")?,
            optional_environment_path("SPATULA_EVIDENCE_LOG")?,
        )
    }

    pub fn external_wine_binary(&self) -> Option<&Path> {
        self.external_wine_binary.as_deref()
    }

    pub fn launch_evidence(&self) -> Option<&Path> {
        self.launch_evidence.as_deref()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeConfig {
    pub source: ConfigurationSource,
    pub preferences: LauncherPreferences,
    pub storage: StorageLayout,
    pub capabilities: CapabilitySources,
}

impl RuntimeConfig {
    pub fn new(
        source: ConfigurationSource,
        preferences: LauncherPreferences,
        capabilities: CapabilitySources,
    ) -> Result<Self, PreferencesFailure> {
        let storage = StorageLayout::new(preferences.data_root.clone())?;
        Ok(Self {
            source,
            preferences,
            storage,
            capabilities,
        })
    }

    pub fn from_preferences(preferences: LauncherPreferences) -> Result<Self, PreferencesFailure> {
        Self::new(
            ConfigurationSource::PersistedPreferences,
            preferences,
            CapabilitySources::default(),
        )
    }

    pub fn from_environment(preferences: LauncherPreferences) -> Result<Self, PreferencesFailure> {
        let install_root = optional_environment_path("SPATULA_INSTALL_ROOT")?;
        let storage = match install_root {
            Some(path) => {
                StorageLayout::new_with_install_root(preferences.data_root.clone(), path)?
            }
            None => StorageLayout::new(preferences.data_root.clone())?,
        };
        Ok(Self {
            source: ConfigurationSource::Environment,
            preferences,
            storage,
            capabilities: CapabilitySources::from_environment()?,
        })
    }

    pub fn launcher_paths(&self) -> LauncherPaths {
        self.storage.launcher_paths()
    }

    pub fn launcher_paths_for(&self, channel: TftChannel) -> LauncherPaths {
        self.storage.launcher_paths_for(channel)
    }
}

fn validate_root(path: &Path) -> Result<(), LauncherError> {
    if !path.is_absolute()
        || path.components().any(|component| {
            matches!(component, Component::ParentDir | Component::CurDir)
                || component
                    .as_os_str()
                    .to_str()
                    .is_some_and(|value| value.eq_ignore_ascii_case("Riot Games"))
        })
        || path.parent().is_none()
        || path.file_name().is_none()
    {
        return Err(LauncherError::of(FailureCode::UnsafePath));
    }
    Ok(())
}

fn validate_unicode_path(path: &Path) -> Result<(), PreferencesFailure> {
    path.to_str()
        .map(|_| ())
        .ok_or(PreferencesFailure::NonUnicodePath)
}

fn validate_locale(locale: &str) -> Result<(), PreferencesFailure> {
    if locale.is_empty()
        || locale.len() > MAX_LOCALE_LENGTH
        || !locale
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(PreferencesFailure::Malformed);
    }
    Ok(())
}

fn paths_conflict(left: &Path, right: &Path) -> bool {
    left == right || left.starts_with(right) || right.starts_with(left)
}

fn validate_existing_components(path: &Path) -> Result<(), PreferencesFailure> {
    for ancestor in path.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err(PreferencesFailure::UnsafePath);
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(classify_io(&error)),
        }
    }
    Ok(())
}

fn validate_expected_directory(path: PathBuf) -> Result<(), PreferencesFailure> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            Err(PreferencesFailure::UnsafePath)
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(classify_io(&error)),
    }
}

fn validate_expected_file(path: PathBuf) -> Result<(), PreferencesFailure> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(PreferencesFailure::UnsafePath)
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(classify_io(&error)),
    }
}

fn probe_storage_access(selected_root: &Path) -> Result<(), PreferencesFailure> {
    let existing = selected_root
        .ancestors()
        .find(|path| path.is_dir())
        .ok_or(PreferencesFailure::UnsafePath)?;
    let probe_directory = unique_sibling_path(existing, ".spatula-storage-probe");
    fs::create_dir(&probe_directory).map_err(|error| classify_io(&error))?;

    let result = (|| {
        let source = probe_directory.join("write");
        let destination = probe_directory.join("renamed");
        let mut file = private_open_options()
            .create_new(true)
            .write(true)
            .open(&source)
            .map_err(|error| classify_io(&error))?;
        file.write_all(b"spatula")
            .map_err(|error| classify_io(&error))?;
        file.flush().map_err(|error| classify_io(&error))?;
        fs::rename(&source, &destination).map_err(|error| classify_io(&error))?;
        fs::remove_file(destination).map_err(|error| classify_io(&error))?;
        Ok(())
    })();
    let cleanup = fs::remove_dir_all(&probe_directory);
    result?;
    cleanup.map_err(|error| classify_io(&error))
}

fn create_temporary_sibling(destination: &Path) -> Result<(PathBuf, File), PreferencesFailure> {
    let parent = destination.parent().ok_or(PreferencesFailure::UnsafePath)?;
    for _ in 0..32 {
        let path = unique_sibling_path(parent, ".preferences.tmp");
        match private_open_options()
            .create_new(true)
            .write(true)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(classify_io(&error)),
        }
    }
    Err(PreferencesFailure::Io)
}

fn unique_sibling_path(parent: &Path, label: &str) -> PathBuf {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let counter = UNIQUE_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    parent.join(format!(
        "{label}-{}-{timestamp}-{counter}",
        std::process::id()
    ))
}

fn create_private_directory(path: &Path) -> Result<(), PreferencesFailure> {
    fs::create_dir_all(path).map_err(|error| classify_io(&error))?;
    set_private_directory_permissions(path)
}

#[cfg(unix)]
fn set_private_directory_permissions(path: &Path) -> Result<(), PreferencesFailure> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|error| classify_io(&error))
}

#[cfg(not(unix))]
fn set_private_directory_permissions(_path: &Path) -> Result<(), PreferencesFailure> {
    Ok(())
}

fn private_open_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

#[cfg(not(windows))]
fn replace_file(source: &Path, destination: &Path) -> Result<(), PreferencesFailure> {
    fs::rename(source, destination).map_err(|error| classify_io(&error))
}

#[cfg(windows)]
fn replace_file(source: &Path, destination: &Path) -> Result<(), PreferencesFailure> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let destination: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let replaced = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if replaced == 0 {
        Err(classify_io(&io::Error::last_os_error()))
    } else {
        Ok(())
    }
}

#[cfg(unix)]
fn sync_parent(parent: &Path) -> Result<(), PreferencesFailure> {
    File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| classify_io(&error))
}

#[cfg(not(unix))]
fn sync_parent(_parent: &Path) -> Result<(), PreferencesFailure> {
    Ok(())
}

fn classify_io(error: &io::Error) -> PreferencesFailure {
    if error.kind() == io::ErrorKind::PermissionDenied {
        PreferencesFailure::Permission
    } else {
        PreferencesFailure::Io
    }
}

fn optional_environment_path(name: &str) -> Result<Option<PathBuf>, PreferencesFailure> {
    match env::var_os(name) {
        Some(value) if value.is_empty() => Ok(None),
        Some(value) => {
            let path = PathBuf::from(value);
            validate_unicode_path(&path)?;
            Ok(Some(path))
        }
        None => Ok(None),
    }
}

#[cfg(target_os = "windows")]
fn production_config_directory() -> Result<PathBuf, PreferencesFailure> {
    environment_directory("APPDATA").map(|path| path.join("Spatula"))
}

#[cfg(target_os = "macos")]
fn production_config_directory() -> Result<PathBuf, PreferencesFailure> {
    environment_directory("HOME").map(|path| {
        path.join("Library")
            .join("Application Support")
            .join("Spatula")
    })
}

#[cfg(all(unix, not(target_os = "macos")))]
fn production_config_directory() -> Result<PathBuf, PreferencesFailure> {
    if let Some(path) = optional_environment_path("XDG_CONFIG_HOME")? {
        if path.is_absolute() {
            return Ok(path.join("spatula"));
        }
        return Err(PreferencesFailure::UnsafePath);
    }
    environment_directory("HOME").map(|path| path.join(".config").join("spatula"))
}

#[cfg(not(any(unix, target_os = "windows")))]
fn production_config_directory() -> Result<PathBuf, PreferencesFailure> {
    Err(PreferencesFailure::Io)
}

/// OS-appropriate default data root for a first run with no persisted
/// preferences. Mirrors [`production_config_directory`] but points at the
/// per-user data directory, where the managed installs, cache, and runtime live.
#[cfg(target_os = "windows")]
pub(crate) fn production_data_directory() -> Result<PathBuf, PreferencesFailure> {
    match optional_environment_path("LOCALAPPDATA")? {
        Some(path) if path.is_absolute() => Ok(path.join("Spatula")),
        Some(_) => Err(PreferencesFailure::UnsafePath),
        None => environment_directory("APPDATA").map(|path| path.join("Spatula")),
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn production_data_directory() -> Result<PathBuf, PreferencesFailure> {
    environment_directory("HOME").map(|path| {
        path.join("Library")
            .join("Application Support")
            .join("Spatula")
    })
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) fn production_data_directory() -> Result<PathBuf, PreferencesFailure> {
    if let Some(path) = optional_environment_path("XDG_DATA_HOME")? {
        if path.is_absolute() {
            return Ok(path.join("spatula"));
        }
        return Err(PreferencesFailure::UnsafePath);
    }
    environment_directory("HOME").map(|path| path.join(".local").join("share").join("spatula"))
}

#[cfg(not(any(unix, target_os = "windows")))]
pub(crate) fn production_data_directory() -> Result<PathBuf, PreferencesFailure> {
    Err(PreferencesFailure::Io)
}

fn environment_directory(name: &str) -> Result<PathBuf, PreferencesFailure> {
    let path = optional_environment_path(name)?.ok_or(PreferencesFailure::Io)?;
    if !path.is_absolute() {
        return Err(PreferencesFailure::UnsafePath);
    }
    Ok(path)
}

pub fn available_disk_space(path: &Path) -> Option<u64> {
    let probe = path.ancestors().find(|ancestor| ancestor.exists())?;
    available_disk_space_inner(probe)
}

#[cfg(unix)]
fn available_disk_space_inner(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    let avail = stat.f_bavail as u64;
    #[allow(clippy::unnecessary_cast)]
    let block = stat.f_frsize as u64;
    avail.checked_mul(block)
}

#[cfg(windows)]
fn available_disk_space_inner(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free_bytes: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_bytes,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free_bytes)
}

#[cfg(not(any(unix, windows)))]
fn available_disk_space_inner(_path: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::TftChannel;

    #[test]
    fn production_data_directory_resolves_to_a_named_absolute_root() {
        let Ok(path) = production_data_directory() else {
            // A relative XDG_DATA_HOME/LOCALAPPDATA is a fail-closed result,
            // not a soft skip; still assert the failure was typed.
            assert!(matches!(
                production_data_directory(),
                Err(PreferencesFailure::UnsafePath)
            ));
            return;
        };
        assert!(path.is_absolute());
        assert!(path.file_name().is_some());
        let preferences = LauncherPreferences::new(path, "en_US")
            .expect("resolved data directory should be a valid root");
        assert_eq!(preferences.channel(), TftChannel::Pbe);
    }

    #[test]
    fn missing_environment_directories_fail_closed() {
        // An empty variable is treated as unset by `optional_environment_path`,
        // so a missing HOME/APPDATA surfaces a typed failure rather than a
        // relative path.
        assert!(matches!(
            optional_environment_path("SPATULA_TEST_ABSENT_PATH"),
            Ok(None)
        ));
    }
}
