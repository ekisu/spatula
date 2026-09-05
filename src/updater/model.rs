use std::collections::BTreeSet;

use crate::channel::{ReleaseTrack, TftChannel};
use crate::error::{FailureCode, LauncherError};

use super::paths::validate_managed_paths;

pub const STATE_FILE: &str = ".tft-launcher-state.json";
pub const EXCLUDED_PATHS: [&str; 3] = ["Engine/Saved", "TFT/.sentry-native", "TFT/Saved"];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Chunk {
    pub id: u64,
    pub size: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManagedFile {
    pub path: String,
    pub chunks: Vec<Chunk>,
    pub flags: BTreeSet<String>,
}

impl ManagedFile {
    pub fn new(path: impl Into<String>, chunks: Vec<Chunk>) -> Self {
        Self {
            path: path.into(),
            chunks,
            flags: BTreeSet::new(),
        }
    }

    pub fn size(&self) -> u64 {
        self.chunks.iter().map(|chunk| chunk.size).sum()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrustedTarget {
    pub channel: TftChannel,
    pub version_set: String,
    pub release_id: u64,
    pub release_version: String,
    pub manifest_sha256: String,
    pub rman_version: [u16; 2],
    pub locale: String,
    pub components: Vec<String>,
    pub files: Vec<ManagedFile>,
}

impl TrustedTarget {
    pub fn validate(&self) -> Result<(), LauncherError> {
        if ReleaseTrack::from_state(self.channel.slug(), Some(&self.version_set))
            .is_none_or(|track| track.channel() != self.channel)
            || self.release_version.is_empty()
            || self.locale.is_empty()
            || !is_lower_hex(&self.manifest_sha256, 64)
            || self.rman_version[0] != 2
            || !matches!(self.rman_version[1], 0 | 1)
            || !strictly_sorted(&self.components)
            || self.files.iter().any(|file| file.chunks.is_empty())
            || !self
                .files
                .windows(2)
                .all(|pair| pair[0].path.to_ascii_lowercase() < pair[1].path.to_ascii_lowercase())
        {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        validate_managed_paths(self.files.iter().map(|file| file.path.as_str()))
    }

    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(ManagedFile::size).sum()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InstallationHealth {
    Absent,
    Current,
    Outdated,
    Damaged,
    Interrupted,
    Foreign,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalInstallStatus {
    Absent,
    Owned,
    Foreign,
    Interrupted,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LocalInstallInspection {
    pub status: LocalInstallStatus,
    pub installed_release_version: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HealthReport {
    pub classification: InstallationHealth,
    pub damaged: Vec<String>,
    pub missing: Vec<String>,
    pub obsolete: Vec<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UpdatePlan {
    pub additions: Vec<String>,
    pub replacements: Vec<String>,
    pub removals: Vec<String>,
    pub reusable: Vec<String>,
    pub download_bytes: u64,
    pub staging_bytes: u64,
    pub backup_bytes: u64,
    pub required_install_free: u64,
    pub required_cache_free: u64,
}

impl UpdatePlan {
    pub fn is_noop(&self) -> bool {
        self.additions.is_empty() && self.replacements.is_empty() && self.removals.is_empty()
    }
}

impl HealthReport {
    pub(crate) fn classified(classification: InstallationHealth) -> Self {
        Self {
            classification,
            damaged: Vec::new(),
            missing: Vec::new(),
            obsolete: Vec::new(),
        }
    }
}

pub(crate) fn is_lower_hex(value: &str, width: usize) -> bool {
    value.len() == width
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn is_hex(value: &str, width: usize) -> bool {
    value.len() == width && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn strictly_sorted(values: &[String]) -> bool {
    values.windows(2).all(|pair| pair[0] < pair[1])
}
