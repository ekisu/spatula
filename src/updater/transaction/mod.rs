//! Coordinates one locked update, from recovery through verified promotion and cleanup.

mod download;
mod files;
mod journal;
mod local;
mod materialize;
mod pipeline;
mod planning;
mod ranges;
#[cfg(test)]
mod tests;
mod verification;

use self::files::{generation, remove_tree, staging_io, sync_parent, sync_tree};
use self::journal::{
    Journal, Phase, RootLock, journal_path, read_journal, recover, rollback, write_journal,
};
use self::local::load_installed_manifest;
use self::pipeline::{MaterializePass, stage_pipeline};
use self::planning::{plan_with_old_manifest, preflight};
use self::ranges::{RangeStore, clear_work_set, purge_work_set};
use self::verification::{verify_promoted, verify_tree};
use crate::channel::ReleaseTrack;
use crate::config::LauncherPaths;
use crate::error::{FailureCode, LauncherError};
use crate::operation::{CancellationToken, OperationProgress, ProgressStage};
use crate::updater::health;
use crate::updater::model::{
    Chunk, HealthReport, InstallationHealth, STATE_FILE, TrustedTarget, UpdatePlan,
};
use crate::updater::parsing::AuthenticatedManifest;
use crate::updater::state::InstallState;
pub(crate) use files::stage_replace;
pub(crate) use journal::{has_journal, journal_release_track};
pub(crate) use planning::{plan, plan_with_source};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

static ZERO_BLOCK: [u8; 64 * 1024] = [0; 64 * 1024];
pub const DEFAULT_DOWNLOAD_WORKERS: usize = 4;

pub struct ReconcileResources<'a> {
    pub source: &'a dyn ContentSource,
    pub space: &'a dyn SpaceProbe,
    pub download_workers: usize,
}

/// Per-substage wall time for one reconcile, used to identify which phase
/// dominates the install critical path. `plan` is initial health inspection,
/// reuse planning, and staging setup before any download; `acquisition` the
/// verified range downloads; `materialize` staged file reconstruction;
/// `staged_verify` the full staging tree check; `flush` the durability barrier
/// that makes the staged tree crash-safe; `promote` the backup/promote renames;
/// `deep_verify` the active validation (with in-memory staging stamps when available); and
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
    optimistic_stamp: Option<Arc<[u8]>>,
}

struct CloneSource {
    path: PathBuf,
    retained: Vec<bool>,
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
    clone_sources: BTreeMap<String, CloneSource>,
    exempt: ChunkExemptions,
    deferred_reusables: HashSet<String>,
    has_optimistic_sources: bool,
    reflink_supported: Option<bool>,
}

#[derive(Clone, Copy)]
enum ClonePlanning {
    VerifySources,
    DeferToStaging,
}

#[derive(Default)]
struct ChunkExemptions {
    zeros: ZeroChunks,
    deferred: HashSet<u64>,
}

impl ChunkExemptions {
    fn needs_source(&self, chunk: &Chunk) -> bool {
        !self.zeros.contains(chunk) && !self.deferred.contains(&chunk.id)
    }
}

#[derive(Default)]
struct ZeroChunks(BTreeMap<u64, u64>);

impl ZeroChunks {
    fn from_manifest(manifest: &AuthenticatedManifest) -> Self {
        static KNOWN: OnceLock<Vec<Chunk>> = OnceLock::new();
        // Derive the same power-of-two zero IDs as RPatch, using our own hash.
        let known = KNOWN.get_or_init(|| {
            let mut hasher = blake3::Hasher::new();
            let mut previous = 0;
            (0..24)
                .map(|power| {
                    let size = 1 << power;
                    let mut remaining = size - previous;
                    while remaining > 0 {
                        let n = remaining.min(ZERO_BLOCK.len());
                        hasher.update(&ZERO_BLOCK[..n]);
                        remaining -= n;
                    }
                    previous = size;
                    let hash = hasher.finalize();
                    Chunk {
                        id: u64::from_le_bytes(hash.as_bytes()[..8].try_into().unwrap()),
                        size: size as u64,
                    }
                })
                .collect()
        });
        Self(
            known
                .iter()
                .filter(|chunk| {
                    manifest.chunks.get(&chunk.id).is_some_and(|record| {
                        record.id == chunk.id && u64::from(record.uncompressed_size) == chunk.size
                    })
                })
                .map(|chunk| (chunk.id, chunk.size))
                .collect(),
        )
    }

    fn contains(&self, chunk: &Chunk) -> bool {
        self.0.get(&chunk.id) == Some(&chunk.size)
    }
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

const LOCAL_INPUT_BUFFER: usize = 64 * 1024;
const MATERIALIZE_WRITE_BUFFER: usize = 256 * 1024;
enum PipelineMsg {
    DlBytes(u64),
    DlDone(Result<(), LauncherError>),
    MatBytes(u64),
    UncheckedClone(usize),
    NeedsRetry,
    StageDone(Result<(), LauncherError>),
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
) -> Result<HealthReport, LauncherError> {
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
    cancellation.check()?;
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
        &mut |event| {
            progress(OperationProgress {
                stage: ProgressStage::Inspect,
                ..event
            })
        },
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
    let installed_state = if paths.managed_root.join(STATE_FILE).is_file() {
        let installed = InstallState::load(&paths.managed_root)?;
        if !installed.matches_identity(target)
            && release_order(&target.release_version)
                .zip(release_order_from_state(&installed))
                .is_none_or(|(target, old)| target < old)
        {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        Some(installed)
    } else {
        None
    };
    let old_manifest =
        load_installed_manifest(installed_state.as_ref(), resources.source, cancellation)?;
    let mut prepared = plan_with_old_manifest(
        paths,
        target,
        Some(manifest),
        installed_state.as_ref(),
        old_manifest.as_ref(),
        if current.classification == InstallationHealth::Outdated {
            ClonePlanning::DeferToStaging
        } else {
            ClonePlanning::VerifySources
        },
        cancellation,
    )?;
    log::debug!(
        "reconcile: plan additions={} replacements={} removals={} reusable={} download={} install_free={}",
        prepared.update.additions.len(),
        prepared.update.replacements.len(),
        prepared.update.removals.len(),
        prepared.update.reusable.len(),
        prepared.update.download_bytes,
        prepared.update.required_install_free
    );
    purge_work_set(&paths.cache_root, &prepared.ranges)?;
    log::debug!("reconcile: stale bundle work set purged");
    preflight(paths, &prepared.update, resources.space)?;
    log::debug!("reconcile: preflight passed");
    cancellation.check()?;

    let generation = generation()?;
    let root_name = paths
        .managed_root
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(LauncherError::of(FailureCode::UnsafePath))?;
    let staging = paths
        .managed_root
        .with_file_name(format!(".{root_name}.staging-{generation}"));
    let backup_generation = installed_state.as_ref().map_or_else(
        || generation.clone(),
        |state| state.generation().to_string(),
    );
    let backup = paths
        .managed_root
        .with_file_name(format!(".{root_name}.backup-{backup_generation}"));
    if staging.exists() || backup.exists() {
        return Err(LauncherError::of(FailureCode::UnresolvedTransaction));
    }
    let journal_path = journal_path(&paths.managed_root)?;
    let mut journal = Journal::new(staging.clone(), backup.clone(), generation.clone(), target);
    write_journal(&journal_path, &journal)?;
    let range_store = RangeStore::new();
    let result: Result<HealthReport, LauncherError> = (|| {
        let mut plan_started = planning_started;
        let mut materialize_watermark = 0;
        let mut verify_watermark = 0;
        let staged_verification = loop {
            fs::create_dir(&staging).map_err(staging_io)?;
            let reusable = prepared
                .update
                .reusable
                .iter()
                .map(|path| path.to_ascii_lowercase())
                .collect::<BTreeSet<_>>();
            let mut reusable_files = Vec::new();
            let mut required = Vec::new();
            for file in &target.files {
                if reusable.contains(&file.path.to_ascii_lowercase()) {
                    reusable_files.push(file);
                } else {
                    required.push(file);
                }
            }
            timings.plan += plan_started.elapsed();
            let mut unchecked_clones = BTreeMap::new();
            let (pass, acq_elapsed, mat_elapsed) = stage_pipeline(
                paths,
                manifest,
                &staging,
                &reusable_files,
                &required,
                &prepared,
                resources.source,
                &range_store,
                cancellation,
                &mut materialize_watermark,
                progress,
                resources.download_workers,
            )?;
            timings.acquisition += acq_elapsed;
            timings.materialize += mat_elapsed;
            let retry = match pass {
                MaterializePass::Ready(clones) => {
                    for path in clones {
                        unchecked_clones
                            .insert(path, prepared.clone_sources[path].retained.as_slice());
                    }
                    false
                }
                MaterializePass::NeedsVerifiedSources => true,
            };
            if !retry {
                let verification_started = Instant::now();
                let verified = verify_tree(
                    &staging,
                    target,
                    &unchecked_clones,
                    &prepared.deferred_reusables,
                    cancellation,
                    &mut |event| {
                        if event.completed > verify_watermark {
                            verify_watermark = event.completed;
                            progress(OperationProgress {
                                stage: ProgressStage::Verify,
                                ..event
                            });
                        }
                    },
                )?;
                timings.staged_verify += verification_started.elapsed();
                if let Some(verified) = verified {
                    // Release in-memory range buffers before sync/promotion; staged tree is verified.
                    range_store.clear();
                    break verified;
                }
                log::info!(
                    "reconcile: staged verification detected a mismatch in a deferred local source"
                );
            }
            // A deferred clone, reusable file, or optimistic local chunk could not be
            // verified. Before any promotion, retry once with eagerly verified sources.
            if !prepared.has_optimistic_sources {
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
            cancellation.check()?;
            log::info!("reconcile: deferred source mismatch; replanning with verified sources");
            plan_started = Instant::now();
            remove_tree(&staging)?;
            prepared = plan_with_old_manifest(
                paths,
                target,
                Some(manifest),
                installed_state.as_ref(),
                old_manifest.as_ref(),
                ClonePlanning::VerifySources,
                cancellation,
            )?;
            range_store.retain_ranges(&paths.cache_root, &prepared.ranges);
            purge_work_set(&paths.cache_root, &prepared.ranges)?;
            preflight(paths, &prepared.update, resources.space)?;
        };
        InstallState::for_target(target, generation.clone()).write_staged(&staging)?;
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
        let active_validation_started = Instant::now();
        verify_promoted(
            &paths.managed_root,
            &paths.verification_cache,
            target,
            &generation,
            Some(&staged_verification),
            cancellation,
            &mut |event| {
                progress(OperationProgress {
                    stage: ProgressStage::Commit,
                    ..event
                })
            },
        )?;
        timings.deep_verify = active_validation_started.elapsed();
        // Active validation succeeded: mark committed/cleanup in one durable journal transition.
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
            range_store.spill_to_disk();
            let remove_active = matches!(read_journal(&journal_path), Ok(value) if matches!(value.phase, Phase::Promote | Phase::Validate));
            if rollback(&paths.managed_root, &staging, &backup, remove_active).is_ok() {
                let _ = fs::remove_file(&journal_path);
                let _ = sync_parent(&journal_path);
            }
        }
    }
    result
}

fn reject_mismatched_installed_track(
    root: &Path,
    target: &TrustedTarget,
) -> Result<(), LauncherError> {
    if !root.join(STATE_FILE).is_file() {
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
