use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::channel::{ReleaseTrack, TftChannel};
use crate::config::LauncherPaths;
use crate::error::{FailureCode, LauncherError};
use crate::operation::{CancellationToken, OperationProgress, ProgressStage};

use super::health;
use super::model::{
    Chunk, EXCLUDED_PATHS, InstallationHealth, ManagedFile, TrustedTarget, UpdatePlan,
};
use super::parsing::{AuthenticatedManifest, ChunkDecoder, PinnedRmanKey, RmanChunk, parse_rman};
use super::state::{InstallState, StateFileRef};

const MIN_PROMOTION_OVERHEAD: u64 = 64 * 1024 * 1024;
const RANGE_MERGE_GAP: u64 = 1024 * 1024;
const MIN_RETAINED_CLONE_BYTES: u64 = 16 * 1024 * 1024;
static ZERO_BLOCK: [u8; 64 * 1024] = [0; 64 * 1024];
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

pub(crate) fn plan(
    paths: &LauncherPaths,
    target: &TrustedTarget,
    manifest: Option<&AuthenticatedManifest>,
    cancellation: &CancellationToken,
) -> Result<UpdatePlan, LauncherError> {
    plan_with_old_manifest(
        paths,
        target,
        manifest,
        None,
        None,
        ClonePlanning::VerifySources,
        cancellation,
    )
    .map(|plan| plan.update)
}

pub(crate) fn plan_with_source(
    paths: &LauncherPaths,
    target: &TrustedTarget,
    manifest: Option<&AuthenticatedManifest>,
    source: &dyn ContentSource,
    cancellation: &CancellationToken,
) -> Result<UpdatePlan, LauncherError> {
    let old_state = if paths.managed_root.join(super::model::STATE_FILE).is_file() {
        Some(InstallState::load(&paths.managed_root)?)
    } else {
        None
    };
    let old_manifest = load_installed_manifest(old_state.as_ref(), source, cancellation)?;
    plan_with_old_manifest(
        paths,
        target,
        manifest,
        old_state.as_ref(),
        old_manifest.as_ref(),
        ClonePlanning::VerifySources,
        cancellation,
    )
    .map(|plan| plan.update)
}

fn plan_with_old_manifest(
    paths: &LauncherPaths,
    target: &TrustedTarget,
    manifest: Option<&AuthenticatedManifest>,
    preloaded_state: Option<&InstallState>,
    old_manifest: Option<&AuthenticatedManifest>,
    clone_planning: ClonePlanning,
    cancellation: &CancellationToken,
) -> Result<PreparedPlan, LauncherError> {
    let loaded_state;
    let old = match preloaded_state {
        Some(state) => Some(state),
        None if paths.managed_root.join(super::model::STATE_FILE).is_file() => {
            loaded_state = InstallState::load(&paths.managed_root)?;
            Some(&loaded_state)
        }
        None => None,
    };
    if old.is_some_and(|state| {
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
    let mut deferred_reusables = HashSet::new();
    let mut eager_verify: Vec<(&str, &ManagedFile)> = Vec::new();
    for (key, file) in &target_files {
        let expected_chunks = file.chunks.iter().map(|chunk| chunk.id).collect::<Vec<_>>();
        let metadata_matches = old_files.get(key).is_some_and(|(_, chunks, flags)| {
            chunks == &expected_chunks && flags.iter().eq(file.flags.iter())
        });
        if !metadata_matches {
            if old_files.contains_key(key) {
                result.replacements.push(file.path.clone());
            } else {
                result.additions.push(file.path.clone());
            }
        } else if matches!(clone_planning, ClonePlanning::DeferToStaging) {
            if file_matches_expected_size(&paths.managed_root.join(&file.path), file.size())? {
                deferred_reusables.insert(file.path.clone());
                result.reusable.push(file.path.clone());
            } else if old_files.contains_key(key) {
                result.replacements.push(file.path.clone());
            } else {
                result.additions.push(file.path.clone());
            }
        } else {
            eager_verify.push((key.as_str(), file));
        }
    }
    if !eager_verify.is_empty() {
        let verified = verify_files_parallel(&paths.managed_root, &eager_verify, cancellation)?;
        for ((key, file), is_valid) in eager_verify.into_iter().zip(verified) {
            if is_valid {
                result.reusable.push(file.path.clone());
            } else if old_files.contains_key(key) {
                result.replacements.push(file.path.clone());
            } else {
                result.additions.push(file.path.clone());
            }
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
    let mut clone_sources = BTreeMap::new();
    let mut exempt = ChunkExemptions::default();
    let mut reflink_supported = None;
    if let Some(manifest) = manifest {
        exempt.zeros = ZeroChunks::from_manifest(manifest);
        let reusable = result
            .reusable
            .iter()
            .map(|path| path.to_ascii_lowercase())
            .collect::<BTreeSet<_>>();
        if cfg!(any(target_os = "linux", target_os = "macos"))
            && let Some(old) = &old
        {
            for record in old.file_records() {
                cancellation_point(cancellation)?;
                let key = record.path().to_ascii_lowercase();
                if !reusable.contains(&key)
                    && let Some(file) = target_files.get(&key)
                    && let Some(source) = clone_source(&paths.managed_root, &record, file)
                {
                    let supported = *reflink_supported.get_or_insert_with(|| {
                        paths
                            .managed_root
                            .parent()
                            .is_some_and(|parent| probe_reflink_support(parent, &source.path))
                    });
                    if !supported {
                        break;
                    }
                    clone_sources.insert(file.path.clone(), source);
                }
            }
        }
        if matches!(clone_planning, ClonePlanning::DeferToStaging) && !clone_sources.is_empty() {
            exempt.deferred = clone_only_ids(target, &reusable, &clone_sources, cancellation)?;
            log::debug!(
                "reconcile: deferred clone-only chunk IDs={}",
                exempt.deferred.len()
            );
        }
        if let Some(old) = &old {
            local_chunks = reusable_local_chunks(
                &paths.managed_root,
                old,
                target,
                &reusable,
                old_manifest,
                &exempt,
                clone_planning,
                cancellation,
            )?;
        }
        ranges = download_ranges(manifest, target, &reusable, &local_chunks, &exempt)?;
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
    let has_optimistic_sources = !exempt.deferred.is_empty()
        || !deferred_reusables.is_empty()
        || local_chunks
            .values()
            .any(|chunk| chunk.optimistic_stamp.is_some());
    Ok(PreparedPlan {
        update: result,
        local_chunks,
        ranges,
        clone_sources,
        exempt,
        deferred_reusables,
        has_optimistic_sources,
        reflink_supported,
    })
}

/// An ID can wait for staging only if every occurrence that needs materialization
/// has a same-offset clone candidate. One shifted or new occurrence keeps the ID
/// in the normal verified source plan, regardless of which file owns it.
fn clone_only_ids(
    target: &TrustedTarget,
    reusable: &BTreeSet<String>,
    clone_sources: &BTreeMap<String, CloneSource>,
    cancellation: &CancellationToken,
) -> Result<HashSet<u64>, LauncherError> {
    let mut covered = HashMap::new();
    for file in &target.files {
        cancellation_point(cancellation)?;
        if reusable.contains(&file.path.to_ascii_lowercase()) {
            continue;
        }
        let source = clone_sources.get(&file.path);
        for (index, chunk) in file.chunks.iter().enumerate() {
            let retained = source.is_some_and(|source| source.retained[index]);
            *covered.entry(chunk.id).or_insert(true) &= retained;
        }
    }
    Ok(covered
        .into_iter()
        .filter_map(|(id, keep)| keep.then_some(id))
        .collect())
}

fn clone_source(root: &Path, old: &StateFileRef<'_>, file: &ManagedFile) -> Option<CloneSource> {
    let total = file.size();
    if total < MIN_RETAINED_CLONE_BYTES {
        return None;
    }
    let mut previous = old.chunk_ids().zip(old.chunk_sizes()?).peekable();
    let mut old_offset = 0u64;
    let mut offset = 0u64;
    let mut retained_bytes = 0;
    let mut retained = Vec::with_capacity(file.chunks.len());
    for chunk in &file.chunks {
        while old_offset < offset {
            let Some((_, size)) = previous.next() else {
                break;
            };
            old_offset = old_offset.checked_add(*size)?;
        }
        let keep = old_offset == offset && previous.peek() == Some(&(chunk.id, &chunk.size));
        retained.push(keep);
        if keep {
            retained_bytes += chunk.size;
        }
        offset += chunk.size;
    }
    (retained_bytes >= MIN_RETAINED_CLONE_BYTES && retained_bytes >= total.div_ceil(2)).then(|| {
        CloneSource {
            path: root.join(old.path()),
            retained,
        }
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
    let installed_state = if paths.managed_root.join(super::model::STATE_FILE).is_file() {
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
    let result: Result<super::model::HealthReport, LauncherError> = (|| {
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
            cancellation_point(cancellation)?;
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
    staged: Option<&health::StagedVerification<'_>>,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(OperationProgress),
) -> Result<(), LauncherError> {
    reject_symlink(root)?;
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
        staged.map_or(
            health::VerificationMode::Deep,
            health::VerificationMode::Promoted,
        ),
        cancellation,
        progress,
    )?;
    if report.classification != InstallationHealth::Current {
        return Err(LauncherError::of(FailureCode::UnresolvedTransaction));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn reusable_local_chunks(
    root: &Path,
    state: &InstallState,
    target: &TrustedTarget,
    reusable_files: &BTreeSet<String>,
    old_manifest: Option<&AuthenticatedManifest>,
    exempt: &ChunkExemptions,
    clone_planning: ClonePlanning,
    cancellation: &CancellationToken,
) -> Result<BTreeMap<u64, LocalChunk>, LauncherError> {
    let mut pending = HashMap::new();
    for file in &target.files {
        cancellation_point(cancellation)?;
        let needed = !reusable_files.contains(&file.path.to_ascii_lowercase());
        for chunk in &file.chunks {
            let entry = pending.entry(chunk.id).or_insert((chunk.size, false));
            if entry.0 != chunk.size {
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
            entry.1 |= needed;
        }
    }
    pending.retain(|&id, &mut (size, needed)| needed && exempt.needs_source(&Chunk { id, size }));
    if pending.is_empty() {
        return Ok(BTreeMap::new());
    }

    // Visit sources in path/offset order without storing a candidate per occurrence.
    // Unverified candidates stay pending so a later copy can still supply the ID.
    let mut records = state.file_records().collect::<Vec<_>>();
    records.sort_unstable_by(|a, b| Path::new(a.path()).cmp(Path::new(b.path())));
    let target_files = target
        .files
        .iter()
        .map(|file| (file.path.to_ascii_lowercase(), file))
        .collect::<BTreeMap<_, _>>();
    let defer_local = matches!(clone_planning, ClonePlanning::DeferToStaging);
    let mut selected = BTreeMap::new();
    for record in records {
        if pending.is_empty() {
            break;
        }
        cancellation_point(cancellation)?;
        let path = root.join(record.path());

        if let Some(sizes) = record.chunk_sizes() {
            if defer_local {
                let mut file_info: Option<Option<(u64, Arc<[u8]>)>> = None;
                let mut offset = 0u64;
                for (id, &size) in record.chunk_ids().zip(sizes) {
                    cancellation_point(cancellation)?;
                    if pending.get(&id) == Some(&(size, true)) {
                        if file_info.is_none() {
                            file_info = Some(match open_local_file(&path)? {
                                Some(file) => {
                                    let len = file
                                        .metadata()
                                        .map_err(|_| LauncherError::of(FailureCode::Filesystem))?
                                        .len();
                                    let stamp = Arc::<[u8]>::from(health::file_stamp(&file)?);
                                    Some((len, stamp))
                                }
                                None => None,
                            });
                        }
                        if let Some((len, stamp)) = file_info.as_ref().and_then(Option::as_ref)
                            && offset.checked_add(size).is_some_and(|end| end <= *len)
                        {
                            pending.remove(&id);
                            selected.insert(
                                id,
                                LocalChunk {
                                    path: path.clone(),
                                    offset,
                                    size,
                                    optimistic_stamp: Some(Arc::clone(stamp)),
                                },
                            );
                        }
                    }
                    offset = offset
                        .checked_add(size)
                        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
                }
                continue;
            }
            let mut input: Option<Option<BufferedLocalFile>> = None;
            let mut offset = 0u64;
            for (id, &size) in record.chunk_ids().zip(sizes) {
                cancellation_point(cancellation)?;
                if pending.get(&id) == Some(&(size, true)) {
                    if input.is_none() {
                        input = Some(open_buffered_local_file(&path)?);
                    }
                    if let Some(file) = input.as_mut().and_then(Option::as_mut)
                        && file.verify_chunk(offset, size, id, cancellation)?
                    {
                        pending.remove(&id);
                        selected.insert(
                            id,
                            LocalChunk {
                                path: path.clone(),
                                offset,
                                size,
                                optimistic_stamp: None,
                            },
                        );
                    }
                }
                offset = offset
                    .checked_add(size)
                    .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
            }
        } else {
            // Legacy state has no sizes. Merge the authenticated old layout and
            // same-index hints in offset order, retaining the original precedence.
            let ids = record.chunk_ids().collect::<Vec<_>>();
            let mut hints = Vec::new();
            if let Some(manifest) = old_manifest
                && let Some(sizes) = ids
                    .iter()
                    .map(|id| {
                        manifest
                            .chunks
                            .get(id)
                            .map(|chunk| u64::from(chunk.uncompressed_size))
                    })
                    .collect::<Option<Vec<_>>>()
            {
                let mut offset = 0u64;
                for (&id, size) in ids.iter().zip(sizes) {
                    hints.push((offset, id, size));
                    offset = offset
                        .checked_add(size)
                        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
                }
            }
            let key = record.path().to_ascii_lowercase();
            if !reusable_files.contains(&key)
                && let Some(file) = target_files.get(&key)
            {
                let mut offset = 0u64;
                for (id, chunk) in ids.iter().zip(&file.chunks) {
                    if *id == chunk.id {
                        hints.push((offset, *id, chunk.size));
                    }
                    offset = offset
                        .checked_add(chunk.size)
                        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
                }
            }
            hints.sort_by_key(|hint| hint.0);
            let mut input: Option<Option<BufferedLocalFile>> = None;
            for (offset, id, size) in hints {
                cancellation_point(cancellation)?;
                if pending.get(&id) != Some(&(size, true)) {
                    continue;
                }
                if input.is_none() {
                    input = Some(open_buffered_local_file(&path)?);
                }
                if let Some(file) = input.as_mut().and_then(Option::as_mut)
                    && file.verify_chunk(offset, size, id, cancellation)?
                {
                    pending.remove(&id);
                    selected.insert(
                        id,
                        LocalChunk {
                            path: path.clone(),
                            offset,
                            size,
                            optimistic_stamp: None,
                        },
                    );
                }
            }
        }
    }
    Ok(selected)
}

struct BufferedLocalFile {
    reader: BufReader<File>,
    len: u64,
    pos: u64,
}

impl BufferedLocalFile {
    fn seek_to(&mut self, offset: u64) -> io::Result<()> {
        if self.pos == offset {
            return Ok(());
        }
        if offset > self.pos {
            let skip = offset - self.pos;
            let buffered = self.reader.buffer().len() as u64;
            if skip <= buffered {
                self.reader.consume(skip as usize);
                self.pos = offset;
                return Ok(());
            }
        }
        self.reader.seek(SeekFrom::Start(offset))?;
        self.pos = offset;
        Ok(())
    }

    fn verify_chunk(
        &mut self,
        offset: u64,
        size: u64,
        id: u64,
        cancellation: &CancellationToken,
    ) -> Result<bool, LauncherError> {
        if offset.checked_add(size).is_none_or(|end| end > self.len) {
            return Ok(false);
        }
        self.seek_to(offset)
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        let Some(digest) = health::hash_buffered_chunk(&mut self.reader, size, cancellation)?
        else {
            self.pos = self.len;
            return Ok(false);
        };
        self.pos += size;
        Ok(u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap()) == id)
    }
}

fn open_buffered_local_file(path: &Path) -> Result<Option<BufferedLocalFile>, LauncherError> {
    let Some(file) = open_local_file(path)? else {
        return Ok(None);
    };
    let len = file
        .metadata()
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))?
        .len();
    Ok(Some(BufferedLocalFile {
        reader: BufReader::with_capacity(LOCAL_INPUT_BUFFER, file),
        len,
        pos: 0,
    }))
}

fn load_installed_manifest(
    state: Option<&InstallState>,
    source: &dyn ContentSource,
    cancellation: &CancellationToken,
) -> Result<Option<AuthenticatedManifest>, LauncherError> {
    let Some(state) = state else {
        return Ok(None);
    };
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

fn download_ranges(
    manifest: &AuthenticatedManifest,
    target: &TrustedTarget,
    reusable_files: &BTreeSet<String>,
    local_chunks: &BTreeMap<u64, LocalChunk>,
    exempt: &ChunkExemptions,
) -> Result<Vec<DownloadRange>, LauncherError> {
    let bundle_sizes = manifest
        .bundles
        .iter()
        .map(|bundle| {
            let payload = bundle.payload_size();
            let total = payload + bundle.chunks.len() as u64 * 16 + 20;
            (bundle.id, (payload, total))
        })
        .collect::<HashMap<_, _>>();
    let missing = target
        .files
        .iter()
        .filter(|file| !reusable_files.contains(&file.path.to_ascii_lowercase()))
        .flat_map(|file| &file.chunks)
        .filter(|chunk| exempt.needs_source(chunk))
        .map(|chunk| chunk.id)
        .filter(|id| !local_chunks.contains_key(id))
        .collect::<BTreeSet<_>>();
    let mut by_bundle: BTreeMap<u64, Vec<(u64, u64)>> = BTreeMap::new();
    for id in missing {
        let chunk = manifest
            .chunks
            .get(&id)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        let &(payload_size, _) = bundle_sizes
            .get(&chunk.bundle_id)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        let end = chunk
            .offset
            .checked_add(u64::from(chunk.compressed_size))
            .and_then(|end| end.checked_sub(1))
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        if end >= payload_size {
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
        let (_, bundle_size) = bundle_sizes[&bundle_id];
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
                        bundle_size,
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
                bundle_size,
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

struct ProgressWriter<'a, W: Write> {
    inner: &'a mut W,
    progress: mpsc::Sender<PipelineMsg>,
    pending: u64,
}

impl<W: Write> ProgressWriter<'_, W> {
    fn emit_pending(&mut self) {
        if self.pending > 0 {
            let _ = self.progress.send(PipelineMsg::DlBytes(self.pending));
            self.pending = 0;
        }
    }
}

impl<W: Write> Write for ProgressWriter<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(bytes)?;
        self.pending += written as u64;
        if self.pending >= 64 * 1024 {
            self.emit_pending();
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()?;
        self.emit_pending();
        Ok(())
    }
}

impl<W: Write> Drop for ProgressWriter<'_, W> {
    fn drop(&mut self) {
        self.emit_pending();
    }
}

enum PipelineMsg {
    DlBytes(u64),
    DlDone(Result<(), LauncherError>),
    MatBytes(u64),
    UncheckedClone(usize),
    NeedsRetry,
    StageDone(Result<(), LauncherError>),
}

fn memory_range_budget() -> u64 {
    const MIN_BUDGET: u64 = 128 * 1024 * 1024;
    const MAX_BUDGET: u64 = 1024 * 1024 * 1024;
    const DEFAULT_BUDGET: u64 = 512 * 1024 * 1024;
    #[cfg(target_os = "linux")]
    {
        if let Ok(meminfo) = fs::read_to_string("/proc/meminfo") {
            for line in meminfo.lines() {
                if let Some(rest) = line.strip_prefix("MemTotal:")
                    && let Some(kb) = rest
                        .split_whitespace()
                        .next()
                        .and_then(|s| s.parse::<u64>().ok())
                {
                    return ((kb * 1024) / 6).clamp(MIN_BUDGET, MAX_BUDGET);
                }
            }
        }
    }
    DEFAULT_BUDGET
}

struct RangeStore {
    memory: Mutex<HashMap<PathBuf, Arc<[u8]>>>,
    reserved: AtomicU64,
    budget: u64,
}

impl RangeStore {
    fn new() -> Self {
        Self {
            memory: Mutex::new(HashMap::new()),
            reserved: AtomicU64::new(0),
            budget: memory_range_budget(),
        }
    }

    fn contains(&self, path: &Path) -> bool {
        self.memory.lock().unwrap().contains_key(path)
    }

    fn get(&self, path: &Path) -> Option<Arc<[u8]>> {
        self.memory.lock().unwrap().get(path).cloned()
    }

    fn try_reserve(&self, bytes: u64) -> bool {
        let mut current = self.reserved.load(Ordering::Relaxed);
        loop {
            let Some(next) = current.checked_add(bytes) else {
                return false;
            };
            if next > self.budget {
                return false;
            }
            match self.reserved.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }

    fn release(&self, bytes: u64) {
        self.reserved.fetch_sub(bytes, Ordering::AcqRel);
    }

    fn insert(&self, path: PathBuf, data: Arc<[u8]>) {
        let mut guard = self.memory.lock().unwrap();
        if let Some(previous) = guard.insert(path, data) {
            self.release(previous.len() as u64);
        }
    }

    fn evict(&self, path: &Path) {
        if let Some(removed) = self.memory.lock().unwrap().remove(path) {
            self.release(removed.len() as u64);
        }
    }

    fn retain_ranges(&self, cache: &Path, ranges: &[DownloadRange]) {
        let keep = ranges
            .iter()
            .map(|range| range.path(cache))
            .collect::<HashSet<_>>();
        let mut guard = self.memory.lock().unwrap();
        let mut released = 0u64;
        guard.retain(|path, data| {
            let keep_entry = keep.contains(path);
            if !keep_entry {
                released += data.len() as u64;
            }
            keep_entry
        });
        if released > 0 {
            self.release(released);
        }
    }

    fn clear(&self) {
        let mut guard = self.memory.lock().unwrap();
        guard.clear();
        self.reserved.store(0, Ordering::Release);
    }

    fn spill_to_disk(&self) {
        let entries = {
            let mut guard = self.memory.lock().unwrap();
            self.reserved.store(0, Ordering::Release);
            std::mem::take(&mut *guard)
        };
        for (path, data) in entries {
            if path.exists() {
                continue;
            }
            let partial = path.with_extension("range.part");
            if fs::write(&partial, &data).is_ok() {
                let _ = fs::rename(&partial, &path);
            }
        }
    }
}

enum StageJob<'a> {
    Excluded,
    CopyReusable(&'a ManagedFile),
    MaterializeFile {
        req_idx: usize,
        file: &'a ManagedFile,
    },
    GiantBatch {
        giant_idx: usize,
        batch_idx: usize,
    },
}

#[derive(Clone, Copy)]
enum RangeWaiter {
    Normal(usize),
    Giant { giant_idx: usize, batch_idx: usize },
}

struct GiantWriter {
    output: Option<BufWriter<File>>,
    next_write: usize,
    completed: BTreeMap<usize, Vec<u8>>,
    free_bufs: Vec<Vec<u8>>,
}

struct GiantFileState<'a> {
    file: &'a ManagedFile,
    batches: Vec<std::ops::Range<usize>>,
    destination: PathBuf,
    temporary: PathBuf,
    writer: Mutex<GiantWriter>,
    renamed: AtomicBool,
}

impl GiantFileState<'_> {
    fn take_buf(&self) -> Vec<u8> {
        let mut guard = self.writer.lock().unwrap();
        let mut buf = guard.free_bufs.pop().unwrap_or_else(|| {
            Vec::with_capacity(MATERIALIZE_BATCH_TARGET_BYTES as usize + 1024 * 1024)
        });
        buf.clear();
        buf
    }

    fn submit_batch(
        &self,
        batch_idx: usize,
        buf: Vec<u8>,
        max_free: usize,
    ) -> Result<(u64, usize, usize), LauncherError> {
        let mut guard = self.writer.lock().unwrap();
        guard.completed.insert(batch_idx, buf);
        let mut written_bytes = 0u64;
        let mut written_batches = 0usize;
        loop {
            let next_idx = guard.next_write;
            let Some(mut next_buf) = guard.completed.remove(&next_idx) else {
                break;
            };
            let output = guard
                .output
                .as_mut()
                .ok_or_else(|| LauncherError::of(FailureCode::Filesystem))?;
            output.write_all(&next_buf).map_err(staging_io)?;
            written_bytes += next_buf.len() as u64;
            written_batches += 1;
            guard.next_write += 1;
            if guard.free_bufs.len() < max_free {
                next_buf.clear();
                guard.free_bufs.push(next_buf);
            }
        }
        let next_write = guard.next_write;
        if next_write == self.batches.len() {
            if let Some(mut output) = guard.output.take() {
                output.flush().map_err(staging_io)?;
            }
            guard.free_bufs.clear();
            fs::rename(&self.temporary, &self.destination).map_err(staging_io)?;
            self.renamed.store(true, Ordering::Release);
        }
        Ok((written_bytes, written_batches, next_write))
    }

    fn cleanup_if_incomplete(&self) {
        if !self.renamed.load(Ordering::Acquire) {
            let mut guard = self.writer.lock().unwrap();
            let _ = guard.output.take();
            guard.completed.clear();
            guard.free_bufs.clear();
            let _ = fs::remove_file(&self.temporary);
        }
    }
}

impl Drop for GiantFileState<'_> {
    fn drop(&mut self) {
        self.cleanup_if_incomplete();
    }
}

struct GiantQueueEntry {
    batch_deps: Vec<usize>,
    dispatched: Vec<bool>,
    next_write: usize,
    window_end: usize,
}

struct StageQueueState<'a> {
    materialize_ready: VecDeque<StageJob<'a>>,
    copy_ready: VecDeque<StageJob<'a>>,
    pending_deps: Vec<usize>,
    pending_jobs: Vec<Option<StageJob<'a>>>,
    giants: Vec<GiantQueueEntry>,
    remaining_giant_batches: usize,
    waiters: Vec<Vec<RangeWaiter>>,
    dl_done: bool,
    stop: bool,
}

struct StageQueue<'a> {
    state: Mutex<StageQueueState<'a>>,
    ready: Condvar,
}

impl<'a> StageQueue<'a> {
    fn unlock_range(&self, range_id: usize) {
        let mut state = self.state.lock().unwrap();
        if state.stop {
            return;
        }
        let waiters = std::mem::take(&mut state.waiters[range_id]);
        let mut unlocked_any = false;
        for waiter in waiters {
            match waiter {
                RangeWaiter::Normal(task_id) => {
                    if state.pending_deps[task_id] > 0 {
                        state.pending_deps[task_id] -= 1;
                        if state.pending_deps[task_id] == 0
                            && let Some(job) = state.pending_jobs[task_id].take()
                        {
                            state.materialize_ready.push_back(job);
                            unlocked_any = true;
                        }
                    }
                }
                RangeWaiter::Giant {
                    giant_idx,
                    batch_idx,
                } => {
                    let entry = &mut state.giants[giant_idx];
                    if entry.batch_deps[batch_idx] > 0 {
                        entry.batch_deps[batch_idx] -= 1;
                        if entry.batch_deps[batch_idx] == 0
                            && batch_idx < entry.window_end
                            && !entry.dispatched[batch_idx]
                        {
                            entry.dispatched[batch_idx] = true;
                            let is_head = batch_idx == entry.next_write;
                            let job = StageJob::GiantBatch {
                                giant_idx,
                                batch_idx,
                            };
                            if is_head {
                                state.materialize_ready.push_front(job);
                            } else {
                                state.materialize_ready.push_back(job);
                            }
                            unlocked_any = true;
                        }
                    }
                }
            }
        }
        if unlocked_any {
            self.ready.notify_all();
        }
    }

    fn advance_giant_window(
        &self,
        giant_idx: usize,
        written_batches: usize,
        new_next_write: usize,
        window_size: usize,
    ) {
        let mut state = self.state.lock().unwrap();
        if state.stop {
            return;
        }
        state.remaining_giant_batches = state
            .remaining_giant_batches
            .saturating_sub(written_batches);
        let mut notify = state.dl_done && state.remaining_giant_batches == 0;
        let (old_end, new_end) = {
            let entry = &mut state.giants[giant_idx];
            entry.next_write = new_next_write;
            let old_end = entry.window_end;
            let new_end = new_next_write
                .saturating_add(window_size)
                .min(entry.batch_deps.len());
            entry.window_end = new_end;
            (old_end, new_end)
        };
        for batch_idx in old_end..new_end {
            let ready = {
                let entry = &mut state.giants[giant_idx];
                if entry.batch_deps[batch_idx] == 0 && !entry.dispatched[batch_idx] {
                    entry.dispatched[batch_idx] = true;
                    true
                } else {
                    false
                }
            };
            if ready {
                let job = StageJob::GiantBatch {
                    giant_idx,
                    batch_idx,
                };
                if batch_idx == new_next_write {
                    state.materialize_ready.push_front(job);
                } else {
                    state.materialize_ready.push_back(job);
                }
                notify = true;
            }
        }
        if notify {
            self.ready.notify_all();
        }
    }

    fn mark_downloads_done(&self) {
        let mut state = self.state.lock().unwrap();
        state.dl_done = true;
        self.ready.notify_all();
    }

    fn signal_stop(&self) {
        let mut state = self.state.lock().unwrap();
        state.stop = true;
        self.ready.notify_all();
    }

    fn pop_next(&self) -> Option<StageJob<'a>> {
        let mut state = self.state.lock().unwrap();
        loop {
            if state.stop {
                return None;
            }
            if let Some(job) = state.materialize_ready.pop_front() {
                return Some(job);
            }
            if let Some(job) = state.copy_ready.pop_front() {
                return Some(job);
            }
            if state.dl_done && state.remaining_giant_batches == 0 {
                return None;
            }
            state = self.ready.wait(state).unwrap();
        }
    }
}

fn collect_chunk_range_deps(
    chunks: &[Chunk],
    manifest: &AuthenticatedManifest,
    range_index: &RangeIndex,
    local_chunks: &BTreeMap<u64, LocalChunk>,
    exempt: &ChunkExemptions,
) -> Result<Vec<usize>, LauncherError> {
    let mut deps = Vec::new();
    for expected in chunks {
        if exempt.zeros.contains(expected) || local_chunks.contains_key(&expected.id) {
            continue;
        }
        let Some(chunk) = manifest.chunks.get(&expected.id) else {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        };
        if let Some(range_id) = range_index.lookup_id(chunk)? {
            deps.push(range_id);
        }
    }
    deps.sort_unstable();
    deps.dedup();
    Ok(deps)
}

#[allow(clippy::too_many_arguments)]
fn stage_pipeline<'a>(
    paths: &LauncherPaths,
    manifest: &AuthenticatedManifest,
    staging: &Path,
    reusable_files: &[&'a ManagedFile],
    required: &[&'a ManagedFile],
    prepared: &PreparedPlan,
    source: &dyn ContentSource,
    range_store: &RangeStore,
    cancellation: &CancellationToken,
    materialize_watermark: &mut u64,
    progress: &mut dyn FnMut(OperationProgress),
    download_workers: usize,
) -> Result<(MaterializePass<'a>, Duration, Duration), LauncherError> {
    let cache = &paths.cache_root;
    let ranges = &prepared.ranges;
    fs::create_dir_all(cache).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;

    let dl_total = ranges.iter().map(DownloadRange::len).sum::<u64>();
    let mut dl_completed = ranges.iter().try_fold(0u64, |acc, range| {
        let retained = if range_store.contains(&range.path(cache)) {
            range.len()
        } else {
            retained_range_bytes(cache, range)?
        };
        acc.checked_add(retained)
            .ok_or(LauncherError::of(FailureCode::InsufficientSpace))
    })?;
    if dl_total > 0 {
        progress(OperationProgress {
            stage: ProgressStage::Download,
            completed: dl_completed,
            total: Some(dl_total),
        });
    }

    // Pre-create all unique staging parent directories once on the main thread.
    let mut parents = HashSet::new();
    for file in reusable_files.iter().chain(required.iter()) {
        cancellation_point(cancellation)?;
        if let Some(parent) = staging.join(&file.path).parent()
            && parents.insert(parent.to_path_buf())
        {
            fs::create_dir_all(parent).map_err(staging_io)?;
        }
    }

    let range_index = RangeIndex::pending(ranges, cache);
    let sources = MaterializationSources {
        manifest,
        ranges: &range_index,
        local_chunks: &prepared.local_chunks,
        clone_sources: &prepared.clone_sources,
        exempt: &prepared.exempt,
    };

    let mut copy_ready = VecDeque::new();
    let has_excluded = paths.managed_root.is_dir();
    if has_excluded {
        copy_ready.push_back(StageJob::Excluded);
    }
    let mut sorted_reusables = reusable_files.to_vec();
    sorted_reusables.sort_unstable_by_key(|file| std::cmp::Reverse(file.size()));
    for file in sorted_reusables {
        copy_ready.push_back(StageJob::CopyReusable(file));
    }

    let stage_worker_budget = materialize_worker_count();
    let giant_window = (stage_worker_budget * 2).max(2);

    let mut materialize_ready = VecDeque::new();
    let mut pending_deps: Vec<usize> = Vec::new();
    let mut pending_jobs: Vec<Option<StageJob<'a>>> = Vec::new();
    let mut waiters: Vec<Vec<RangeWaiter>> = vec![Vec::new(); ranges.len()];
    let mut giant_files: Vec<GiantFileState<'a>> = Vec::new();
    let mut giant_queues: Vec<GiantQueueEntry> = Vec::new();
    let mut remaining_giant_batches = 0usize;

    // Track per-file/batch dependency lists so we can prioritize download order for early unlocking.
    let mut normal_dep_order: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut giant_dep_order: Vec<Vec<usize>> = Vec::new();

    let mut normal_entries: Vec<(usize, &'a ManagedFile)> = Vec::new();
    for (req_idx, &file) in required.iter().enumerate() {
        cancellation_point(cancellation)?;
        if stage_worker_budget > 1
            && file.size() >= GIANT_MATERIALIZE_BYTES
            && file.chunks.len() >= GIANT_MATERIALIZE_CHUNKS
            && !prepared.clone_sources.contains_key(&file.path)
        {
            let destination = staging.join(&file.path);
            let temporary = materialize_temporary(&destination);
            let output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .map_err(staging_io)?;
            let mut batches: Vec<std::ops::Range<usize>> = Vec::new();
            let mut start = 0usize;
            while start < file.chunks.len() {
                let mut bytes = 0u64;
                let mut end = start;
                while end < file.chunks.len()
                    && (end == start || bytes < MATERIALIZE_BATCH_TARGET_BYTES)
                {
                    bytes += file.chunks[end].size;
                    end += 1;
                }
                batches.push(start..end);
                start = end;
            }
            let giant_idx = giant_files.len();
            let batch_count = batches.len();
            remaining_giant_batches += batch_count;
            let mut batch_deps = Vec::with_capacity(batch_count);
            let mut dispatched = vec![false; batch_count];
            let initial_window = giant_window.min(batch_count);
            for (batch_idx, chunk_range) in batches.iter().enumerate() {
                let deps = collect_chunk_range_deps(
                    &file.chunks[chunk_range.clone()],
                    manifest,
                    &range_index,
                    &prepared.local_chunks,
                    &prepared.exempt,
                )?;
                batch_deps.push(deps.len());
                if deps.is_empty() {
                    if batch_idx < initial_window {
                        dispatched[batch_idx] = true;
                        materialize_ready.push_back(StageJob::GiantBatch {
                            giant_idx,
                            batch_idx,
                        });
                    }
                } else {
                    for &rid in &deps {
                        waiters[rid].push(RangeWaiter::Giant {
                            giant_idx,
                            batch_idx,
                        });
                    }
                    giant_dep_order.push(deps);
                }
            }
            giant_files.push(GiantFileState {
                file,
                batches,
                destination,
                temporary,
                writer: Mutex::new(GiantWriter {
                    output: Some(BufWriter::with_capacity(MATERIALIZE_WRITE_BUFFER, output)),
                    next_write: 0,
                    completed: BTreeMap::new(),
                    free_bufs: Vec::new(),
                }),
                renamed: AtomicBool::new(false),
            });
            giant_queues.push(GiantQueueEntry {
                batch_deps,
                dispatched,
                next_write: 0,
                window_end: initial_window,
            });
        } else {
            normal_entries.push((req_idx, file));
        }
    }

    // LPT order for normal files so large independent files start early.
    normal_entries.sort_unstable_by_key(|(_, file)| std::cmp::Reverse(file.size()));
    for (req_idx, file) in normal_entries {
        let deps = collect_chunk_range_deps(
            &file.chunks,
            manifest,
            &range_index,
            &prepared.local_chunks,
            &prepared.exempt,
        )?;
        let job = StageJob::MaterializeFile { req_idx, file };
        if deps.is_empty() {
            materialize_ready.push_back(job);
        } else {
            let task_id = pending_deps.len();
            pending_deps.push(deps.len());
            pending_jobs.push(Some(job));
            for &rid in &deps {
                waiters[rid].push(RangeWaiter::Normal(task_id));
            }
            normal_dep_order.push((deps.len(), deps));
        }
    }

    // Build download queue ordered to unlock files with fewest range deps first,
    // followed by giant-file batches in sequential offset order.
    normal_dep_order.sort_unstable_by_key(|(count, _)| *count);
    let mut queued = vec![false; ranges.len()];
    let mut dl_order = VecDeque::with_capacity(ranges.len());
    for (_, deps) in normal_dep_order {
        for rid in deps {
            if !queued[rid] {
                queued[rid] = true;
                dl_order.push_back(rid);
            }
        }
    }
    for deps in giant_dep_order {
        for rid in deps {
            if !queued[rid] {
                queued[rid] = true;
                dl_order.push_back(rid);
            }
        }
    }
    for (rid, was_queued) in queued.into_iter().enumerate() {
        if !was_queued {
            dl_order.push_back(rid);
        }
    }

    let dl_workers = download_workers.min(ranges.len());
    let has_stage_work = !materialize_ready.is_empty()
        || !copy_ready.is_empty()
        || !pending_jobs.is_empty()
        || remaining_giant_batches > 0;
    let stage_workers = if has_stage_work {
        stage_worker_budget
    } else {
        0
    };
    if dl_workers == 0 && stage_workers == 0 {
        return Ok((
            MaterializePass::Ready(Vec::new()),
            Duration::ZERO,
            Duration::ZERO,
        ));
    }

    let mat_total: u64 = required.iter().map(|file| file.size()).sum();
    let stage_queue = StageQueue {
        state: Mutex::new(StageQueueState {
            materialize_ready,
            copy_ready,
            pending_deps,
            pending_jobs,
            giants: giant_queues,
            remaining_giant_batches,
            waiters,
            dl_done: dl_workers == 0,
            stop: false,
        }),
        ready: Condvar::new(),
    };
    let dl_queue = Mutex::new(dl_order);
    let dl_remaining_workers = AtomicUsize::new(dl_workers);
    let stop = AtomicBool::new(false);
    let try_reflink = AtomicBool::new(prepared.reflink_supported.unwrap_or(true));
    let (tx, rx) = mpsc::channel::<PipelineMsg>();

    let started = Instant::now();
    let mut dl_finished_at: Option<Instant> = (dl_workers == 0).then_some(started);
    let mut downloads_complete = dl_workers == 0;
    let mut mat_completed = 0u64;
    let mut unchecked_clones: Vec<&'a str> = Vec::new();
    let mut retry = false;

    let run_result: Result<(), LauncherError> = thread::scope(|scope| {
        for _ in 0..dl_workers {
            let tx = tx.clone();
            let dl_queue = &dl_queue;
            let dl_remaining_workers = &dl_remaining_workers;
            let range_index = &range_index;
            let stage_queue = &stage_queue;
            let stop = &stop;
            scope.spawn(move || {
                let result = loop {
                    if stop.load(Ordering::Acquire) {
                        break Ok(());
                    }
                    let range_id = match dl_queue.lock() {
                        Ok(mut q) => q.pop_front(),
                        Err(_) => break Err(LauncherError::of(FailureCode::Filesystem)),
                    };
                    let Some(range_id) = range_id else {
                        break Ok(());
                    };
                    let range = &ranges[range_id];
                    if let Err(error) =
                        obtain_range(cache, range, source, range_store, cancellation, &tx)
                    {
                        stop.store(true, Ordering::Release);
                        stage_queue.signal_stop();
                        break Err(error);
                    }
                    let bytes = range_store.get(&range_index.entry(range_id).path);
                    range_index.mark_ready(range_id, bytes);
                    stage_queue.unlock_range(range_id);
                };
                if dl_remaining_workers.fetch_sub(1, Ordering::AcqRel) == 1 {
                    stage_queue.mark_downloads_done();
                }
                let _ = tx.send(PipelineMsg::DlDone(result));
            });
        }

        for _ in 0..stage_workers {
            let tx = tx.clone();
            let stage_queue = &stage_queue;
            let sources = &sources;
            let giant_files = &giant_files;
            let stop = &stop;
            let try_reflink = &try_reflink;
            scope.spawn(move || {
                let outcome = (|| -> Result<(), LauncherError> {
                    let mut ctx = MaterializeContext::new()?;
                    while let Some(job) = stage_queue.pop_next() {
                        if stop.load(Ordering::Acquire) {
                            return Ok(());
                        }
                        cancellation_point(cancellation)?;
                        match job {
                            StageJob::Excluded => {
                                let mut local_reflink = try_reflink.load(Ordering::Relaxed);
                                let res = copy_excluded(
                                    &paths.managed_root,
                                    staging,
                                    &mut local_reflink,
                                    cancellation,
                                );
                                if !local_reflink {
                                    try_reflink.store(false, Ordering::Relaxed);
                                }
                                res?;
                            }
                            StageJob::CopyReusable(file) => {
                                let mut local_reflink = try_reflink.load(Ordering::Relaxed);
                                let res = copy_regular(
                                    &paths.managed_root.join(&file.path),
                                    &staging.join(&file.path),
                                    &mut local_reflink,
                                );
                                if !local_reflink {
                                    try_reflink.store(false, Ordering::Relaxed);
                                }
                                res?;
                            }
                            StageJob::MaterializeFile { req_idx, file } => {
                                let mut last = 0u64;
                                let mut pending = 0u64;
                                let materialized = materialize_with_store(
                                    file,
                                    sources,
                                    Some(range_store),
                                    &mut ctx,
                                    staging,
                                    cancellation,
                                    &mut |bytes| {
                                        let delta = bytes.saturating_sub(last);
                                        last = bytes;
                                        pending += delta;
                                        if pending >= PROGRESS_COALESCE_BYTES {
                                            let _ = tx.send(PipelineMsg::MatBytes(pending));
                                            pending = 0;
                                        }
                                    },
                                )?;
                                let tail = file.size().saturating_sub(last);
                                pending += tail;
                                if pending > 0 {
                                    let _ = tx.send(PipelineMsg::MatBytes(pending));
                                }
                                match materialized {
                                    Materialized::Ready => {}
                                    Materialized::UncheckedClone => {
                                        let _ = tx.send(PipelineMsg::UncheckedClone(req_idx));
                                    }
                                    Materialized::NeedsVerifiedSources => {
                                        stop.store(true, Ordering::Release);
                                        stage_queue.signal_stop();
                                        let _ = tx.send(PipelineMsg::NeedsRetry);
                                        return Ok(());
                                    }
                                }
                            }
                            StageJob::GiantBatch {
                                giant_idx,
                                batch_idx,
                            } => {
                                let giant = &giant_files[giant_idx];
                                let chunk_range = giant.batches[batch_idx].clone();
                                let mut batch_buf = giant.take_buf();
                                for expected in &giant.file.chunks[chunk_range] {
                                    if stop.load(Ordering::Acquire) {
                                        return Ok(());
                                    }
                                    cancellation_point(cancellation)?;
                                    if !materialize_chunk_to_sink(
                                        expected,
                                        sources,
                                        Some(range_store),
                                        &mut ctx,
                                        &mut batch_buf,
                                        cancellation,
                                        &mut |_| {},
                                    )? {
                                        stop.store(true, Ordering::Release);
                                        stage_queue.signal_stop();
                                        let _ = tx.send(PipelineMsg::NeedsRetry);
                                        return Ok(());
                                    }
                                }
                                if stop.load(Ordering::Acquire) {
                                    return Ok(());
                                }
                                let (written_bytes, written_batches, new_next_write) =
                                    giant.submit_batch(batch_idx, batch_buf, giant_window)?;
                                if written_bytes > 0 {
                                    let _ = tx.send(PipelineMsg::MatBytes(written_bytes));
                                }
                                if written_batches > 0 {
                                    stage_queue.advance_giant_window(
                                        giant_idx,
                                        written_batches,
                                        new_next_write,
                                        giant_window,
                                    );
                                }
                            }
                        }
                    }
                    Ok(())
                })();
                if outcome.is_err() {
                    stop.store(true, Ordering::Release);
                    stage_queue.signal_stop();
                }
                let _ = tx.send(PipelineMsg::StageDone(outcome));
            });
        }
        drop(tx);

        let mut dl_done_count = 0usize;
        let mut stage_done_count = 0usize;
        let mut err: Option<LauncherError> = None;

        let emit_mat =
            |completed: u64, watermark: &mut u64, progress: &mut dyn FnMut(OperationProgress)| {
                if mat_total > 0 && completed > *watermark {
                    *watermark = completed;
                    progress(OperationProgress {
                        stage: ProgressStage::Materialize,
                        completed,
                        total: Some(mat_total),
                    });
                }
            };

        while dl_done_count < dl_workers || stage_done_count < stage_workers {
            match rx.recv() {
                Ok(PipelineMsg::DlBytes(bytes)) => {
                    dl_completed = dl_completed.saturating_add(bytes).min(dl_total);
                    if !downloads_complete {
                        progress(OperationProgress {
                            stage: ProgressStage::Download,
                            completed: dl_completed,
                            total: Some(dl_total),
                        });
                    }
                }
                Ok(PipelineMsg::DlDone(res)) => {
                    dl_done_count += 1;
                    if let Err(failure) = res
                        && err.is_none()
                    {
                        err = Some(failure);
                    }
                    if dl_done_count == dl_workers && !downloads_complete {
                        downloads_complete = true;
                        dl_finished_at = Some(Instant::now());
                        if err.is_none() && !retry {
                            if dl_total > 0 && dl_completed < dl_total {
                                dl_completed = dl_total;
                                progress(OperationProgress {
                                    stage: ProgressStage::Download,
                                    completed: dl_total,
                                    total: Some(dl_total),
                                });
                            }
                            emit_mat(mat_completed, materialize_watermark, progress);
                        }
                    }
                }
                Ok(PipelineMsg::MatBytes(delta)) => {
                    mat_completed = mat_completed.saturating_add(delta).min(mat_total);
                    if downloads_complete && err.is_none() && !retry {
                        emit_mat(mat_completed, materialize_watermark, progress);
                    }
                }
                Ok(PipelineMsg::UncheckedClone(req_idx)) => {
                    unchecked_clones.push(required[req_idx].path.as_str());
                }
                Ok(PipelineMsg::NeedsRetry) => {
                    retry = true;
                }
                Ok(PipelineMsg::StageDone(res)) => {
                    stage_done_count += 1;
                    if let Err(failure) = res
                        && err.is_none()
                    {
                        err = Some(failure);
                    }
                }
                Err(_) => {
                    err.get_or_insert(LauncherError::of(FailureCode::Filesystem));
                    break;
                }
            }
        }
        err.map_or(Ok(()), Err)
    });

    if run_result.is_err() || retry {
        for giant in &giant_files {
            giant.cleanup_if_incomplete();
        }
    }
    run_result?;

    let finished = Instant::now();
    let dl_end = dl_finished_at.unwrap_or(finished);
    let acq_elapsed = dl_end.saturating_duration_since(started);
    let mat_elapsed = finished.saturating_duration_since(dl_end);

    if retry {
        Ok((
            MaterializePass::NeedsVerifiedSources,
            acq_elapsed,
            mat_elapsed,
        ))
    } else {
        Ok((
            MaterializePass::Ready(unchecked_clones),
            acq_elapsed,
            mat_elapsed,
        ))
    }
}

fn obtain_range(
    cache: &Path,
    range: &DownloadRange,
    source: &dyn ContentSource,
    range_store: &RangeStore,
    cancellation: &CancellationToken,
    progress: &mpsc::Sender<PipelineMsg>,
) -> Result<(), LauncherError> {
    let path = range.path(cache);
    let partial = path.with_extension("range.part");
    reject_symlink(&path)?;
    reject_symlink(&partial)?;
    if range_store.contains(&path) {
        return Ok(());
    }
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

    // Fast path: keep bounded transient range artifacts in RAM to avoid writing and re-reading
    // hundreds of MiB of work-set files on the happy path; spill partials to disk on cancel/error.
    if range_store.try_reserve(range.len()) {
        let outcome = (|| -> Result<(), LauncherError> {
            let mut buf = Vec::with_capacity(range.len() as usize);
            if retained > 0 {
                let existing =
                    fs::read(&partial).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
                if existing.len() as u64 != retained {
                    return Err(LauncherError::of(FailureCode::Filesystem));
                }
                buf.extend_from_slice(&existing);
            }
            let request_start = range
                .start
                .checked_add(retained)
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
            let response = {
                let mut sink = ProgressWriter {
                    inner: &mut buf,
                    progress: progress.clone(),
                    pending: 0,
                };
                let res = source.read_bundle_range(
                    range.bundle_id,
                    request_start,
                    range.end,
                    &mut sink,
                    cancellation,
                    &mut |_| {},
                );
                let _ = sink.flush();
                res
            };
            let persist_partial = |bytes: &[u8]| {
                if bytes.len() as u64 > retained && (bytes.len() as u64) < range.len() {
                    let _ = fs::write(&partial, bytes);
                }
            };
            let response = match response {
                Ok(response) => response,
                Err(error) => {
                    persist_partial(&buf);
                    return Err(error);
                }
            };
            if let Err(error) = cancellation_point(cancellation) {
                persist_partial(&buf);
                return Err(error);
            }
            if response.start != request_start
                || response.end != range.end
                || response.total != range.bundle_size
                || buf.len() as u64 != range.len()
            {
                persist_partial(&buf);
                return Err(LauncherError::of(FailureCode::RetryableNetwork));
            }
            if retained > 0 {
                let _ = fs::remove_file(&partial);
            }
            range_store.insert(path, Arc::from(buf));
            Ok(())
        })();
        if outcome.is_err() {
            range_store.release(range.len());
        }
        return outcome;
    }

    if retained < range.len() {
        let request_start = range
            .start
            .checked_add(retained)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&partial)
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        let mut output = BufWriter::with_capacity(MATERIALIZE_WRITE_BUFFER, file);
        let response = {
            let mut sink = ProgressWriter {
                inner: &mut output,
                progress: progress.clone(),
                pending: 0,
            };
            let response = source.read_bundle_range(
                range.bundle_id,
                request_start,
                range.end,
                &mut sink,
                cancellation,
                &mut |_| {},
            )?;
            sink.flush()
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            response
        };
        drop(output);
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
    }
    // Range files in `cache/` are transient work-set artifacts deleted after commit and
    // fully zstd/BLAKE3-verified during materialization; keeping them in page cache avoids
    // dozens of serialized fsync barriers while preserving resumability across cancellations.
    fs::rename(&partial, &path).map_err(|_| LauncherError::of(FailureCode::Filesystem))
}

#[derive(Debug)]
struct RangeEntry {
    start: u64,
    end: u64,
    path: PathBuf,
    bytes: OnceLock<Option<Arc<[u8]>>>,
}

#[derive(Default)]
struct RangeIndex {
    entries: Vec<RangeEntry>,
    by_bundle: HashMap<u64, Vec<(u64, usize)>>,
}

impl RangeIndex {
    #[cfg_attr(not(test), allow(dead_code))]
    fn new(ranges: &[DownloadRange], cache: &Path, store: Option<&RangeStore>) -> Self {
        let index = Self::pending(ranges, cache);
        for (id, entry) in index.entries.iter().enumerate() {
            let bytes = store.and_then(|s| s.get(&entry.path));
            index.mark_ready(id, bytes);
        }
        index
    }

    fn pending(ranges: &[DownloadRange], cache: &Path) -> Self {
        let mut entries = Vec::with_capacity(ranges.len());
        let mut by_bundle: HashMap<u64, Vec<(u64, usize)>> = HashMap::new();
        for (idx, range) in ranges.iter().enumerate() {
            entries.push(RangeEntry {
                start: range.start,
                end: range.end,
                path: range.path(cache),
                bytes: OnceLock::new(),
            });
            by_bundle
                .entry(range.bundle_id)
                .or_default()
                .push((range.start, idx));
        }
        for list in by_bundle.values_mut() {
            list.sort_unstable_by_key(|(start, _)| *start);
        }
        Self { entries, by_bundle }
    }

    fn entry(&self, id: usize) -> &RangeEntry {
        &self.entries[id]
    }

    fn mark_ready(&self, id: usize, bytes: Option<Arc<[u8]>>) {
        let _ = self.entries[id].bytes.set(bytes);
    }

    fn lookup_id(&self, chunk: &RmanChunk) -> Result<Option<usize>, LauncherError> {
        let Some(list) = self.by_bundle.get(&chunk.bundle_id) else {
            return Ok(None);
        };
        let end = chunk
            .offset
            .checked_add(u64::from(chunk.compressed_size))
            .and_then(|end| end.checked_sub(1))
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        let idx = list.partition_point(|(start, _)| *start <= chunk.offset);
        if idx > 0 {
            let entry_id = list[idx - 1].1;
            let entry = &self.entries[entry_id];
            if entry.start <= chunk.offset && entry.end >= end {
                return Ok(Some(entry_id));
            }
        }
        Ok(None)
    }

    fn lookup(&self, chunk: &RmanChunk) -> Result<Option<&RangeEntry>, LauncherError> {
        Ok(self.lookup_id(chunk)?.map(|id| &self.entries[id]))
    }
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

struct MaterializationSources<'a> {
    manifest: &'a AuthenticatedManifest,
    ranges: &'a RangeIndex,
    local_chunks: &'a BTreeMap<u64, LocalChunk>,
    clone_sources: &'a BTreeMap<String, CloneSource>,
    exempt: &'a ChunkExemptions,
}

struct ClonedDraft<'a> {
    retained: &'a [bool],
    // None means retained bytes get their first hash at the uncached staging gate.
    input: Option<BufReader<File>>,
    offset: Option<u64>,
}

impl ClonedDraft<'_> {
    fn can_retain(
        &mut self,
        index: usize,
        offset: u64,
        chunk: &super::model::Chunk,
        cancellation: &CancellationToken,
    ) -> Result<bool, LauncherError> {
        if !self.retained[index] {
            return Ok(false);
        }
        let Some(input) = &mut self.input else {
            return Ok(true);
        };
        if self.offset != Some(offset) {
            input
                .seek(SeekFrom::Start(offset))
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        }
        let digest = health::hash_buffered_chunk(input, chunk.size, cancellation)?;
        self.offset = digest.map(|_| offset + chunk.size);
        Ok(digest.is_some_and(|hash| {
            u64::from_le_bytes(hash.as_bytes()[..8].try_into().unwrap()) == chunk.id
        }))
    }
}

const MAX_OPEN_LOCAL_FILES: usize = 32;
const LOCAL_INPUT_BUFFER: usize = 64 * 1024;
const MATERIALIZE_WRITE_BUFFER: usize = 256 * 1024;

struct LocalInput {
    reader: BufReader<File>,
    len: u64,
    pos: u64,
    last_used: u64,
}

impl LocalInput {
    fn seek_to(&mut self, offset: u64) -> io::Result<()> {
        if self.pos == offset {
            return Ok(());
        }
        if offset > self.pos {
            let skip = offset - self.pos;
            let buffered = self.reader.buffer().len() as u64;
            if skip <= buffered {
                self.reader.consume(skip as usize);
                self.pos = offset;
                return Ok(());
            }
        }
        self.reader.seek(SeekFrom::Start(offset))?;
        self.pos = offset;
        Ok(())
    }
}

struct MaterializeContext {
    decoder: ChunkDecoder,
    local_inputs: HashMap<PathBuf, LocalInput>,
    clock: u64,
}

impl MaterializeContext {
    fn new() -> Result<Self, LauncherError> {
        Ok(Self {
            decoder: ChunkDecoder::new()?,
            local_inputs: HashMap::new(),
            clock: 0,
        })
    }

    fn open_local(&mut self, path: &Path) -> Result<&mut LocalInput, LauncherError> {
        self.clock += 1;
        let tick = self.clock;
        if self.local_inputs.contains_key(path) {
            let entry = self.local_inputs.get_mut(path).unwrap();
            entry.last_used = tick;
            return Ok(entry);
        }
        if self.local_inputs.len() >= MAX_OPEN_LOCAL_FILES
            && let Some(oldest) = self
                .local_inputs
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
        {
            self.local_inputs.remove(&oldest);
        }
        let file =
            open_local_file(path)?.ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        let len = file
            .metadata()
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?
            .len();
        let key = path.to_path_buf();
        self.local_inputs.insert(
            key.clone(),
            LocalInput {
                reader: BufReader::with_capacity(LOCAL_INPUT_BUFFER, file),
                len,
                pos: 0,
                last_used: tick,
            },
        );
        Ok(self.local_inputs.get_mut(&key).unwrap())
    }
}

const MAX_MATERIALIZE_WORKERS: usize = 4;
const GIANT_MATERIALIZE_BYTES: u64 = 16 * 1024 * 1024;
const GIANT_MATERIALIZE_CHUNKS: usize = 128;
const MATERIALIZE_BATCH_TARGET_BYTES: u64 = 4 * 1024 * 1024;
const PROGRESS_COALESCE_BYTES: u64 = 64 * 1024;

#[derive(Debug, PartialEq, Eq)]
enum Materialized {
    Ready,
    UncheckedClone,
    NeedsVerifiedSources,
}

enum MaterializePass<'a> {
    Ready(Vec<&'a str>),
    NeedsVerifiedSources,
}

fn materialize_worker_count() -> usize {
    thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .clamp(1, MAX_MATERIALIZE_WORKERS)
}

#[cfg_attr(not(test), allow(dead_code))]
fn materialize(
    file: &ManagedFile,
    sources: &MaterializationSources<'_>,
    ctx: &mut MaterializeContext,
    staging: &Path,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(u64),
) -> Result<Materialized, LauncherError> {
    materialize_with_store(file, sources, None, ctx, staging, cancellation, progress)
}

fn materialize_with_store(
    file: &ManagedFile,
    sources: &MaterializationSources<'_>,
    range_store: Option<&RangeStore>,
    ctx: &mut MaterializeContext,
    staging: &Path,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(u64),
) -> Result<Materialized, LauncherError> {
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
    let mut owns_temporary = false;
    let result = (|| {
        let defer_readback = !sources.exempt.deferred.is_empty();
        let mut draft = None;
        let raw_output = if let Some(source) = sources.clone_sources.get(&file.path)
            && let Some(output) = try_clone_staging_file(&source.path, &temporary)?
        {
            owns_temporary = true;
            output.set_len(file.size()).map_err(staging_io)?;
            // Verified reconstruction opens an independent readback cursor; the
            // optimistic attempt leaves the first hash to the staging gate.
            draft = Some(ClonedDraft {
                retained: &source.retained,
                input: if defer_readback {
                    None
                } else {
                    Some(BufReader::with_capacity(
                        health::SEQUENTIAL_BUFFER,
                        File::open(&temporary).map_err(staging_io)?,
                    ))
                },
                offset: Some(0),
            });
            output
        } else {
            let output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .map_err(staging_io)?;
            owns_temporary = true;
            output
        };
        let mut output = BufWriter::with_capacity(MATERIALIZE_WRITE_BUFFER, raw_output);
        let Some(retained) = write_materialized_chunks(
            file,
            sources,
            range_store,
            ctx,
            &mut output,
            draft,
            cancellation,
            progress,
        )?
        else {
            return Ok(Materialized::NeedsVerifiedSources);
        };
        output.flush().map_err(staging_io)?;
        let unchecked = defer_readback && retained > 0;
        if retained > 0 {
            let status = if unchecked { "unchecked" } else { "verified" };
            log::debug!(
                "materialize: retained {retained} {status} cloned bytes in {}",
                file.path
            );
        }
        drop(output);
        fs::rename(&temporary, &destination).map_err(staging_io)?;
        Ok(if unchecked {
            Materialized::UncheckedClone
        } else {
            Materialized::Ready
        })
    })();
    if !matches!(
        &result,
        Ok(Materialized::Ready | Materialized::UncheckedClone)
    ) && owns_temporary
    {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn materialize_chunk_to_sink<W: Write>(
    expected: &Chunk,
    sources: &MaterializationSources<'_>,
    range_store: Option<&RangeStore>,
    ctx: &mut MaterializeContext,
    sink: &mut W,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(u64),
) -> Result<bool, LauncherError> {
    if sources.exempt.zeros.contains(expected) {
        let mut written = 0;
        while written < expected.size {
            cancellation_point(cancellation)?;
            let n = (expected.size - written).min(ZERO_BLOCK.len() as u64) as usize;
            sink.write_all(&ZERO_BLOCK[..n]).map_err(staging_io)?;
            written += n as u64;
            progress(written);
        }
        return Ok(true);
    }
    if let Some(local) = sources.local_chunks.get(&expected.id) {
        let input = ctx.open_local(&local.path)?;
        return copy_local_chunk(local, expected.id, input, sink, cancellation, progress);
    }
    let chunk = sources
        .manifest
        .chunks
        .get(&expected.id)
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
    let range = match sources.ranges.lookup(chunk)? {
        Some(range) => range,
        None if sources.exempt.deferred.contains(&expected.id) => return Ok(false),
        None => return Err(LauncherError::of(FailureCode::UntrustedRelease)),
    };
    let decode_res = if let Some(bytes) = range.bytes.get().and_then(Option::as_ref) {
        ctx.decoder
            .decode_chunk_from_slice(bytes, range.start, chunk, sink, cancellation, progress)
    } else {
        ctx.decoder.decode_chunk_to_at(
            &range.path,
            range.start,
            chunk,
            sink,
            cancellation,
            progress,
        )
    };
    if let Err(error) = decode_res {
        log::debug!(
            "range decode failed: bundle={:016X} chunk={:016X} range_base={} code={}",
            chunk.bundle_id,
            chunk.id,
            range.start,
            error.code()
        );
        if matches!(error.classification(), FailureCode::UntrustedRelease) {
            if let Some(store) = range_store {
                store.evict(&range.path);
            }
            ctx.decoder.evict(&range.path);
            match fs::remove_file(&range.path) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(staging_io(err)),
            }
        }
        return Err(error);
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn write_materialized_chunks(
    file: &ManagedFile,
    sources: &MaterializationSources<'_>,
    range_store: Option<&RangeStore>,
    ctx: &mut MaterializeContext,
    output: &mut BufWriter<File>,
    mut draft: Option<ClonedDraft<'_>>,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(u64),
) -> Result<Option<u64>, LauncherError> {
    let mut done = 0u64;
    let mut output_offset = 0u64;
    let mut retained_bytes = 0u64;
    for (index, expected) in file.chunks.iter().enumerate() {
        cancellation_point(cancellation)?;
        if let Some(draft) = &mut draft
            && draft.can_retain(index, done, expected, cancellation)?
        {
            retained_bytes += expected.size;
            done += expected.size;
            progress(done);
            continue;
        }
        if output_offset != done {
            output.flush().map_err(staging_io)?;
            output.seek(SeekFrom::Start(done)).map_err(staging_io)?;
        }
        if !materialize_chunk_to_sink(
            expected,
            sources,
            range_store,
            ctx,
            output,
            cancellation,
            &mut |bytes| progress(done + bytes),
        )? {
            return Ok(None);
        }
        done += expected.size;
        output_offset = done;
    }
    Ok(Some(retained_bytes))
}

fn staging_io(error: io::Error) -> LauncherError {
    LauncherError::of(FailureCode::Filesystem).caused_by(error)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn try_clone_staging_file(source: &Path, temporary: &Path) -> Result<Option<File>, LauncherError> {
    use std::os::unix::fs::OpenOptionsExt;

    let input = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(source)
    {
        Ok(input) => input,
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Err(LauncherError::of(FailureCode::UnsafePath));
        }
        // Cloning is optional, and the original reconstruction may use other sources.
        Err(_) => return Ok(None),
    };
    if !input.metadata().map_err(staging_io)?.is_file() {
        return Err(LauncherError::of(FailureCode::UnsafePath));
    }
    clone_into_staging(&input, temporary)
}

#[cfg(target_os = "linux")]
fn clone_into_staging(input: &File, temporary: &Path) -> Result<Option<File>, LauncherError> {
    use std::os::fd::AsRawFd;

    const FICLONE: libc::c_ulong = 0x4004_9409;
    let output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(temporary)
        .map_err(staging_io)?;
    // SAFETY: both file descriptors are open; FICLONE clones only the source data.
    if unsafe { libc::ioctl(output.as_raw_fd(), FICLONE, input.as_raw_fd()) } == 0 {
        return Ok(Some(output));
    }
    drop(output);
    fs::remove_file(temporary).map_err(staging_io)?;
    Ok(None)
}

#[cfg(target_os = "macos")]
fn clone_into_staging(input: &File, temporary: &Path) -> Result<Option<File>, LauncherError> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let name = CString::new(temporary.as_os_str().as_bytes())
        .map_err(|_| LauncherError::of(FailureCode::UnsafePath))?;
    // SAFETY: input is open and name is NUL-terminated. fclonefileat never overwrites
    // an existing destination and does not create a file on failure.
    if unsafe { libc::fclonefileat(input.as_raw_fd(), libc::AT_FDCWD, name.as_ptr(), 0) } != 0 {
        return Ok(None);
    }
    let output = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(temporary);
    if let Ok(output) = output {
        let independent = input.metadata().and_then(|source| {
            output
                .metadata()
                .map(|draft| draft.is_file() && draft.nlink() == 1 && draft.ino() != source.ino())
        });
        if matches!(independent, Ok(true)) {
            return Ok(Some(output));
        }
    }
    fs::remove_file(temporary).map_err(staging_io)?;
    Ok(None)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn try_clone_staging_file(
    _source: &Path,
    _temporary: &Path,
) -> Result<Option<File>, LauncherError> {
    Ok(None)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn probe_reflink_support(parent: &Path, source: &Path) -> bool {
    let Ok(token) = generation() else {
        return false;
    };
    let probe = parent.join(format!(".spatula-reflink-probe-{token}"));
    let supported = matches!(try_clone_staging_file(source, &probe), Ok(Some(_)));
    if supported {
        let _ = fs::remove_file(&probe);
    }
    supported
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn probe_reflink_support(_parent: &Path, _source: &Path) -> bool {
    false
}

fn handle_local_chunk_mismatch(
    source: &LocalChunk,
    input: &LocalInput,
) -> Result<bool, LauncherError> {
    if let Some(expected_stamp) = &source.optimistic_stamp {
        let current_stamp = health::file_stamp(input.reader.get_ref())?;
        if current_stamp.as_slice() == expected_stamp.as_ref() {
            // Pre-existing corruption (file unchanged since planning): fall back once
            // to verified planning so a later copy or CDN download supplies the chunk.
            return Ok(false);
        }
    }
    Err(LauncherError::of(FailureCode::UntrustedRelease))
}

fn copy_local_chunk(
    source: &LocalChunk,
    expected_id: u64,
    input: &mut LocalInput,
    sink: &mut impl Write,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(u64),
) -> Result<bool, LauncherError> {
    if source
        .offset
        .checked_add(source.size)
        .is_none_or(|end| end > input.len)
    {
        return handle_local_chunk_mismatch(source, input);
    }
    input
        .seek_to(source.offset)
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    let mut remaining = source.size;
    let mut copied = 0u64;
    // Fast path when the whole chunk fits in the current read-ahead buffer.
    if remaining > 0 {
        cancellation_point(cancellation)?;
        let available = input
            .reader
            .fill_buf()
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        if available.is_empty() {
            return handle_local_chunk_mismatch(source, input);
        }
        if available.len() as u64 >= remaining {
            let take = remaining as usize;
            let slice = &available[..take];
            let digest = blake3::hash(slice);
            if u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap()) != expected_id {
                input.reader.consume(take);
                input.pos += remaining;
                return handle_local_chunk_mismatch(source, input);
            }
            sink.write_all(slice)
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            input.reader.consume(take);
            input.pos += remaining;
            progress(source.size);
            return Ok(true);
        }
    }
    let mut hasher = blake3::Hasher::new();
    while remaining > 0 {
        cancellation_point(cancellation)?;
        let available = input
            .reader
            .fill_buf()
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        if available.is_empty() {
            return handle_local_chunk_mismatch(source, input);
        }
        let take = usize::try_from(remaining.min(available.len() as u64)).unwrap();
        let slice = &available[..take];
        hasher.update(slice);
        sink.write_all(slice)
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        input.reader.consume(take);
        input.pos += take as u64;
        copied += take as u64;
        remaining -= take as u64;
        progress(copied);
    }
    let digest = hasher.finalize();
    if u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap()) != expected_id {
        return handle_local_chunk_mismatch(source, input);
    }
    Ok(true)
}

fn verify_tree<'a>(
    root: &Path,
    target: &'a TrustedTarget,
    unchecked_clones: &BTreeMap<&str, &[bool]>,
    deferred_reusables: &HashSet<String>,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(OperationProgress),
) -> Result<Option<health::StagedVerification<'a>>, LauncherError> {
    let mut deferred_mismatches = 0;
    let (report, proof) =
        health::inspect_staging(root, target, cancellation, progress, &mut |path, index| {
            if unchecked_clones
                .get(path)
                .and_then(|retained| retained.get(index))
                == Some(&true)
                || deferred_reusables.contains(path)
            {
                deferred_mismatches += 1;
            }
        })?;
    if proof.is_some() {
        return Ok(proof);
    }
    // Retry only a digest mismatch in bytes inherited from cloning or a deferred reusable file.
    // Missing/extra files, metadata drift and unrelated bad files fail closed.
    if deferred_mismatches > 0
        && deferred_mismatches == report.damaged.len()
        && report.missing.is_empty()
        && report.obsolete.is_empty()
    {
        return Ok(None);
    }
    Err(LauncherError::of(FailureCode::UntrustedRelease))
}

fn file_matches_expected_size(path: &Path, expected_size: u64) -> Result<bool, LauncherError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(LauncherError::of(FailureCode::Filesystem)),
    };
    Ok(metadata.is_file() && !metadata.file_type().is_symlink() && metadata.len() == expected_size)
}

fn verify_files_parallel(
    root: &Path,
    candidates: &[(&str, &ManagedFile)],
    cancellation: &CancellationToken,
) -> Result<Vec<bool>, LauncherError> {
    let workers = materialize_worker_count().min(candidates.len());
    if workers <= 1 {
        let mut results = Vec::with_capacity(candidates.len());
        for &(_, file) in candidates {
            cancellation_point(cancellation)?;
            results.push(verify_file(&root.join(&file.path), file, cancellation)?);
        }
        return Ok(results);
    }
    let mut order: Vec<usize> = (0..candidates.len()).collect();
    order.sort_unstable_by_key(|&idx| std::cmp::Reverse(candidates[idx].1.size()));
    let results: Vec<AtomicBool> = (0..candidates.len())
        .map(|_| AtomicBool::new(false))
        .collect();
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let first_error: Mutex<Option<LauncherError>> = Mutex::new(None);
    thread::scope(|scope| {
        for _ in 0..workers {
            let order = &order;
            let results = &results;
            let next = &next;
            let failed = &failed;
            let first_error = &first_error;
            scope.spawn(move || {
                loop {
                    if failed.load(Ordering::Acquire) {
                        break;
                    }
                    let pos = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&slot) = order.get(pos) else {
                        break;
                    };
                    let (_, file) = candidates[slot];
                    match cancellation_point(cancellation)
                        .and_then(|()| verify_file(&root.join(&file.path), file, cancellation))
                    {
                        Ok(valid) => results[slot].store(valid, Ordering::Relaxed),
                        Err(err) => {
                            failed.store(true, Ordering::Release);
                            let mut guard = first_error.lock().unwrap();
                            if guard.is_none() {
                                *guard = Some(err);
                            }
                            break;
                        }
                    }
                }
            });
        }
    });
    if let Some(err) = first_error.into_inner().unwrap() {
        return Err(err);
    }
    Ok(results.into_iter().map(AtomicBool::into_inner).collect())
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
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() != expected.size()
    {
        return Ok(false);
    }
    let mut input = BufReader::with_capacity(
        health::SEQUENTIAL_BUFFER,
        File::open(path).map_err(staging_io)?,
    );
    for chunk in &expected.chunks {
        let digest = match health::hash_buffered_chunk(&mut input, chunk.size, cancellation)? {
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

fn copy_regular(
    source: &Path,
    destination: &Path,
    try_reflink: &mut bool,
) -> Result<(), LauncherError> {
    let metadata =
        fs::symlink_metadata(source).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(LauncherError::of(FailureCode::UnsafePath));
    }
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    }
    copy_regular_data(source, destination, &metadata, try_reflink)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn copy_regular_data(
    source: &Path,
    destination: &Path,
    metadata: &fs::Metadata,
    try_reflink: &mut bool,
) -> Result<(), LauncherError> {
    if *try_reflink {
        let input = File::open(source).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        if let Some(output) = clone_into_staging(&input, destination)? {
            if fs::set_permissions(destination, metadata.permissions()).is_ok() {
                return Ok(());
            }
            drop(output);
            fs::remove_file(destination).map_err(staging_io)?;
        } else {
            *try_reflink = false;
        }
    }
    fs::copy(source, destination).map_err(staging_io)?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn copy_regular_data(
    source: &Path,
    destination: &Path,
    _metadata: &fs::Metadata,
    _try_reflink: &mut bool,
) -> Result<(), LauncherError> {
    fs::copy(source, destination).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    Ok(())
}

fn copy_excluded(
    source: &Path,
    staging: &Path,
    try_reflink: &mut bool,
    cancellation: &CancellationToken,
) -> Result<(), LauncherError> {
    for relative in EXCLUDED_PATHS {
        let path = source.join(relative);
        if path.exists() {
            copy_directory(&path, &staging.join(relative), try_reflink, cancellation)?;
        }
    }
    Ok(())
}

fn copy_directory(
    source: &Path,
    destination: &Path,
    try_reflink: &mut bool,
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
                try_reflink,
                cancellation,
            )?;
        } else if metadata.is_file() {
            copy_regular(
                &entry.path(),
                &destination.join(entry.file_name()),
                try_reflink,
            )?;
        } else {
            return Err(LauncherError::of(FailureCode::UnsafePath));
        }
    }
    Ok(())
}

fn collect_sync_entries(
    root: &Path,
    files: &mut Vec<PathBuf>,
    dirs: &mut Vec<PathBuf>,
) -> Result<(), LauncherError> {
    for entry in fs::read_dir(root).map_err(|_| LauncherError::of(FailureCode::Filesystem))? {
        let entry = entry.map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        if file_type.is_dir() {
            collect_sync_entries(&path, files, dirs)?;
        } else if file_type.is_file() {
            files.push(path);
        }
    }
    dirs.push(root.to_path_buf());
    Ok(())
}

fn sync_one_file(path: &Path) -> Result<(), LauncherError> {
    #[cfg(windows)]
    let file = OpenOptions::new().write(true).open(path);
    #[cfg(not(windows))]
    let file = File::open(path);
    file.and_then(|file| file.sync_all())
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))
}

const MAX_SYNC_WORKERS: usize = 32;

fn sync_paths_parallel<F>(
    paths: &[PathBuf],
    max_workers: usize,
    sync_one: F,
) -> Result<(), LauncherError>
where
    F: Fn(&Path) -> Result<(), LauncherError> + Sync,
{
    let worker_count = paths.len().min(max_workers);
    if worker_count <= 1 {
        for path in paths {
            sync_one(path)?;
        }
        return Ok(());
    }
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let first_error: Mutex<Option<LauncherError>> = Mutex::new(None);
    thread::scope(|scope| {
        for _ in 0..worker_count {
            let next = &next;
            let failed = &failed;
            let first_error = &first_error;
            let sync_one = &sync_one;
            scope.spawn(move || {
                loop {
                    if failed.load(Ordering::Acquire) {
                        break;
                    }
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    let Some(path) = paths.get(idx) else {
                        break;
                    };
                    if let Err(err) = sync_one(path) {
                        failed.store(true, Ordering::Release);
                        let mut guard = first_error.lock().unwrap();
                        if guard.is_none() {
                            *guard = Some(err);
                        }
                        break;
                    }
                }
            });
        }
    });
    if let Some(err) = first_error.into_inner().unwrap() {
        return Err(err);
    }
    Ok(())
}

fn sync_tree(root: &Path) -> Result<(), LauncherError> {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    collect_sync_entries(root, &mut files, &mut dirs)?;

    // Concurrent fsync lets journaling/COW filesystems (e.g. ext4 jbd2, btrfs log-tree)
    // coalesce many file and directory commits into far fewer disk flush barriers.
    // All files are flushed before directories so inode/data durability precedes entries.
    sync_paths_parallel(&files, MAX_SYNC_WORKERS, sync_one_file)?;
    sync_paths_parallel(&dirs, MAX_SYNC_WORKERS, sync_directory)?;
    Ok(())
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

pub(crate) fn stage_replace(path: &Path, bytes: &[u8]) -> Result<(), LauncherError> {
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
        drop(file);
        replace_file(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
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
        let deep = nested.join("deep");
        fs::create_dir_all(&deep).unwrap();
        let path = nested.join("staged.bin");
        let deep_path = deep.join("more.bin");
        let content = b"staged content";
        fs::write(&path, content).unwrap();
        fs::write(&deep_path, b"deep content").unwrap();

        sync_tree(temporary.path()).unwrap();

        assert_eq!(fs::read(path).unwrap(), content);
        assert_eq!(fs::read(deep_path).unwrap(), b"deep content");
    }

    #[test]
    fn sync_paths_parallel_visits_every_path_and_propagates_errors() {
        let paths: Vec<PathBuf> = (0..64).map(|i| PathBuf::from(format!("f{i}"))).collect();
        let seen = Mutex::new(BTreeSet::new());
        sync_paths_parallel(&paths, MAX_SYNC_WORKERS, |path| {
            seen.lock().unwrap().insert(path.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert_eq!(seen.into_inner().unwrap().len(), paths.len());

        let err = sync_paths_parallel(&paths, MAX_SYNC_WORKERS, |path| {
            if path == Path::new("f17") {
                Err(LauncherError::of(FailureCode::Filesystem))
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert_eq!(err.classification(), FailureCode::Filesystem);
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
    ) -> (Vec<DownloadRange>, RangeIndex) {
        let ranges = download_ranges(
            manifest,
            target,
            &BTreeSet::new(),
            &BTreeMap::new(),
            &ChunkExemptions::default(),
        )
        .unwrap();
        write_ranges(cache, &ranges, payload);
        let paths = RangeIndex::new(&ranges, cache, None);
        (ranges, paths)
    }

    #[test]
    fn materialize_reconstructs_files_with_monotonic_progress() {
        let (manifest, target, content_a, content_b, payload, temporary) = scenario();
        let cache = temporary.path().join("cache");
        let (_, range_paths) = range_paths(&manifest, &target, &cache, &payload);
        let sources = MaterializationSources {
            manifest: &manifest,
            ranges: &range_paths,
            local_chunks: &BTreeMap::new(),
            clone_sources: &BTreeMap::new(),
            exempt: &ChunkExemptions::default(),
        };
        let staging = temporary.path().join("staging");
        let mut ctx = MaterializeContext::new().unwrap();
        for file in &target.files {
            let mut steps = Vec::new();
            materialize(
                file,
                &sources,
                &mut ctx,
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
        let sources = MaterializationSources {
            manifest: &manifest,
            ranges: &range_paths,
            local_chunks: &BTreeMap::new(),
            clone_sources: &BTreeMap::new(),
            exempt: &ChunkExemptions::default(),
        };
        let missing = ManagedFile::new(
            "missing.bin",
            vec![Chunk {
                id: u64::MAX,
                size: 64,
            }],
        );
        let mut ctx = MaterializeContext::new().unwrap();
        let result = materialize(
            &missing,
            &sources,
            &mut ctx,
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
        let sources = MaterializationSources {
            manifest: &manifest,
            ranges: &range_paths,
            local_chunks: &BTreeMap::new(),
            clone_sources: &BTreeMap::new(),
            exempt: &ChunkExemptions::default(),
        };
        let staging = temporary.path().join("staging");
        let mut ctx = MaterializeContext::new().unwrap();
        for file in &target.files {
            materialize(
                file,
                &sources,
                &mut ctx,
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

    #[test]
    fn clone_hint_requires_identical_offsets_and_a_majority_of_the_file() {
        let (_, mut target, _, _, _, temporary) = scenario();
        let large = Chunk {
            id: 10,
            size: MIN_RETAINED_CLONE_BYTES,
        };
        let small = Chunk { id: 20, size: 10 };
        target.files = vec![ManagedFile::new("known.bin", vec![small, large, small])];
        let state = InstallState::for_target(&target, "1".repeat(32));
        let old = state.file_records().next().unwrap();
        let changed = Chunk { id: 30, ..small };
        let same_position = ManagedFile::new("known.bin", vec![changed, large, changed]);
        let hint = clone_source(temporary.path(), &old, &same_position).unwrap();
        assert_eq!(hint.path, temporary.path().join("known.bin"));
        assert_eq!(hint.retained, [false, true, false]);
        let shifted = ManagedFile::new("known.bin", vec![large, small]);
        assert!(clone_source(temporary.path(), &old, &shifted).is_none());
        let mostly_new = ManagedFile::new(
            "known.bin",
            vec![
                small,
                large,
                Chunk {
                    id: 40,
                    size: large.size * 2,
                },
            ],
        );
        assert!(clone_source(temporary.path(), &old, &mostly_new).is_none());
    }

    #[test]
    fn clone_only_index_excludes_ids_needed_at_other_offsets() {
        let (_, mut target, _, _, _, temporary) = scenario();
        let chunk = |id| Chunk { id, size: 8 };
        target.files = vec![
            ManagedFile::new("a.bin", vec![chunk(1), chunk(2), chunk(3)]),
            ManagedFile::new("b.bin", vec![chunk(1), chunk(2), chunk(4)]),
            ManagedFile::new("c.bin", vec![chunk(1), chunk(3)]),
        ];
        let clone = |path: &str, retained| {
            (
                path.to_string(),
                CloneSource {
                    path: temporary.path().join(path),
                    retained,
                },
            )
        };
        let clones = BTreeMap::from([
            clone("a.bin", vec![true, true, true]),
            clone("b.bin", vec![true, false, true]),
        ]);
        let reusable = BTreeSet::from(["c.bin".into()]);
        assert_eq!(
            clone_only_ids(&target, &reusable, &clones, &CancellationToken::new()).unwrap(),
            HashSet::from([1, 3, 4])
        );
        assert_eq!(
            clone_only_ids(
                &target,
                &BTreeSet::new(),
                &clones,
                &CancellationToken::new()
            )
            .unwrap(),
            HashSet::from([4])
        );
    }

    #[test]
    fn unavailable_deferred_clone_does_not_publish_an_incomplete_file() {
        let (manifest, target, _, _, _, temporary) = scenario();
        let file = &target.files[0];
        let clone_sources = BTreeMap::from([(
            file.path.clone(),
            CloneSource {
                path: temporary.path().join("missing.bin"),
                retained: vec![true],
            },
        )]);
        let exempt = ChunkExemptions {
            deferred: HashSet::from([file.chunks[0].id]),
            ..Default::default()
        };
        let sources = MaterializationSources {
            manifest: &manifest,
            ranges: &RangeIndex::default(),
            local_chunks: &BTreeMap::new(),
            clone_sources: &clone_sources,
            exempt: &exempt,
        };
        let staging = temporary.path().join("staging");
        let mut ctx = MaterializeContext::new().unwrap();
        assert_eq!(
            materialize(
                file,
                &sources,
                &mut ctx,
                &staging,
                &CancellationToken::new(),
                &mut |_| {}
            )
            .unwrap(),
            Materialized::NeedsVerifiedSources
        );
        assert!(fs::read_dir(staging).unwrap().next().is_none());
    }

    #[test]
    fn cloned_draft_hashes_retained_bytes_and_repairs_corrupt_candidates() {
        let (manifest, target, a, b, payload, temporary) = scenario();
        let cache = temporary.path().join("cache");
        let (_, ranges) = range_paths(&manifest, &target, &cache, &payload);
        let sources = MaterializationSources {
            manifest: &manifest,
            ranges: &ranges,
            local_chunks: &BTreeMap::new(),
            clone_sources: &BTreeMap::new(),
            exempt: &ChunkExemptions::default(),
        };
        let chunk_a = target.files[0].chunks[0];
        let chunk_b = target.files[2].chunks[0];
        let expected = ManagedFile::new("draft.bin", vec![chunk_a, chunk_b, chunk_b, chunk_a]);
        let prior = [a.clone(), vec![0; 2 * b.len()], a.clone()].concat();
        let path = temporary.path().join("draft.bin");
        fs::write(&path, prior).unwrap();
        let mut output = BufWriter::new(OpenOptions::new().write(true).open(&path).unwrap());
        let draft = ClonedDraft {
            retained: &[true, true, false, true],
            input: Some(BufReader::new(File::open(&path).unwrap())),
            offset: Some(0),
        };
        let mut steps = Vec::new();
        let mut ctx = MaterializeContext::new().unwrap();
        let retained = write_materialized_chunks(
            &expected,
            &sources,
            None,
            &mut ctx,
            &mut output,
            Some(draft),
            &CancellationToken::new(),
            &mut |bytes| steps.push(bytes),
        )
        .unwrap();
        output.flush().unwrap();
        assert_eq!(retained, Some(2 * chunk_a.size));
        assert_eq!(steps.last(), Some(&expected.size()));
        assert!(steps.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!(
            fs::read(path).unwrap(),
            [a.clone(), b.clone(), b, a].concat()
        );
    }

    #[test]
    fn staging_gate_retries_only_corrupt_inherited_bytes() {
        let (manifest, target, a, b, payload, temporary) = scenario();
        let cache = temporary.path().join("cache");
        let (_, ranges) = range_paths(&manifest, &target, &cache, &payload);
        let staging = temporary.path().join("staging");
        fs::create_dir(&staging).unwrap();
        fs::write(staging.join("one.bin"), &a).unwrap();
        fs::write(staging.join("two.bin"), &b).unwrap();
        let three = staging.join("three.bin");
        let actual = [b.clone(), a.clone()].concat();
        let mut corrupted = actual.clone();
        corrupted[0] ^= 1;
        fs::write(&three, &corrupted).unwrap();
        let sources = MaterializationSources {
            manifest: &manifest,
            ranges: &ranges,
            local_chunks: &BTreeMap::new(),
            clone_sources: &BTreeMap::new(),
            exempt: &ChunkExemptions::default(),
        };
        let retained = [true, false];
        let draft = ClonedDraft {
            retained: &retained,
            input: None,
            offset: Some(0),
        };
        let mut output = BufWriter::new(OpenOptions::new().write(true).open(&three).unwrap());
        let token = CancellationToken::new();
        let mut ctx = MaterializeContext::new().unwrap();
        assert_eq!(
            write_materialized_chunks(
                &target.files[1],
                &sources,
                None,
                &mut ctx,
                &mut output,
                Some(draft),
                &token,
                &mut |_| {}
            )
            .unwrap(),
            Some(b.len() as u64)
        );
        output.flush().unwrap();
        drop(output);
        assert_eq!(fs::read(&three).unwrap(), corrupted);

        let unchecked = BTreeMap::from([("three.bin", retained.as_slice())]);
        let no_reusables = HashSet::new();
        assert!(
            verify_tree(
                &staging,
                &target,
                &unchecked,
                &no_reusables,
                &token,
                &mut |_| {}
            )
            .unwrap()
            .is_none()
        );
        fs::write(staging.join("extra.bin"), b"unexpected").unwrap();
        assert_eq!(
            verify_tree(
                &staging,
                &target,
                &unchecked,
                &no_reusables,
                &token,
                &mut |_| {}
            )
            .err(),
            Some(LauncherError::of(FailureCode::UntrustedRelease))
        );
        fs::remove_file(staging.join("extra.bin")).unwrap();
        fs::write(staging.join("one.bin"), vec![0; a.len()]).unwrap();
        assert_eq!(
            verify_tree(
                &staging,
                &target,
                &unchecked,
                &no_reusables,
                &token,
                &mut |_| {}
            )
            .err(),
            Some(LauncherError::of(FailureCode::UntrustedRelease))
        );
        fs::write(staging.join("one.bin"), &a).unwrap();

        let mut rewritten_bad = actual.clone();
        rewritten_bad[b.len()] ^= 1;
        fs::write(&three, rewritten_bad).unwrap();
        assert_eq!(
            verify_tree(
                &staging,
                &target,
                &unchecked,
                &no_reusables,
                &token,
                &mut |_| {}
            )
            .err(),
            Some(LauncherError::of(FailureCode::UntrustedRelease))
        );
        fs::write(three, actual).unwrap();
        assert!(
            verify_tree(
                &staging,
                &target,
                &unchecked,
                &no_reusables,
                &token,
                &mut |_| {}
            )
            .unwrap()
            .is_some()
        );
    }

    #[test]
    fn unavailable_clone_source_falls_back_to_reconstruction() {
        let (manifest, target, a, _, payload, temporary) = scenario();
        let cache = temporary.path().join("cache");
        let (_, ranges) = range_paths(&manifest, &target, &cache, &payload);
        let file = &target.files[0];
        let clone_sources = BTreeMap::from([(
            file.path.clone(),
            CloneSource {
                path: temporary.path().join("missing.bin"),
                retained: vec![true],
            },
        )]);
        let sources = MaterializationSources {
            manifest: &manifest,
            ranges: &ranges,
            local_chunks: &BTreeMap::new(),
            clone_sources: &clone_sources,
            exempt: &ChunkExemptions::default(),
        };
        let staging = temporary.path().join("staging");
        let mut ctx = MaterializeContext::new().unwrap();
        materialize(
            file,
            &sources,
            &mut ctx,
            &staging,
            &CancellationToken::new(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(fs::read(staging.join(&file.path)).unwrap(), a);
    }

    #[test]
    fn builtin_zero_requires_matching_manifest_id_and_size() {
        let (mut manifest, _, _, _, _, _) = scenario();
        let (record, _) = encoded_chunk(&[0; 1024], 4, 0);
        let target = Chunk {
            id: record.id,
            size: 1024,
        };
        assert!(!ZeroChunks::from_manifest(&manifest).contains(&target));
        manifest.chunks.insert(
            record.id,
            RmanChunk {
                uncompressed_size: 2048,
                ..record
            },
        );
        assert!(!ZeroChunks::from_manifest(&manifest).contains(&target));
        manifest.chunks.insert(record.id, record);
        assert!(ZeroChunks::from_manifest(&manifest).contains(&target));
        assert!(!ZeroChunks::from_manifest(&manifest).contains(&Chunk {
            size: 2048,
            ..target
        }));
    }

    #[test]
    fn replacement_keeps_the_active_source_intact_when_the_target_shrinks() {
        let (manifest, target, a, b, payload, temporary) = scenario();
        let cache = temporary.path().join("cache");
        let (_, ranges) = range_paths(&manifest, &target, &cache, &payload);
        let file = &target.files[0];
        let prior = [a.clone(), b].concat();
        let old = temporary.path().join("active.bin");
        fs::write(&old, &prior).unwrap();
        let clone_sources = BTreeMap::from([(
            file.path.clone(),
            CloneSource {
                path: old.clone(),
                retained: vec![true],
            },
        )]);
        let sources = MaterializationSources {
            manifest: &manifest,
            ranges: &ranges,
            local_chunks: &BTreeMap::new(),
            clone_sources: &clone_sources,
            exempt: &ChunkExemptions::default(),
        };
        let staging = temporary.path().join("staging");
        let mut ctx = MaterializeContext::new().unwrap();
        materialize(
            file,
            &sources,
            &mut ctx,
            &staging,
            &CancellationToken::new(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(fs::read(staging.join(&file.path)).unwrap(), a);
        assert_eq!(fs::read(old).unwrap(), prior);
    }
}
