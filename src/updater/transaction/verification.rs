//! Check reusable files and enforce the staged and promoted generation gates.

use super::files::{reject_symlink, staging_io};
use super::materialize::materialize_worker_count;
use crate::error::{FailureCode, LauncherError};
use crate::operation::{CancellationToken, OperationProgress};
use crate::updater::health;
use crate::updater::model::{InstallationHealth, ManagedFile, TrustedTarget};
use crate::updater::state::InstallState;
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

pub(super) fn verify_promoted(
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

pub(super) fn verify_tree<'a>(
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

pub(super) fn file_matches_expected_size(
    path: &Path,
    expected_size: u64,
) -> Result<bool, LauncherError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(LauncherError::of(FailureCode::Filesystem)),
    };
    Ok(metadata.is_file() && !metadata.file_type().is_symlink() && metadata.len() == expected_size)
}

pub(super) fn verify_files_parallel(
    root: &Path,
    candidates: &[(&str, &ManagedFile)],
    cancellation: &CancellationToken,
) -> Result<Vec<bool>, LauncherError> {
    let workers = materialize_worker_count().min(candidates.len());
    if workers <= 1 {
        let mut results = Vec::with_capacity(candidates.len());
        for &(_, file) in candidates {
            cancellation.check()?;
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
                    match cancellation
                        .check()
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
