//! Serialize writers and recover or roll back interrupted generation changes.

use super::files::{durable_replace, reject_symlink, remove_tree, sync_parent};
use super::ranges::clear_work_set;
use super::verification::verify_promoted;
use crate::channel::{ReleaseTrack, TftChannel};
use crate::config::LauncherPaths;
use crate::error::{FailureCode, LauncherError};
use crate::operation::{CancellationToken, OperationProgress, ProgressStage};
use crate::updater::model::TrustedTarget;
use crate::updater::state::InstallState;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

pub(super) fn rollback(
    root: &Path,
    staging: &Path,
    backup: &Path,
    remove_active: bool,
) -> Result<(), LauncherError> {
    if root.exists() && backup.exists() {
        remove_tree(root)?;
    }
    if remove_active && root.exists() && !backup.exists() {
        remove_tree(root)?;
    }
    if !root.exists() && backup.exists() {
        fs::rename(backup, root).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    }
    if staging.exists() {
        remove_tree(staging)?;
    }
    if backup.exists() && root.exists() {
        remove_tree(backup)?;
    }
    sync_parent(root)
}

pub(super) struct RootLock {
    file: File,
}

impl RootLock {
    pub(super) fn acquire(root: &Path) -> Result<Self, LauncherError> {
        let name = root
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(LauncherError::of(FailureCode::UnsafePath))?;
        fs::create_dir_all(
            root.parent()
                .ok_or(LauncherError::of(FailureCode::UnsafePath))?,
        )
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        let path = root.with_file_name(format!(".{name}.update.lck"));
        reject_symlink(&path)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        file.try_lock_exclusive()
            .map_err(|_| LauncherError::of(FailureCode::ProcessConflict))?;
        Ok(Self { file })
    }
}

impl Drop for RootLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Phase {
    Prepare,
    Backup,
    Promote,
    Validate,
    Commit,
    Cleanup,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Journal {
    schema: u32,
    pub(super) phase: Phase,
    staging: PathBuf,
    backup: PathBuf,
    generation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    channel: Option<TftChannel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version_set: Option<String>,
}

impl Journal {
    pub(super) fn new(
        staging: PathBuf,
        backup: PathBuf,
        generation: String,
        target: &TrustedTarget,
    ) -> Self {
        Self {
            schema: 2,
            phase: Phase::Prepare,
            staging,
            backup,
            generation,
            channel: Some(target.channel),
            version_set: Some(target.version_set.clone()),
        }
    }

    fn release_track(&self) -> Option<ReleaseTrack> {
        match self.schema {
            1 => Some(ReleaseTrack::pbe()),
            2 => ReleaseTrack::from_state(self.channel?.slug(), self.version_set.as_deref()),
            _ => None,
        }
    }

    fn matches_track(&self, target: &TrustedTarget) -> bool {
        self.release_track()
            == ReleaseTrack::from_state(target.channel.slug(), Some(&target.version_set))
    }
}

pub(super) fn journal_path(root: &Path) -> Result<PathBuf, LauncherError> {
    let name = root
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(LauncherError::of(FailureCode::UnsafePath))?;
    Ok(root.with_file_name(format!(".{name}.tft-launcher-transaction.json")))
}

pub(crate) fn has_journal(root: &Path) -> Result<bool, LauncherError> {
    Ok(journal_path(root)?.exists())
}

pub(crate) fn journal_release_track(root: &Path) -> Result<Option<ReleaseTrack>, LauncherError> {
    let path = journal_path(root)?;
    if !path.exists() {
        return Ok(None);
    }
    read_journal(&path)?
        .release_track()
        .map(Some)
        .ok_or(LauncherError::of(FailureCode::UnresolvedTransaction))
}

pub(super) fn write_journal(path: &Path, journal: &Journal) -> Result<(), LauncherError> {
    let bytes =
        serde_json::to_vec(journal).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    durable_replace(path, &bytes)
}

pub(super) fn read_journal(path: &Path) -> Result<Journal, LauncherError> {
    reject_symlink(path).map_err(|_| LauncherError::of(FailureCode::UnresolvedTransaction))?;
    let bytes =
        fs::read(path).map_err(|_| LauncherError::of(FailureCode::UnresolvedTransaction))?;
    let journal: Journal = serde_json::from_slice(&bytes)
        .map_err(|_| LauncherError::of(FailureCode::UnresolvedTransaction))?;
    let valid_schema = match journal.schema {
        1 => journal.channel.is_none() && journal.version_set.is_none(),
        2 => journal.channel.is_some() && journal.release_track().is_some(),
        _ => false,
    };
    if !valid_schema
        || journal.generation.len() != 32
        || !journal
            .generation
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(LauncherError::of(FailureCode::UnresolvedTransaction));
    }
    Ok(journal)
}

fn validate_journal_paths(root: &Path, journal: &Journal) -> Result<(), LauncherError> {
    let parent = root
        .parent()
        .ok_or(LauncherError::of(FailureCode::UnsafePath))?;
    let name = root
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(LauncherError::of(FailureCode::UnsafePath))?;
    if journal.staging.parent() != Some(parent)
        || journal.backup.parent() != Some(parent)
        || !journal
            .staging
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.starts_with(&format!(".{name}.staging-")))
        || !journal
            .backup
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.starts_with(&format!(".{name}.backup-")))
    {
        return Err(LauncherError::of(FailureCode::UnresolvedTransaction));
    }
    Ok(())
}

pub(super) fn recover(
    paths: &LauncherPaths,
    target: &TrustedTarget,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(OperationProgress),
) -> Result<(), LauncherError> {
    let path = journal_path(&paths.managed_root)?;
    if !path.exists() {
        return Ok(());
    }
    let journal = read_journal(&path)?;
    validate_journal_paths(&paths.managed_root, &journal)?;
    if !journal.matches_track(target) {
        return Err(LauncherError::of(FailureCode::ForeignInstall));
    }
    cancellation.check()?;
    match journal.phase {
        Phase::Prepare | Phase::Backup => rollback(
            &paths.managed_root,
            &journal.staging,
            &journal.backup,
            false,
        )?,
        Phase::Promote | Phase::Validate => {
            if verify_promoted(
                &paths.managed_root,
                &paths.verification_cache,
                target,
                &journal.generation,
                None,
                cancellation,
                &mut |event| {
                    progress(OperationProgress {
                        stage: ProgressStage::Inspect,
                        ..event
                    })
                },
            )
            .is_ok()
            {
                if journal.staging.exists() {
                    remove_tree(&journal.staging)?;
                }
                if journal.backup.exists() {
                    remove_tree(&journal.backup)?;
                }
                clear_work_set(&paths.cache_root)?;
            } else {
                rollback(&paths.managed_root, &journal.staging, &journal.backup, true)?;
            }
        }
        Phase::Commit | Phase::Cleanup => {
            let committed = InstallState::load(&paths.managed_root).is_ok_and(|state| {
                state.generation() == journal.generation
                    && state.matches_track(journal.release_track().expect("validated journal"))
            });
            if committed {
                if journal.staging.exists() {
                    remove_tree(&journal.staging)?;
                }
                if journal.backup.exists() {
                    remove_tree(&journal.backup)?;
                }
                clear_work_set(&paths.cache_root)?;
            } else if journal.backup.exists() {
                rollback(&paths.managed_root, &journal.staging, &journal.backup, true)?;
            } else {
                return Err(LauncherError::of(FailureCode::UnresolvedTransaction));
            }
        }
    }
    fs::remove_file(path).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    sync_parent(&paths.managed_root)
}
