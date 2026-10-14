use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::channel::{ReleaseTrack, TftChannel};
use crate::config::LauncherPaths;
use crate::error::{FailureCode, LauncherError};
use crate::operation::{CancellationToken, OperationProgress, ProgressStage};

use super::health;
use super::model::{EXCLUDED_PATHS, InstallationHealth, ManagedFile, TrustedTarget, UpdatePlan};
use super::parsing::{AuthenticatedManifest, PinnedRmanKey, decode_chunk_to_at, parse_rman};
use super::state::InstallState;

const MIN_PROMOTION_OVERHEAD: u64 = 64 * 1024 * 1024;
const RANGE_MERGE_GAP: u64 = 1024 * 1024;
pub(crate) const DEFAULT_DOWNLOAD_WORKERS: usize = 4;

pub(crate) struct ReconcileResources<'a> {
    pub source: &'a dyn ContentSource,
    pub space: &'a dyn SpaceProbe,
    pub download_workers: usize,
}

/// Per-substage wall time for one PBE reconcile, used to identify which phase
/// dominates the install critical path. `plan` is initial health inspection,
/// reuse planning, and staging setup before any download; `acquisition` the
/// verified range downloads; `materialize` staged file reconstruction;
/// `staged_verify` the full staging tree check; `flush` the durability barrier
/// that makes the staged tree crash-safe; `promote` the backup/promote renames;
/// `deep_verify` the active Deep verification of the promoted tree; and
/// `cleanup` the backup removal, work-set clearing, and final report.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ReconcileTimings {
    pub plan: Duration,
    pub acquisition: Duration,
    pub materialize: Duration,
    pub staged_verify: Duration,
    pub flush: Duration,
    pub promote: Duration,
    pub deep_verify: Duration,
    pub cleanup: Duration,
}

impl ReconcileTimings {
    pub fn total(&self) -> Duration {
        self.plan
            + self.acquisition
            + self.materialize
            + self.staged_verify
            + self.flush
            + self.promote
            + self.deep_verify
            + self.cleanup
    }
}

impl std::fmt::Display for ReconcileTimings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "plan={:.2}s acquisition={:.2}s materialize={:.2}s staged_verify={:.2}s flush={:.2}s promote={:.2}s deep_verify={:.2}s cleanup={:.2}s",
            self.plan.as_secs_f64(),
            self.acquisition.as_secs_f64(),
            self.materialize.as_secs_f64(),
            self.staged_verify.as_secs_f64(),
            self.flush.as_secs_f64(),
            self.promote.as_secs_f64(),
            self.deep_verify.as_secs_f64(),
            self.cleanup.as_secs_f64(),
        )
    }
}

#[derive(Clone, Debug)]
struct LocalChunk {
    path: PathBuf,
    offset: u64,
    size: u64,
}

#[derive(Clone, Debug)]
struct DownloadRange {
    bundle_id: u64,
    bundle_size: u64,
    start: u64,
    end: u64,
}

// Retained only within the locked reconcile; local bytes are reverified while copying.
struct PreparedPlan {
    update: UpdatePlan,
    local_chunks: BTreeMap<u64, LocalChunk>,
    ranges: Vec<DownloadRange>,
}

impl DownloadRange {
    fn len(&self) -> u64 {
        self.end - self.start + 1
    }

    fn path(&self, cache: &Path) -> PathBuf {
        cache.join(format!(
            "{:016X}.{:016X}-{:016X}.range",
            self.bundle_id, self.start, self.end
        ))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RangeResponse {
    pub start: u64,
    pub end: u64,
    pub total: u64,
}

pub trait ContentSource: Send + Sync {
    fn read_bundle_range(
        &self,
        bundle_id: u64,
        start: u64,
        end: u64,
        sink: &mut dyn Write,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<RangeResponse, LauncherError>;

    fn read_release_manifest(
        &self,
        _manifest_id: u64,
        _cancellation: &CancellationToken,
    ) -> Result<Option<Vec<u8>>, LauncherError> {
        Ok(None)
    }
}

pub trait SpaceProbe: Send + Sync {
    fn available(&self, path: &Path) -> Result<u64, LauncherError>;
    fn same_volume(&self, left: &Path, right: &Path) -> Result<bool, LauncherError>;
}

pub struct SystemSpace;

impl SpaceProbe for SystemSpace {
    fn available(&self, path: &Path) -> Result<u64, LauncherError> {
        fs2::available_space(path).map_err(|_| LauncherError::of(FailureCode::Filesystem))
    }

    fn same_volume(&self, left: &Path, right: &Path) -> Result<bool, LauncherError> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Ok(fs::metadata(left)
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?
                .dev()
                == fs::metadata(right)
                    .map_err(|_| LauncherError::of(FailureCode::Filesystem))?
                    .dev())
        }
        #[cfg(windows)]
        {
            use std::path::Component;
            let prefix = |path: &Path| {
                path.components()
                    .next()
                    .and_then(|component| match component {
                        Component::Prefix(prefix) => Some(prefix.as_os_str().to_os_string()),
                        _ => None,
                    })
            };
            Ok(prefix(left) == prefix(right))
        }
    }
}

pub(crate) fn plan(
    paths: &LauncherPaths,
    target: &TrustedTarget,
    manifest: Option<&AuthenticatedManifest>,
    cancellation: &CancellationToken,
) -> Result<UpdatePlan, LauncherError> {
    plan_with_old_manifest(paths, target, manifest, None, cancellation).map(|plan| plan.update)
}

pub(crate) fn plan_with_source(
    paths: &LauncherPaths,
    target: &TrustedTarget,
    manifest: Option<&AuthenticatedManifest>,
    source: &dyn ContentSource,
    cancellation: &CancellationToken,
) -> Result<UpdatePlan, LauncherError> {
    let old_manifest = load_installed_manifest(paths, source, cancellation)?;
    plan_with_old_manifest(paths, target, manifest, old_manifest.as_ref(), cancellation)
        .map(|plan| plan.update)
}

fn plan_with_old_manifest(
    paths: &LauncherPaths,
    target: &TrustedTarget,
    manifest: Option<&AuthenticatedManifest>,
    old_manifest: Option<&AuthenticatedManifest>,
    cancellation: &CancellationToken,
) -> Result<PreparedPlan, LauncherError> {
    let old = if paths.managed_root.join(super::model::STATE_FILE).is_file() {
        Some(InstallState::load(&paths.managed_root)?)
    } else {
        None
    };
    if old.as_ref().is_some_and(|state| {
        let target_track =
            ReleaseTrack::from_state(target.channel.slug(), Some(&target.version_set))
                .expect("trusted target has a validated release track");
        !state.matches_track(target_track)
    }) {
        return Err(LauncherError::of(FailureCode::ForeignInstall));
    }
    let old_files = old
        .as_ref()
        .map(|state| {
            state
                .files()
                .map(|(path, chunks, flags)| {
                    (
                        path.to_ascii_lowercase(),
                        (path.to_string(), chunks, flags.clone()),
                    )
                })
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    let target_files = target
        .files
        .iter()
        .map(|file| (file.path.to_ascii_lowercase(), file))
        .collect::<BTreeMap<_, _>>();
    let mut result = UpdatePlan::default();
    for (key, file) in &target_files {
        let expected_chunks = file.chunks.iter().map(|chunk| chunk.id).collect::<Vec<_>>();
        let reusable = old_files.get(key).is_some_and(|(_, chunks, flags)| {
            chunks == &expected_chunks && flags.iter().eq(file.flags.iter())
        }) && verify_file(&paths.managed_root.join(&file.path), file, cancellation)?;
        if reusable {
            result.reusable.push(file.path.clone());
        } else if old_files.contains_key(key) {
            result.replacements.push(file.path.clone());
        } else {
            result.additions.push(file.path.clone());
        }
    }
    result.removals = old_files
        .iter()
        .filter(|(key, _)| !target_files.contains_key(*key))
        .map(|(_, value)| value.0.clone())
        .collect();
    result.additions.sort();
    result.replacements.sort();
    result.removals.sort();
    result.reusable.sort();
    result.staging_bytes = target.total_bytes();
    if paths.managed_root.is_dir() {
        for excluded in EXCLUDED_PATHS {
            let path = paths.managed_root.join(excluded);
            if path.is_dir() {
                result.staging_bytes = result
                    .staging_bytes
                    .checked_add(tree_bytes(&path)?)
                    .ok_or(LauncherError::of(FailureCode::InsufficientSpace))?;
            } else if path.exists() {
                return Err(LauncherError::of(FailureCode::UnsafePath));
            }
        }
    }
    result.backup_bytes = if paths.managed_root.is_dir() {
        tree_bytes(&paths.managed_root)?
    } else {
        0
    };
    let mut local_chunks = BTreeMap::new();
    let mut ranges = Vec::new();
    if let Some(manifest) = manifest {
        let reusable = result
            .reusable
            .iter()
            .map(|path| path.to_ascii_lowercase())
            .collect::<BTreeSet<_>>();
        local_chunks = reusable_local_chunks(paths, target, &reusable, old_manifest, cancellation)?;
        ranges = download_ranges(manifest, target, &reusable, &local_chunks)?;
        for range in &ranges {
            let retained = retained_range_bytes(&paths.cache_root, range)?;
            result.download_bytes = result
                .download_bytes
                .checked_add(range.len() - retained)
                .ok_or(LauncherError::of(FailureCode::InsufficientSpace))?;
        }
    }
    let overhead = (result.staging_bytes / 20).max(MIN_PROMOTION_OVERHEAD);
    result.required_install_free = result
        .staging_bytes
        .checked_add(overhead)
        .ok_or(LauncherError::of(FailureCode::InsufficientSpace))?;
    result.required_cache_free = result.download_bytes;
    Ok(PreparedPlan {
        update: result,
        local_chunks,
        ranges,
    })
}

pub(crate) fn preflight(
    paths: &LauncherPaths,
    plan: &UpdatePlan,
    space: &dyn SpaceProbe,
) -> Result<(), LauncherError> {
    fs::create_dir_all(
        paths
            .managed_root
            .parent()
            .ok_or(LauncherError::of(FailureCode::UnsafePath))?,
    )
    .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    fs::create_dir_all(&paths.cache_root)
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    let install_parent = paths
        .managed_root
        .parent()
        .ok_or(LauncherError::of(FailureCode::UnsafePath))?;
    let same_volume = space.same_volume(install_parent, &paths.cache_root)?;
    let install_need = if same_volume {
        plan.required_install_free
            .checked_add(plan.download_bytes)
            .ok_or(LauncherError::of(FailureCode::InsufficientSpace))?
    } else {
        plan.required_install_free
    };
    if space.available(install_parent)? < install_need
        || (!same_volume && space.available(&paths.cache_root)? < plan.required_cache_free)
    {
        return Err(LauncherError::of(FailureCode::InsufficientSpace));
    }
    Ok(())
}

fn commit_step(progress: &mut dyn FnMut(OperationProgress), completed: u64, total: u64) {
    progress(OperationProgress {
        stage: ProgressStage::Commit,
        completed,
        total: Some(total),
    });
}

pub(crate) fn reconcile(
    paths: &LauncherPaths,
    target: &TrustedTarget,
    manifest: &AuthenticatedManifest,
    resources: ReconcileResources<'_>,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(OperationProgress),
    timings: Option<&mut ReconcileTimings>,
) -> Result<super::model::HealthReport, LauncherError> {
    let mut local_timings = ReconcileTimings::default();
    let timings = timings.unwrap_or(&mut local_timings);
    *timings = ReconcileTimings::default();
    if !(1..=DEFAULT_DOWNLOAD_WORKERS).contains(&resources.download_workers) {
        return Err(LauncherError::of(FailureCode::MissingPrerequisite));
    }
    log::debug!(
        "reconcile: root={:?} release={:?} files={}",
        paths.managed_root,
        target.release_version,
        target.files.len()
    );
    cancellation_point(cancellation)?;
    let _lock = RootLock::acquire(&paths.managed_root)?;
    log::debug!("reconcile: root lock acquired");
    let planning_started = Instant::now();
    reject_mismatched_installed_track(&paths.managed_root, target)?;
    recover(paths, target, cancellation, progress)?;
    log::debug!("reconcile: recovery checked");
    let current = health::inspect(
        &paths.managed_root,
        &paths.verification_cache,
        target,
        health::VerificationMode::Quick,
        cancellation,
        progress,
    )?;
    log::debug!("reconcile: classification={:?}", current.classification);
    if current.classification == InstallationHealth::Current {
        timings.plan = planning_started.elapsed();
        log::info!("reconcile no-op timings: {timings}");
        return Ok(current);
    }
    if current.classification == InstallationHealth::Foreign {
        return Err(LauncherError::of(FailureCode::ForeignInstall));
    }
    if paths.managed_root.join(super::model::STATE_FILE).is_file() {
        let installed = InstallState::load(&paths.managed_root)?;
        if !installed.matches_identity(target)
            && release_order(&target.release_version)
                .zip(release_order_from_state(&installed))
                .is_none_or(|(target, old)| target < old)
        {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
    }
    let old_manifest = load_installed_manifest(paths, resources.source, cancellation)?;
    let PreparedPlan {
        update,
        local_chunks,
        ranges,
    } = plan_with_old_manifest(
        paths,
        target,
        Some(manifest),
        old_manifest.as_ref(),
        cancellation,
    )?;
    log::debug!(
        "reconcile: plan additions={} replacements={} removals={} reusable={} download={} install_free={}",
        update.additions.len(),
        update.replacements.len(),
        update.removals.len(),
        update.reusable.len(),
        update.download_bytes,
        update.required_install_free
    );
    purge_work_set(&paths.cache_root, &ranges)?;
    log::debug!("reconcile: stale bundle work set purged");
    preflight(paths, &update, resources.space)?;
    log::debug!("reconcile: preflight passed");
    cancellation_point(cancellation)?;

    let generation = generation()?;
    let root_name = paths
        .managed_root
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(LauncherError::of(FailureCode::UnsafePath))?;
    let staging = paths
        .managed_root
        .with_file_name(format!(".{root_name}.staging-{generation}"));
    let backup_generation = if paths.managed_root.join(super::model::STATE_FILE).is_file() {
        InstallState::load(&paths.managed_root)?
            .generation()
            .to_string()
    } else {
        generation.clone()
    };
    let backup = paths
        .managed_root
        .with_file_name(format!(".{root_name}.backup-{backup_generation}"));
    if staging.exists() || backup.exists() {
        return Err(LauncherError::of(FailureCode::UnresolvedTransaction));
    }
    let journal_path = journal_path(&paths.managed_root)?;
    let mut journal = Journal::new(staging.clone(), backup.clone(), generation.clone(), target);
    write_journal(&journal_path, &journal)?;
    let result: Result<super::model::HealthReport, LauncherError> = (|| {
        fs::create_dir(&staging).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        if paths.managed_root.is_dir() {
            copy_excluded(&paths.managed_root, &staging, cancellation)?;
        }
        let reusable = update
            .reusable
            .iter()
            .map(|path| path.to_ascii_lowercase())
            .collect::<BTreeSet<_>>();
        for file in target
            .files
            .iter()
            .filter(|file| reusable.contains(&file.path.to_ascii_lowercase()))
        {
            cancellation_point(cancellation)?;
            copy_regular(
                &paths.managed_root.join(&file.path),
                &staging.join(&file.path),
            )?;
        }
        let required = target
            .files
            .iter()
            .filter(|file| !reusable.contains(&file.path.to_ascii_lowercase()))
            .collect::<Vec<_>>();
        timings.plan = planning_started.elapsed();
        let acquisition_started = Instant::now();
        obtain_ranges(
            &paths.cache_root,
            &ranges,
            resources.source,
            cancellation,
            progress,
            resources.download_workers,
        )?;
        timings.acquisition = acquisition_started.elapsed();
        let range_paths = range_paths_by_chunk(manifest, &ranges, &paths.cache_root)?;
        let mut completed = 0;
        let total = required.iter().map(|file| file.size()).sum();
        let materialization_started = Instant::now();
        for file in required {
            cancellation_point(cancellation)?;
            let started = completed;
            materialize(
                file,
                manifest,
                &range_paths,
                &local_chunks,
                &staging,
                cancellation,
                &mut |bytes| {
                    progress(OperationProgress {
                        stage: ProgressStage::Materialize,
                        completed: started + bytes,
                        total: Some(total),
                    });
                },
            )?;
            completed += file.size();
        }
        timings.materialize = materialization_started.elapsed();
        let staged_verification_started = Instant::now();
        verify_tree(&staging, target, cancellation, &mut |event| {
            progress(OperationProgress {
                stage: ProgressStage::Verify,
                ..event
            })
        })?;
        timings.staged_verify = staged_verification_started.elapsed();
        InstallState::for_target(target, generation.clone()).write(&staging)?;
        InstallState::load(&staging)?;
        let flushed = Instant::now();
        sync_tree(&staging)?;
        timings.flush = flushed.elapsed();
        commit_step(progress, 1, 5);

        let promotion_started = Instant::now();
        journal.phase = Phase::Backup;
        write_journal(&journal_path, &journal)?;
        if paths.managed_root.exists() {
            if paths
                .managed_root
                .read_dir()
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?
                .next()
                .is_some()
            {
                fs::rename(&paths.managed_root, &backup)
                    .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            } else {
                fs::remove_dir(&paths.managed_root)
                    .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            }
        }
        sync_parent(&paths.managed_root)?;
        commit_step(progress, 2, 5);
        journal.phase = Phase::Promote;
        write_journal(&journal_path, &journal)?;
        fs::rename(&staging, &paths.managed_root)
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        sync_parent(&paths.managed_root)?;
        commit_step(progress, 3, 5);
        timings.promote = promotion_started.elapsed();
        journal.phase = Phase::Validate;
        write_journal(&journal_path, &journal)?;
        let deep_verification_started = Instant::now();
        verify_promoted(
            &paths.managed_root,
            &paths.verification_cache,
            target,
            &generation,
            cancellation,
            &mut |event| {
                progress(OperationProgress {
                    stage: ProgressStage::Commit,
                    ..event
                })
            },
        )?;
        timings.deep_verify = deep_verification_started.elapsed();
        journal.phase = Phase::Commit;
        write_journal(&journal_path, &journal)?;
        journal.phase = Phase::Cleanup;
        write_journal(&journal_path, &journal)?;
        let cleanup_started = Instant::now();
        if backup.exists() {
            remove_tree(&backup)?;
        }
        clear_work_set(&paths.cache_root)?;
        log::debug!("reconcile: bundle work set cleared after commit");
        fs::remove_file(&journal_path).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        sync_parent(&journal_path)?;
        commit_step(progress, 4, 5);
        let report = health::inspect(
            &paths.managed_root,
            &paths.verification_cache,
            target,
            health::VerificationMode::Quick,
            cancellation,
            &mut |event| {
                progress(OperationProgress {
                    stage: ProgressStage::Commit,
                    ..event
                })
            },
        )?;
        timings.cleanup = cleanup_started.elapsed();
        Ok(report)
    })();
    let code = match &result {
        Ok(_) => None,
        Err(error) => Some((*error).code()),
    };
    if let Some(code) = code {
        log::debug!("reconcile failed: code={code}");
    } else {
        log::info!("reconcile substage timings: {timings}");
    }
    if result.is_err() {
        let committed = matches!(read_journal(&journal_path), Ok(value) if matches!(value.phase, Phase::Commit | Phase::Cleanup));
        if !committed {
            let remove_active = matches!(read_journal(&journal_path), Ok(value) if matches!(value.phase, Phase::Promote | Phase::Validate));
            if rollback(&paths.managed_root, &staging, &backup, remove_active).is_ok() {
                let _ = fs::remove_file(&journal_path);
                let _ = sync_parent(&journal_path);
            }
        }
    }
    result
}

pub(crate) fn recover(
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
    cancellation_point(cancellation)?;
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
                cancellation,
                progress,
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

fn reject_mismatched_installed_track(
    root: &Path,
    target: &TrustedTarget,
) -> Result<(), LauncherError> {
    if !root.join(super::model::STATE_FILE).is_file() {
        return Ok(());
    }
    let state = InstallState::load(root)?;
    let target_track = ReleaseTrack::from_state(target.channel.slug(), Some(&target.version_set))
        .expect("trusted target has a validated release track");
    if !state.matches_track(target_track) {
        return Err(LauncherError::of(FailureCode::ForeignInstall));
    }
    Ok(())
}

fn verify_promoted(
    root: &Path,
    verification_cache: &Path,
    target: &TrustedTarget,
    generation: &str,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(OperationProgress),
) -> Result<(), LauncherError> {
    let state = InstallState::load(root)?;
    if state.generation() != generation
        || !state.matches_identity(target)
        || !state.matches_selection(target)
    {
        return Err(LauncherError::of(FailureCode::UnresolvedTransaction));
    }
    let report = health::inspect_tree_cached(
        root,
        verification_cache,
        target,
        generation,
        health::VerificationMode::Deep,
        cancellation,
        progress,
    )?;
    if report.classification != InstallationHealth::Current {
        return Err(LauncherError::of(FailureCode::UnresolvedTransaction));
    }
    Ok(())
}

fn reusable_local_chunks(
    paths: &LauncherPaths,
    target: &TrustedTarget,
    reusable_files: &BTreeSet<String>,
    old_manifest: Option<&AuthenticatedManifest>,
    cancellation: &CancellationToken,
) -> Result<BTreeMap<u64, LocalChunk>, LauncherError> {
    if !paths.managed_root.join(super::model::STATE_FILE).is_file() {
        return Ok(BTreeMap::new());
    }
    let state = InstallState::load(&paths.managed_root)?;
    let mut target_sizes = BTreeMap::new();
    for chunk in target.files.iter().flat_map(|file| &file.chunks) {
        if target_sizes
            .insert(chunk.id, chunk.size)
            .is_some_and(|size| size != chunk.size)
        {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
    }
    let needed = target
        .files
        .iter()
        .filter(|file| !reusable_files.contains(&file.path.to_ascii_lowercase()))
        .flat_map(|file| file.chunks.iter().map(|chunk| chunk.id))
        .collect::<BTreeSet<_>>();
    let mut candidates = Vec::new();
    let legacy_records = state
        .file_records()
        .filter(|record| record.chunk_sizes().is_none())
        .map(|record| (record.path().to_ascii_lowercase(), record))
        .collect::<BTreeMap<_, _>>();

    for record in state.file_records() {
        let recorded_sizes = record.chunk_sizes();
        let manifest_sizes = old_manifest.map(|manifest| {
            record
                .chunk_ids()
                .map(|id| {
                    manifest
                        .chunks
                        .get(&id)
                        .map(|chunk| u64::from(chunk.uncompressed_size))
                })
                .collect::<Option<Vec<_>>>()
        });
        let sizes = match (recorded_sizes, manifest_sizes.flatten()) {
            (Some(sizes), _) => sizes.to_vec(),
            (None, Some(sizes)) => sizes,
            (None, None) => continue,
        };
        let mut offset = 0u64;
        for (id, size) in record.chunk_ids().zip(sizes) {
            if needed.contains(&id) {
                candidates.push((
                    id,
                    LocalChunk {
                        path: paths.managed_root.join(record.path()),
                        offset,
                        size,
                    },
                ));
            }
            offset = offset
                .checked_add(size)
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        }
    }

    // Schema 1 did not record old chunk sizes. Only same-path, same-position
    // chunks can be tested safely, using the target file's known boundaries.
    for file in target
        .files
        .iter()
        .filter(|file| !reusable_files.contains(&file.path.to_ascii_lowercase()))
    {
        let Some(record) = legacy_records.get(&file.path.to_ascii_lowercase()) else {
            continue;
        };
        let old_ids = record.chunk_ids().collect::<Vec<_>>();
        let mut offset = 0u64;
        for (index, chunk) in file.chunks.iter().enumerate() {
            if old_ids.get(index) == Some(&chunk.id) {
                candidates.push((
                    chunk.id,
                    LocalChunk {
                        path: paths.managed_root.join(record.path()),
                        offset,
                        size: chunk.size,
                    },
                ));
            }
            offset = offset
                .checked_add(chunk.size)
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        }
    }

    candidates.sort_by(|(_, left), (_, right)| {
        left.path
            .cmp(&right.path)
            .then_with(|| left.offset.cmp(&right.offset))
    });
    let mut selected = BTreeMap::new();
    let mut open_path = None;
    let mut input = None;
    for (id, source) in candidates {
        if selected.contains_key(&id) {
            continue;
        }
        cancellation_point(cancellation)?;
        if Some(&source.size) != target_sizes.get(&id) {
            continue;
        }
        if open_path.as_ref() != Some(&source.path) {
            input = open_local_file(&source.path)?;
            open_path = Some(source.path.clone());
        }
        let verified = match input.as_mut() {
            Some(input) => verify_open_local_chunk(input, &source, id, cancellation)?,
            None => false,
        };
        if verified {
            selected.insert(id, source);
        }
    }
    Ok(selected)
}

fn load_installed_manifest(
    paths: &LauncherPaths,
    source: &dyn ContentSource,
    cancellation: &CancellationToken,
) -> Result<Option<AuthenticatedManifest>, LauncherError> {
    if !paths.managed_root.join(super::model::STATE_FILE).is_file() {
        return Ok(None);
    }
    let state = InstallState::load(&paths.managed_root)?;
    if state
        .file_records()
        .all(|record| record.chunk_sizes().is_some())
    {
        return Ok(None);
    }
    cancellation_point(cancellation)?;
    let bytes = match source.read_release_manifest(state.release_id(), cancellation) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(None),
        Err(failure) if failure.classification() == FailureCode::Cancelled => {
            return Err(failure);
        }
        Err(error) => {
            log::debug!(
                "installed manifest unavailable for chunk reuse: {}",
                error.code()
            );
            return Ok(None);
        }
    };
    cancellation_point(cancellation)?;
    let key = PinnedRmanKey::load()?;
    let manifest = match parse_rman(&bytes, &key) {
        Ok(manifest) => manifest,
        Err(error) => {
            log::debug!(
                "installed manifest is not trusted for chunk reuse: {}",
                error.code()
            );
            return Ok(None);
        }
    };
    if manifest.id != state.release_id()
        || manifest.sha256 != state.manifest_sha256()
        || manifest.version != state.rman_version()
    {
        return Ok(None);
    }
    Ok(Some(manifest))
}

fn open_local_file(path: &Path) -> Result<Option<File>, LauncherError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(LauncherError::of(FailureCode::Filesystem)),
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Ok(None);
    }
    File::open(path)
        .map(Some)
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))
}

fn verify_open_local_chunk(
    file: &mut File,
    source: &LocalChunk,
    id: u64,
    cancellation: &CancellationToken,
) -> Result<bool, LauncherError> {
    let metadata = file
        .metadata()
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    if source
        .offset
        .checked_add(source.size)
        .is_none_or(|end| end > metadata.len())
    {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(source.offset))
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    let Some(digest) = health::hash_chunk(file, source.size, cancellation)? else {
        return Ok(false);
    };
    Ok(u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap()) == id)
}

fn download_ranges(
    manifest: &AuthenticatedManifest,
    target: &TrustedTarget,
    reusable_files: &BTreeSet<String>,
    local_chunks: &BTreeMap<u64, LocalChunk>,
) -> Result<Vec<DownloadRange>, LauncherError> {
    let bundles = manifest
        .bundles
        .iter()
        .map(|bundle| (bundle.id, bundle))
        .collect::<BTreeMap<_, _>>();
    let missing = target
        .files
        .iter()
        .filter(|file| !reusable_files.contains(&file.path.to_ascii_lowercase()))
        .flat_map(|file| file.chunks.iter().map(|chunk| chunk.id))
        .filter(|id| !local_chunks.contains_key(id))
        .collect::<BTreeSet<_>>();
    let mut by_bundle: BTreeMap<u64, Vec<(u64, u64)>> = BTreeMap::new();
    for id in missing {
        let chunk = manifest
            .chunks
            .get(&id)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        let bundle = bundles
            .get(&chunk.bundle_id)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        let end = chunk
            .offset
            .checked_add(u64::from(chunk.compressed_size))
            .and_then(|end| end.checked_sub(1))
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        if end >= bundle.payload_size() {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        by_bundle
            .entry(chunk.bundle_id)
            .or_default()
            .push((chunk.offset, end));
    }

    let mut result = Vec::new();
    for (bundle_id, mut chunks) in by_bundle {
        chunks.sort_unstable();
        let bundle = bundles[&bundle_id];
        let mut current: Option<(u64, u64)> = None;
        for (start, end) in chunks {
            match current {
                Some((old_start, old_end))
                    if start.saturating_sub(old_end.saturating_add(1)) <= RANGE_MERGE_GAP =>
                {
                    current = Some((old_start, old_end.max(end)));
                }
                Some((old_start, old_end)) => {
                    result.push(DownloadRange {
                        bundle_id,
                        bundle_size: bundle.size(),
                        start: old_start,
                        end: old_end,
                    });
                    current = Some((start, end));
                }
                None => current = Some((start, end)),
            }
        }
        if let Some((start, end)) = current {
            result.push(DownloadRange {
                bundle_id,
                bundle_size: bundle.size(),
                start,
                end,
            });
        }
    }
    Ok(result)
}

fn retained_range_bytes(cache: &Path, range: &DownloadRange) -> Result<u64, LauncherError> {
    let path = range.path(cache);
    let partial = path.with_extension("range.part");
    reject_symlink(&path)?;
    reject_symlink(&partial)?;
    match fs::metadata(&path) {
        Ok(metadata) if metadata.is_file() && metadata.len() == range.len() => {
            return Ok(range.len());
        }
        Ok(metadata) if !metadata.is_file() => {
            return Err(LauncherError::of(FailureCode::UnsafePath));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(LauncherError::of(FailureCode::Filesystem)),
    }
    match fs::metadata(partial) {
        Ok(metadata) if metadata.is_file() && metadata.len() < range.len() => Ok(metadata.len()),
        Ok(metadata) if metadata.is_file() => Ok(0),
        Ok(_) => Err(LauncherError::of(FailureCode::UnsafePath)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(_) => Err(LauncherError::of(FailureCode::Filesystem)),
    }
}

struct ProgressWriter<'a> {
    inner: &'a mut File,
    progress: mpsc::Sender<DownloadMessage>,
}

impl Write for ProgressWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(bytes)?;
        let _ = self.progress.send(DownloadMessage::Bytes(written as u64));
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

enum DownloadMessage {
    Bytes(u64),
    Done(Result<(), LauncherError>),
}

fn obtain_ranges(
    cache: &Path,
    ranges: &[DownloadRange],
    source: &dyn ContentSource,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(OperationProgress),
    download_workers: usize,
) -> Result<(), LauncherError> {
    fs::create_dir_all(cache).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    let total = ranges.iter().map(DownloadRange::len).sum::<u64>();
    let mut completed = ranges.iter().try_fold(0u64, |total, range| {
        retained_range_bytes(cache, range).and_then(|retained| {
            total
                .checked_add(retained)
                .ok_or(LauncherError::of(FailureCode::InsufficientSpace))
        })
    })?;
    if total > 0 {
        progress(OperationProgress {
            stage: ProgressStage::Download,
            completed,
            total: Some(total),
        });
    }
    let queue = Arc::new(Mutex::new(VecDeque::from(ranges.to_vec())));
    let failed = Arc::new(AtomicBool::new(false));
    let (sender, receiver) = mpsc::channel();
    let workers = download_workers.min(ranges.len());
    thread::scope(|scope| {
        for _ in 0..workers {
            let queue = Arc::clone(&queue);
            let failed = Arc::clone(&failed);
            let sender = sender.clone();
            scope.spawn(move || {
                let result = loop {
                    if failed.load(Ordering::Acquire) {
                        break Ok(());
                    }
                    let range = match queue.lock() {
                        Ok(mut queue) => queue.pop_front(),
                        Err(_) => break Err(LauncherError::of(FailureCode::Filesystem)),
                    };
                    let Some(range) = range else { break Ok(()) };
                    if let Err(error) = obtain_range(cache, &range, source, cancellation, &sender) {
                        failed.store(true, Ordering::Release);
                        break Err(error);
                    }
                };
                let _ = sender.send(DownloadMessage::Done(result));
            });
        }
        drop(sender);
        let mut done = 0;
        let mut error = None;
        while done < workers {
            match receiver.recv() {
                Ok(DownloadMessage::Bytes(bytes)) => {
                    completed = completed.saturating_add(bytes).min(total);
                    progress(OperationProgress {
                        stage: ProgressStage::Download,
                        completed,
                        total: Some(total),
                    });
                }
                Ok(DownloadMessage::Done(result)) => {
                    done += 1;
                    if let Err(failure) = result
                        && error.is_none()
                    {
                        error = Some(failure);
                    }
                }
                Err(_) => {
                    error.get_or_insert(LauncherError::of(FailureCode::Filesystem));
                    break;
                }
            }
        }
        error.map_or(Ok(()), Err)
    })
}

fn obtain_range(
    cache: &Path,
    range: &DownloadRange,
    source: &dyn ContentSource,
    cancellation: &CancellationToken,
    progress: &mpsc::Sender<DownloadMessage>,
) -> Result<(), LauncherError> {
    let path = range.path(cache);
    let partial = path.with_extension("range.part");
    reject_symlink(&path)?;
    reject_symlink(&partial)?;
    if path.is_file() {
        if fs::metadata(&path)
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?
            .len()
            == range.len()
        {
            return Ok(());
        }
        fs::remove_file(&path).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    } else if path.exists() {
        return Err(LauncherError::of(FailureCode::UnsafePath));
    }
    let mut retained = match fs::metadata(&partial) {
        Ok(metadata) if metadata.is_file() => metadata.len(),
        Ok(_) => return Err(LauncherError::of(FailureCode::UnsafePath)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(_) => return Err(LauncherError::of(FailureCode::Filesystem)),
    };
    if retained >= range.len() {
        fs::remove_file(&partial).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        retained = 0;
    }
    cancellation_point(cancellation)?;
    if retained < range.len() {
        let request_start = range
            .start
            .checked_add(retained)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        let mut output = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&partial)
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        let response = {
            let mut sink = ProgressWriter {
                inner: &mut output,
                progress: progress.clone(),
            };
            source.read_bundle_range(
                range.bundle_id,
                request_start,
                range.end,
                &mut sink,
                cancellation,
                &mut |_| {},
            )?
        };
        cancellation_point(cancellation)?;
        if response.start != request_start
            || response.end != range.end
            || response.total != range.bundle_size
            || fs::metadata(&partial)
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?
                .len()
                != range.len()
        {
            return Err(LauncherError::of(FailureCode::RetryableNetwork));
        }
        output
            .sync_all()
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    }
    fs::rename(&partial, &path).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    sync_directory(cache)
}

#[derive(Clone, Debug)]
struct RangeLocation {
    path: PathBuf,
    base_offset: u64,
}

fn range_paths_by_chunk(
    manifest: &AuthenticatedManifest,
    ranges: &[DownloadRange],
    cache: &Path,
) -> Result<BTreeMap<u64, RangeLocation>, LauncherError> {
    let mut result = BTreeMap::new();
    for (id, chunk) in &manifest.chunks {
        let end = chunk
            .offset
            .checked_add(u64::from(chunk.compressed_size))
            .and_then(|end| end.checked_sub(1))
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        if let Some(range) = ranges.iter().find(|range| {
            range.bundle_id == chunk.bundle_id && range.start <= chunk.offset && range.end >= end
        }) {
            result.insert(
                *id,
                RangeLocation {
                    path: range.path(cache),
                    base_offset: range.start,
                },
            );
        }
    }
    Ok(result)
}

fn bundle_id_from_name(name: &std::ffi::OsStr) -> Option<u64> {
    let name = name.to_str()?;
    if let Some(id) = name
        .strip_suffix(".bundle.part")
        .or_else(|| name.strip_suffix(".bundle"))
    {
        return (id.len() == 16)
            .then(|| u64::from_str_radix(id, 16).ok())
            .flatten();
    }
    let stem = name
        .strip_suffix(".range.part")
        .or_else(|| name.strip_suffix(".range"))?;
    let (id, coordinates) = stem.split_once('.')?;
    let (start, end) = coordinates.split_once('-')?;
    if id.len() != 16 || start.len() != 16 || end.len() != 16 {
        return None;
    }
    let id = u64::from_str_radix(id, 16).ok()?;
    let start = u64::from_str_radix(start, 16).ok()?;
    let end = u64::from_str_radix(end, 16).ok()?;
    (start <= end).then_some(id)
}

fn work_set_entries(cache: &Path) -> Result<Vec<(u64, PathBuf)>, LauncherError> {
    let mut entries = Vec::new();
    match fs::read_dir(cache) {
        Ok(read) => {
            for entry in read {
                let entry = entry.map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
                let path = entry.path();
                let Some(id) = path.file_name().and_then(bundle_id_from_name) else {
                    continue;
                };
                let file_type = entry
                    .file_type()
                    .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
                if file_type.is_symlink() || !file_type.is_file() {
                    return Err(LauncherError::of(FailureCode::UnsafePath));
                }
                entries.push((id, path));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(LauncherError::of(FailureCode::Filesystem)),
    }
    Ok(entries)
}

fn purge_work_set(cache: &Path, ranges: &[DownloadRange]) -> Result<(), LauncherError> {
    let keep = ranges
        .iter()
        .flat_map(|range| {
            let complete = range.path(cache);
            let partial = complete.with_extension("range.part");
            [complete, partial]
        })
        .collect::<BTreeSet<_>>();
    for (_, path) in work_set_entries(cache)? {
        if !keep.contains(&path) {
            fs::remove_file(path).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        }
    }
    Ok(())
}

fn clear_work_set(cache: &Path) -> Result<(), LauncherError> {
    for (_, path) in work_set_entries(cache)? {
        fs::remove_file(path).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    }
    Ok(())
}

/// Unique per-file temp name: appending to the full file name (not
/// `with_extension`) keeps `a.pak` and `a.ucas` temp files distinct, so the
/// staging temp path can never alias a sibling file.
fn materialize_temporary(destination: &Path) -> PathBuf {
    let mut name = destination.as_os_str().to_os_string();
    name.push(".spatula-part");
    destination.with_file_name(name)
}

fn materialize(
    file: &ManagedFile,
    manifest: &AuthenticatedManifest,
    ranges: &BTreeMap<u64, RangeLocation>,
    local_chunks: &BTreeMap<u64, LocalChunk>,
    staging: &Path,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(u64),
) -> Result<(), LauncherError> {
    let destination = staging.join(&file.path);
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            log::debug!(
                "materialize create_dir_all failed: path={} os_error={error}",
                parent.display()
            );
            LauncherError::of(FailureCode::Filesystem)
        })?;
    }
    let temporary = materialize_temporary(&destination);
    let result = (|| {
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|error| {
                log::debug!(
                    "materialize open temporary failed: path={} os_error={error}",
                    temporary.display()
                );
                LauncherError::of(FailureCode::Filesystem)
            })?;
        let mut local_inputs = BTreeMap::new();
        let mut done = 0u64;
        for expected in &file.chunks {
            if let Some(local) = local_chunks.get(&expected.id) {
                if !local_inputs.contains_key(&local.path) {
                    let input = open_local_file(&local.path)?
                        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
                    local_inputs.insert(local.path.clone(), input);
                }
                copy_local_chunk(
                    local,
                    expected.id,
                    local_inputs
                        .get_mut(&local.path)
                        .ok_or(LauncherError::of(FailureCode::Filesystem))?,
                    &mut output,
                    cancellation,
                    &mut |bytes| progress(done + bytes),
                )?;
            } else {
                let chunk = manifest
                    .chunks
                    .get(&expected.id)
                    .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
                let range = ranges
                    .get(&expected.id)
                    .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
                if let Err(error) = decode_chunk_to_at(
                    &range.path,
                    range.base_offset,
                    chunk,
                    &mut output,
                    cancellation,
                    &mut |bytes| progress(done + bytes),
                ) {
                    log::debug!(
                        "range decode failed: bundle={:016X} chunk={:016X} range_base={} code={}",
                        chunk.bundle_id,
                        chunk.id,
                        range.base_offset,
                        error.code()
                    );
                    if matches!(error.classification(), FailureCode::UntrustedRelease) {
                        fs::remove_file(&range.path)
                            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
                    }
                    return Err(error);
                }
            }
            done += expected.size;
        }
        fs::rename(&temporary, &destination).map_err(|error| {
            log::debug!(
                "materialize rename failed: path={} os_error={error}",
                destination.display()
            );
            LauncherError::of(FailureCode::Filesystem)
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn copy_local_chunk(
    source: &LocalChunk,
    expected_id: u64,
    input: &mut File,
    sink: &mut dyn Write,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(u64),
) -> Result<(), LauncherError> {
    let metadata = input
        .metadata()
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    if source
        .offset
        .checked_add(source.size)
        .is_none_or(|end| end > metadata.len())
    {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    input
        .seek(SeekFrom::Start(source.offset))
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    let mut remaining = source.size;
    let mut copied = 0u64;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0u8; 64 * 1024];
    while remaining > 0 {
        cancellation_point(cancellation)?;
        let wanted = usize::try_from(remaining.min(buffer.len() as u64)).unwrap();
        let read = input
            .read(&mut buffer[..wanted])
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        if read == 0 {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        hasher.update(&buffer[..read]);
        sink.write_all(&buffer[..read])
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        copied += read as u64;
        remaining -= read as u64;
        progress(copied);
    }
    let digest = hasher.finalize();
    if u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap()) != expected_id {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    Ok(())
}

fn verify_tree(
    root: &Path,
    target: &TrustedTarget,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(OperationProgress),
) -> Result<(), LauncherError> {
    let report = health::inspect_tree(root, target, cancellation, progress)?;
    if report.classification != InstallationHealth::Current {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    Ok(())
}

fn verify_file(
    path: &Path,
    expected: &ManagedFile,
    cancellation: &CancellationToken,
) -> Result<bool, LauncherError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(LauncherError::of(FailureCode::Filesystem)),
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Ok(false);
    }
    let mut input = File::open(path).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    for chunk in &expected.chunks {
        let digest = match health::hash_chunk(&mut input, chunk.size, cancellation)? {
            Some(digest) => digest,
            None => return Ok(false),
        };
        if u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap()) != chunk.id {
            return Ok(false);
        }
    }
    let mut trailing = [0];
    Ok(input
        .read(&mut trailing)
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))?
        == 0)
}

fn copy_regular(source: &Path, destination: &Path) -> Result<(), LauncherError> {
    let metadata =
        fs::symlink_metadata(source).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(LauncherError::of(FailureCode::UnsafePath));
    }
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    }
    copy_regular_data(source, destination, &metadata)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn copy_regular_data(
    source: &Path,
    destination: &Path,
    metadata: &fs::Metadata,
) -> Result<(), LauncherError> {
    use std::os::fd::AsRawFd;

    const FICLONE: libc::c_ulong = 0x4004_9409;
    let input = File::open(source).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    let output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    let cloned = unsafe { libc::ioctl(output.as_raw_fd(), FICLONE, input.as_raw_fd()) } == 0;
    if cloned && fs::set_permissions(destination, metadata.permissions()).is_ok() {
        return Ok(());
    }
    drop(output);
    fs::remove_file(destination).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    fs::copy(source, destination).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn copy_regular_data(
    source: &Path,
    destination: &Path,
    _metadata: &fs::Metadata,
) -> Result<(), LauncherError> {
    fs::copy(source, destination).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    Ok(())
}

fn copy_excluded(
    source: &Path,
    staging: &Path,
    cancellation: &CancellationToken,
) -> Result<(), LauncherError> {
    for relative in EXCLUDED_PATHS {
        let path = source.join(relative);
        if path.exists() {
            copy_directory(&path, &staging.join(relative), cancellation)?;
        }
    }
    Ok(())
}

fn copy_directory(
    source: &Path,
    destination: &Path,
    cancellation: &CancellationToken,
) -> Result<(), LauncherError> {
    cancellation_point(cancellation)?;
    let metadata =
        fs::symlink_metadata(source).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(LauncherError::of(FailureCode::UnsafePath));
    }
    fs::create_dir_all(destination).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    for entry in fs::read_dir(source).map_err(|_| LauncherError::of(FailureCode::Filesystem))? {
        let entry = entry.map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        let metadata = fs::symlink_metadata(entry.path())
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        if metadata.file_type().is_symlink() {
            return Err(LauncherError::of(FailureCode::UnsafePath));
        }
        if metadata.is_dir() {
            copy_directory(
                &entry.path(),
                &destination.join(entry.file_name()),
                cancellation,
            )?;
        } else if metadata.is_file() {
            copy_regular(&entry.path(), &destination.join(entry.file_name()))?;
        } else {
            return Err(LauncherError::of(FailureCode::UnsafePath));
        }
    }
    Ok(())
}

fn sync_tree(root: &Path) -> Result<(), LauncherError> {
    for entry in fs::read_dir(root).map_err(|_| LauncherError::of(FailureCode::Filesystem))? {
        let entry = entry.map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        let metadata = fs::symlink_metadata(entry.path())
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        if metadata.is_dir() {
            sync_tree(&entry.path())?;
        } else if metadata.is_file() {
            #[cfg(windows)]
            let file = OpenOptions::new().write(true).open(entry.path());
            #[cfg(not(windows))]
            let file = File::open(entry.path());
            file.and_then(|file| file.sync_all())
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        }
    }
    sync_directory(root)
}

fn tree_bytes(root: &Path) -> Result<u64, LauncherError> {
    let mut total = 0u64;
    for entry in fs::read_dir(root).map_err(|_| LauncherError::of(FailureCode::Filesystem))? {
        let entry = entry.map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        let metadata = fs::symlink_metadata(entry.path())
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        if metadata.file_type().is_symlink() {
            return Err(LauncherError::of(FailureCode::UnsafePath));
        }
        total = total
            .checked_add(if metadata.is_dir() {
                tree_bytes(&entry.path())?
            } else if metadata.is_file() {
                metadata.len()
            } else {
                return Err(LauncherError::of(FailureCode::UnsafePath));
            })
            .ok_or(LauncherError::of(FailureCode::InsufficientSpace))?;
    }
    Ok(total)
}

fn remove_tree(path: &Path) -> Result<(), LauncherError> {
    if fs::symlink_metadata(path)
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))?
        .file_type()
        .is_symlink()
    {
        return Err(LauncherError::of(FailureCode::UnsafePath));
    }
    fs::remove_dir_all(path).map_err(|_| LauncherError::of(FailureCode::Filesystem))
}

fn rollback(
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

struct RootLock {
    file: File,
}

impl RootLock {
    fn acquire(root: &Path) -> Result<Self, LauncherError> {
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
enum Phase {
    Prepare,
    Backup,
    Promote,
    Validate,
    Commit,
    Cleanup,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    schema: u32,
    phase: Phase,
    staging: PathBuf,
    backup: PathBuf,
    generation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    channel: Option<TftChannel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version_set: Option<String>,
}

impl Journal {
    fn new(staging: PathBuf, backup: PathBuf, generation: String, target: &TrustedTarget) -> Self {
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

pub(crate) fn journal_path(root: &Path) -> Result<PathBuf, LauncherError> {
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

fn write_journal(path: &Path, journal: &Journal) -> Result<(), LauncherError> {
    let bytes =
        serde_json::to_vec(journal).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    durable_replace(path, &bytes)
}

fn read_journal(path: &Path) -> Result<Journal, LauncherError> {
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

pub(crate) fn durable_replace(path: &Path, bytes: &[u8]) -> Result<(), LauncherError> {
    let parent = path
        .parent()
        .ok_or(LauncherError::of(FailureCode::UnsafePath))?;
    fs::create_dir_all(parent).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    let temporary = path.with_extension(format!("{}.tmp", generation()?));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        file.write_all(bytes)
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        file.sync_all()
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        replace_file(&temporary, path)?;
        sync_directory(parent)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn sync_parent(path: &Path) -> Result<(), LauncherError> {
    sync_directory(
        path.parent()
            .ok_or(LauncherError::of(FailureCode::UnsafePath))?,
    )
}

#[cfg(unix)]
fn sync_directory(path: &Path) -> Result<(), LauncherError> {
    File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))
}

#[cfg(windows)]
fn sync_directory(_path: &Path) -> Result<(), LauncherError> {
    Ok(())
}

fn generation() -> Result<String, LauncherError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn cancellation_point(cancellation: &CancellationToken) -> Result<(), LauncherError> {
    if cancellation.is_cancelled() {
        Err(LauncherError::of(FailureCode::Cancelled))
    } else {
        Ok(())
    }
}

fn reject_symlink(path: &Path) -> Result<(), LauncherError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(LauncherError::of(FailureCode::UnsafePath))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(LauncherError::of(FailureCode::Filesystem)),
    }
}

fn release_order(value: &str) -> Option<[u64; 4]> {
    let value = value.strip_prefix("rls-")?;
    let mut parts = value.split(['.', '-']);
    let mut result = [0; 4];
    for item in &mut result {
        *item = parts.next()?.parse().ok()?;
    }
    Some(result)
}

fn release_order_from_state(state: &InstallState) -> Option<[u64; 4]> {
    release_order(state.release_version())
}

#[cfg(unix)]
fn replace_file(source: &Path, destination: &Path) -> Result<(), LauncherError> {
    fs::rename(source, destination).map_err(|_| LauncherError::of(FailureCode::Filesystem))
}

#[cfg(windows)]
fn replace_file(source: &Path, destination: &Path) -> Result<(), LauncherError> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    let source = source
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let destination = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let result = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(LauncherError::of(FailureCode::Filesystem))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updater::parsing::{Bundle, RmanChunk};
    use crate::updater::{Chunk, ManagedFile};
    use tempfile::TempDir;

    #[test]
    fn sync_tree_flushes_nested_files_without_changing_contents() {
        let temporary = TempDir::new().unwrap();
        let nested = temporary.path().join("nested");
        fs::create_dir(&nested).unwrap();
        let path = nested.join("staged.bin");
        let content = b"staged content";
        fs::write(&path, content).unwrap();

        sync_tree(temporary.path()).unwrap();

        assert_eq!(fs::read(path).unwrap(), content);
    }

    fn encoded_chunk(content: &[u8], bundle_id: u64, offset: u64) -> (RmanChunk, Vec<u8>) {
        let digest = blake3::hash(content);
        let id = u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap());
        let compressed = zstd::encode_all(std::io::Cursor::new(content), 3).unwrap();
        (
            RmanChunk {
                id,
                bundle_id,
                offset,
                compressed_size: compressed.len() as u32,
                uncompressed_size: content.len() as u32,
            },
            compressed,
        )
    }

    fn scenario() -> (
        AuthenticatedManifest,
        TrustedTarget,
        Vec<u8>,
        Vec<u8>,
        Vec<u8>,
        TempDir,
    ) {
        let content_a = (0..100).map(|i| (i * 7 % 251) as u8).collect::<Vec<_>>();
        let content_b = (0..400).map(|i| (i * 13 % 253) as u8).collect::<Vec<_>>();
        let (chunk_a, compressed_a) = encoded_chunk(&content_a, 1, 0);
        let (chunk_b, compressed_b) = encoded_chunk(&content_b, 1, compressed_a.len() as u64);
        let chunks = BTreeMap::from([(chunk_a.id, chunk_a), (chunk_b.id, chunk_b)]);
        let manifest = AuthenticatedManifest {
            version: [2, 1],
            id: 1,
            sha256: "1".repeat(64),
            bundles: vec![Bundle {
                id: 1,
                chunks: chunks.values().copied().collect(),
            }],
            chunks,
            flags: BTreeMap::new(),
            files: Vec::new(),
        };
        let target = TrustedTarget {
            channel: crate::channel::TftChannel::Pbe,
            version_set: "pbe-global".to_owned(),
            release_id: 1,
            release_version: "test".to_string(),
            manifest_sha256: "1".repeat(64),
            rman_version: [2, 1],
            locale: "en_US".to_string(),
            components: Vec::new(),
            files: vec![
                ManagedFile::new(
                    "one.bin",
                    vec![Chunk {
                        id: chunk_a.id,
                        size: content_a.len() as u64,
                    }],
                ),
                ManagedFile::new(
                    "three.bin",
                    vec![
                        Chunk {
                            id: chunk_b.id,
                            size: content_b.len() as u64,
                        },
                        Chunk {
                            id: chunk_a.id,
                            size: content_a.len() as u64,
                        },
                    ],
                ),
                ManagedFile::new(
                    "two.bin",
                    vec![Chunk {
                        id: chunk_b.id,
                        size: content_b.len() as u64,
                    }],
                ),
            ],
        };
        let temporary = TempDir::new().unwrap();
        let mut payload = compressed_a;
        payload.extend_from_slice(&compressed_b);
        (manifest, target, content_a, content_b, payload, temporary)
    }

    fn write_ranges(cache: &Path, ranges: &[DownloadRange], payload: &[u8]) {
        fs::create_dir_all(cache).unwrap();
        for range in ranges {
            let start = usize::try_from(range.start).unwrap();
            let end = usize::try_from(range.end).unwrap();
            fs::write(range.path(cache), &payload[start..=end]).unwrap();
        }
    }

    fn range_paths(
        manifest: &AuthenticatedManifest,
        target: &TrustedTarget,
        cache: &Path,
        payload: &[u8],
    ) -> (Vec<DownloadRange>, BTreeMap<u64, RangeLocation>) {
        let ranges = download_ranges(manifest, target, &BTreeSet::new(), &BTreeMap::new()).unwrap();
        write_ranges(cache, &ranges, payload);
        let paths = range_paths_by_chunk(manifest, &ranges, cache).unwrap();
        (ranges, paths)
    }

    #[test]
    fn materialize_reconstructs_files_with_monotonic_progress() {
        let (manifest, target, content_a, content_b, payload, temporary) = scenario();
        let cache = temporary.path().join("cache");
        let (_, range_paths) = range_paths(&manifest, &target, &cache, &payload);
        let local = BTreeMap::new();
        let staging = temporary.path().join("staging");
        for file in &target.files {
            let mut steps = Vec::new();
            materialize(
                file,
                &manifest,
                &range_paths,
                &local,
                &staging,
                &CancellationToken::new(),
                &mut |bytes| steps.push(bytes),
            )
            .unwrap();
            assert_eq!(
                *steps.last().unwrap(),
                file.size(),
                "{} must reach its full size",
                file.path
            );
            assert!(
                steps.windows(2).all(|pair| pair[1] >= pair[0]),
                "{} progress must be monotonic",
                file.path
            );
        }
        assert_eq!(fs::read(staging.join("one.bin")).unwrap(), content_a);
        assert_eq!(fs::read(staging.join("two.bin")).unwrap(), content_b);
        let mut expected_three = content_b.clone();
        expected_three.extend_from_slice(&content_a);
        assert_eq!(fs::read(staging.join("three.bin")).unwrap(), expected_three);
    }

    #[test]
    fn materialize_rejects_an_unknown_chunk() {
        let (manifest, target, _, _, payload, temporary) = scenario();
        let cache = temporary.path().join("cache");
        let (_, range_paths) = range_paths(&manifest, &target, &cache, &payload);
        let local = BTreeMap::new();
        let missing = ManagedFile::new(
            "missing.bin",
            vec![Chunk {
                id: u64::MAX,
                size: 64,
            }],
        );
        let result = materialize(
            &missing,
            &manifest,
            &range_paths,
            &local,
            temporary.path(),
            &CancellationToken::new(),
            &mut |_| {},
        );
        assert!(matches!(
            result,
            Err(failure) if failure.classification() == FailureCode::UntrustedRelease
        ));
    }

    #[test]
    fn materialize_keeps_temp_names_unique_for_shared_stem_files() {
        let temporary = TempDir::new().unwrap();
        let content_a = (0..9000).map(|i| (i * 7 % 251) as u8).collect::<Vec<_>>();
        let content_b = (0..5000).map(|i| (i * 13 % 253) as u8).collect::<Vec<_>>();
        let (chunk_a, compressed_a) = encoded_chunk(&content_a, 1, 0);
        let (chunk_b, compressed_b) = encoded_chunk(&content_b, 1, compressed_a.len() as u64);
        let chunks = BTreeMap::from([(chunk_a.id, chunk_a), (chunk_b.id, chunk_b)]);
        let manifest = AuthenticatedManifest {
            version: [2, 1],
            id: 1,
            sha256: "1".repeat(64),
            bundles: vec![Bundle {
                id: 1,
                chunks: chunks.values().copied().collect(),
            }],
            chunks,
            flags: BTreeMap::new(),
            files: Vec::new(),
        };
        let target = TrustedTarget {
            channel: crate::channel::TftChannel::Pbe,
            version_set: "pbe-global".to_owned(),
            release_id: 1,
            release_version: "test".to_string(),
            manifest_sha256: "1".repeat(64),
            rman_version: [2, 1],
            locale: "en_US".to_string(),
            components: Vec::new(),
            files: vec![
                ManagedFile::new(
                    "TFT/Content/Paks/pakchunk1-WindowsClient.pak",
                    vec![Chunk {
                        id: chunk_a.id,
                        size: chunk_a.uncompressed_size as u64,
                    }],
                ),
                ManagedFile::new(
                    "TFT/Content/Paks/pakchunk1-WindowsClient.ucas",
                    vec![Chunk {
                        id: chunk_b.id,
                        size: chunk_b.uncompressed_size as u64,
                    }],
                ),
            ],
        };
        let mut payload = compressed_a;
        payload.extend_from_slice(&compressed_b);
        let cache = temporary.path().join("cache");
        let (_, range_paths) = range_paths(&manifest, &target, &cache, &payload);
        let local = BTreeMap::new();
        let staging = temporary.path().join("staging");
        for file in &target.files {
            materialize(
                file,
                &manifest,
                &range_paths,
                &local,
                &staging,
                &CancellationToken::new(),
                &mut |_| {},
            )
            .unwrap();
        }
        assert_eq!(
            fs::read(staging.join("TFT/Content/Paks/pakchunk1-WindowsClient.pak")).unwrap(),
            content_a
        );
        assert_eq!(
            fs::read(staging.join("TFT/Content/Paks/pakchunk1-WindowsClient.ucas")).unwrap(),
            content_b
        );
    }
}
