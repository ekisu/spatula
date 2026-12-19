//! Classify files and budget space before staging a generation.

use super::files::{is_rotational_storage, probe_reflink_support, tree_bytes};
use super::local::{load_installed_manifest, reusable_local_chunks};
use super::ranges::{download_ranges, retained_range_bytes};
use super::verification::{file_matches_expected_size, verify_files_parallel};
use super::{
    ChunkExemptions, ClonePlanning, CloneSource, ContentSource, PreparedPlan, SpaceProbe,
    ZeroChunks,
};
use crate::channel::ReleaseTrack;
use crate::config::LauncherPaths;
use crate::error::{FailureCode, LauncherError};
use crate::operation::CancellationToken;
use crate::updater::model::{EXCLUDED_PATHS, ManagedFile, STATE_FILE, TrustedTarget, UpdatePlan};
use crate::updater::parsing::AuthenticatedManifest;
use crate::updater::state::{InstallState, StateFileRef};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::Path;

const MIN_PROMOTION_OVERHEAD: u64 = 64 * 1024 * 1024;
pub(super) const MIN_RETAINED_CLONE_BYTES: u64 = 16 * 1024 * 1024;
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
    let old_state = if paths.managed_root.join(STATE_FILE).is_file() {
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

pub(super) fn plan_with_old_manifest(
    paths: &LauncherPaths,
    target: &TrustedTarget,
    manifest: Option<&AuthenticatedManifest>,
    preloaded_state: Option<&InstallState>,
    old_manifest: Option<&AuthenticatedManifest>,
    clone_planning: ClonePlanning,
    cancellation: &CancellationToken,
) -> Result<PreparedPlan, LauncherError> {
    let rotational_storage = paths
        .managed_root
        .parent()
        .is_some_and(is_rotational_storage);
    plan_with_old_manifest_for_storage(
        paths,
        target,
        manifest,
        preloaded_state,
        old_manifest,
        clone_planning,
        rotational_storage,
        cancellation,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn plan_with_old_manifest_for_storage(
    paths: &LauncherPaths,
    target: &TrustedTarget,
    manifest: Option<&AuthenticatedManifest>,
    preloaded_state: Option<&InstallState>,
    old_manifest: Option<&AuthenticatedManifest>,
    clone_planning: ClonePlanning,
    rotational_storage: bool,
    cancellation: &CancellationToken,
) -> Result<PreparedPlan, LauncherError> {
    let loaded_state;
    let old = match preloaded_state {
        Some(state) => Some(state),
        None if paths.managed_root.join(STATE_FILE).is_file() => {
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
            if rotational_storage {
                log::debug!("reconcile: skipping replacement clone sources on rotational storage");
            } else {
                for record in old.file_records() {
                    cancellation.check()?;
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
pub(super) fn clone_only_ids(
    target: &TrustedTarget,
    reusable: &BTreeSet<String>,
    clone_sources: &BTreeMap<String, CloneSource>,
    cancellation: &CancellationToken,
) -> Result<HashSet<u64>, LauncherError> {
    let mut covered = HashMap::new();
    for file in &target.files {
        cancellation.check()?;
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

pub(super) fn clone_source(
    root: &Path,
    old: &StateFileRef<'_>,
    file: &ManagedFile,
) -> Option<CloneSource> {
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

pub(super) fn preflight(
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
