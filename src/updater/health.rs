use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc};
use std::thread;

use crate::channel::ReleaseTrack;
use crate::error::{FailureCode, LauncherError};
use crate::operation::{CancellationToken, OperationProgress, ProgressStage};

use super::model::{HealthReport, InstallationHealth, ManagedFile, STATE_FILE, TrustedTarget};
use super::state::InstallState;
use super::verification_cache::{CacheEntry, VerificationCache, metadata_stamp};

#[derive(Clone, Copy)]
pub(crate) enum VerificationMode<'a> {
    Quick,
    Deep,
    Promoted(&'a StagedVerification<'a>),
}

type FileStamps = BTreeMap<String, CacheEntry>;

// Only a successful, uncached staging check can construct this evidence.
// It is tied to this target and never serialized or read from SQLite.
pub(crate) struct StagedVerification<'a> {
    target: &'a TrustedTarget,
    files: FileStamps,
}

// Ordinary Quick inspection has its own existing cache policy. Require a
// nonzero subsecond change time before accepting an in-memory stamp at commit; the
// Windows stamp does not record change time, so promotion there still hashes.
fn promotion_stamp_supported(metadata: &fs::Metadata) -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.ctime_nsec() != 0
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = metadata;
        false
    }
}

pub(crate) const SEQUENTIAL_BUFFER: usize = 1024 * 1024;

pub(crate) fn file_stamp(file: &fs::File) -> Result<Vec<u8>, LauncherError> {
    let metadata = file
        .metadata()
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    metadata_stamp(file, &metadata)
}

/// Hash directly from the read-ahead buffer. Only consume this chunk's bytes,
/// even when the underlying read filled the buffer past its signed boundary.
pub(crate) fn hash_buffered_chunk(
    reader: &mut impl BufRead,
    mut remaining: u64,
    cancellation: &CancellationToken,
) -> Result<Option<blake3::Hash>, LauncherError> {
    if remaining == 0 {
        return Ok(Some(blake3::hash(&[])));
    }
    if cancellation.is_cancelled() {
        return Err(LauncherError::of(FailureCode::Cancelled));
    }
    let available = reader
        .fill_buf()
        .map_err(|error| LauncherError::of(FailureCode::Filesystem).caused_by(error))?;
    if available.is_empty() {
        return Ok(None);
    }
    if available.len() as u64 >= remaining {
        let take = remaining as usize;
        let hash = blake3::hash(&available[..take]);
        reader.consume(take);
        return Ok(Some(hash));
    }
    let mut hasher = blake3::Hasher::new();
    let take = available.len();
    hasher.update(available);
    reader.consume(take);
    remaining -= take as u64;
    while remaining > 0 {
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        let available = reader
            .fill_buf()
            .map_err(|error| LauncherError::of(FailureCode::Filesystem).caused_by(error))?;
        if available.is_empty() {
            return Ok(None);
        }
        let take = remaining.min(available.len() as u64) as usize;
        hasher.update(&available[..take]);
        reader.consume(take);
        remaining -= take as u64;
    }
    Ok(Some(hasher.finalize()))
}

pub(crate) fn inspect(
    root: &Path,
    verification_cache: &Path,
    target: &TrustedTarget,
    mode: VerificationMode<'_>,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(OperationProgress),
) -> Result<HealthReport, LauncherError> {
    inspect_with_local(
        root,
        verification_cache,
        target,
        mode,
        cancellation,
        progress,
    )
    .map(|(report, _)| report)
}

pub(crate) fn inspect_with_local(
    root: &Path,
    verification_cache: &Path,
    target: &TrustedTarget,
    mode: VerificationMode<'_>,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(OperationProgress),
) -> Result<(HealthReport, super::model::LocalInstallInspection), LauncherError> {
    use super::model::{LocalInstallInspection, LocalInstallStatus};

    if cancellation.is_cancelled() {
        return Err(LauncherError::of(FailureCode::Cancelled));
    }
    let target_track = ReleaseTrack::from_state(target.channel.slug(), Some(&target.version_set))
        .expect("trusted target has a validated release track");
    if super::transaction::has_journal(root)? {
        if super::transaction::journal_release_track(root)
            .is_ok_and(|track| track.is_some_and(|track| track != target_track))
        {
            return Ok((
                HealthReport::classified(InstallationHealth::Foreign),
                LocalInstallInspection {
                    status: LocalInstallStatus::Foreign,
                    installed_release_version: None,
                },
            ));
        }
        let loaded_state = if root.join(STATE_FILE).is_file() {
            InstallState::load(root).ok()
        } else {
            None
        };
        if loaded_state
            .as_ref()
            .is_some_and(|state| !state.matches_track(target_track))
        {
            return Ok((
                HealthReport::classified(InstallationHealth::Foreign),
                LocalInstallInspection {
                    status: LocalInstallStatus::Foreign,
                    installed_release_version: None,
                },
            ));
        }
        return Ok((
            HealthReport::classified(InstallationHealth::Interrupted),
            LocalInstallInspection {
                status: LocalInstallStatus::Interrupted,
                installed_release_version: loaded_state
                    .map(|state| state.release_version().to_owned()),
            },
        ));
    }
    if !root.exists() {
        return Ok((
            HealthReport::classified(InstallationHealth::Absent),
            LocalInstallInspection {
                status: LocalInstallStatus::Absent,
                installed_release_version: None,
            },
        ));
    }
    if !root.is_dir() {
        return Ok((
            HealthReport::classified(InstallationHealth::Foreign),
            LocalInstallInspection {
                status: LocalInstallStatus::Foreign,
                installed_release_version: None,
            },
        ));
    }
    if is_empty(root)? {
        return Ok((
            HealthReport::classified(InstallationHealth::Absent),
            LocalInstallInspection {
                status: LocalInstallStatus::Absent,
                installed_release_version: None,
            },
        ));
    }
    if !root.join(STATE_FILE).is_file() {
        return Ok((
            HealthReport::classified(InstallationHealth::Foreign),
            LocalInstallInspection {
                status: LocalInstallStatus::Foreign,
                installed_release_version: None,
            },
        ));
    }

    let state = match InstallState::load(root) {
        Ok(state) => state,
        Err(failure) if failure.classification() == FailureCode::UntrustedRelease => {
            return Ok((
                HealthReport::classified(InstallationHealth::Foreign),
                LocalInstallInspection {
                    status: LocalInstallStatus::Foreign,
                    installed_release_version: None,
                },
            ));
        }
        Err(error) => return Err(error),
    };
    if !state.matches_track(target_track) {
        return Ok((
            HealthReport::classified(InstallationHealth::Foreign),
            LocalInstallInspection {
                status: LocalInstallStatus::Foreign,
                installed_release_version: None,
            },
        ));
    }
    let local = LocalInstallInspection {
        status: LocalInstallStatus::Owned,
        installed_release_version: Some(state.release_version().to_owned()),
    };
    if !state.matches_identity(target) {
        return Ok((
            HealthReport::classified(InstallationHealth::Outdated),
            local,
        ));
    }
    if !state.matches_selection(target) {
        let mut report = HealthReport::classified(InstallationHealth::Damaged);
        report.damaged.push(STATE_FILE.to_string());
        return Ok((report, local));
    }

    let report = inspect_tree_cached(
        root,
        verification_cache,
        target,
        state.generation(),
        mode,
        cancellation,
        progress,
    )?;
    Ok((report, local))
}

pub(crate) fn inspect_staging<'a>(
    root: &Path,
    target: &'a TrustedTarget,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(OperationProgress),
    chunk_mismatch: &mut dyn FnMut(&str, usize),
) -> Result<(HealthReport, Option<StagedVerification<'a>>), LauncherError> {
    let mut files = FileStamps::new();
    let report = inspect_tree_inner(
        root,
        target,
        ScanStamps::Staging(&mut files),
        cancellation,
        progress,
        chunk_mismatch,
    )?;
    let proof = (report.classification == InstallationHealth::Current)
        .then_some(StagedVerification { target, files });
    Ok((report, proof))
}

pub(crate) fn inspect_tree_cached(
    root: &Path,
    verification_cache: &Path,
    target: &TrustedTarget,
    generation: &str,
    mode: VerificationMode<'_>,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(OperationProgress),
) -> Result<HealthReport, LauncherError> {
    let mut cache = match VerificationCache::open(verification_cache) {
        Ok(cache) => Some(cache),
        Err(error) => {
            log::warn!("verification cache unavailable: {}", error.code());
            None
        }
    };
    let quick_stamps = if matches!(mode, VerificationMode::Quick) {
        cache
            .as_ref()
            .and_then(|cache| cache.load(generation, &target.manifest_sha256).ok())
    } else {
        None
    }
    .unwrap_or_default();
    let cached = match mode {
        VerificationMode::Promoted(staged) if std::ptr::eq(staged.target, target) => &staged.files,
        _ => &quick_stamps,
    };
    let mut verified = FileStamps::new();
    let mut reused = 0;
    let report = inspect_tree_inner(
        root,
        target,
        ScanStamps::Active {
            candidates: cached,
            verified: &mut verified,
            reused: &mut reused,
        },
        cancellation,
        progress,
        &mut |_, _| {},
    )?;
    if matches!(mode, VerificationMode::Promoted(_)) {
        log::debug!(
            "promotion: retained {reused} staged file stamps; rehashed {} files",
            verified.len() - reused
        );
    }
    if let Some(cache) = cache.as_mut() {
        let result = if report.classification == InstallationHealth::Current {
            if matches!(mode, VerificationMode::Quick) && *cached == verified {
                Ok(())
            } else {
                cache.replace(generation, &target.manifest_sha256, &verified)
            }
        } else {
            cache.invalidate(generation, &target.manifest_sha256)
        };
        if let Err(error) = result {
            log::warn!("verification cache update failed: {}", error.code());
        }
    }
    Ok(report)
}

enum ScanStamps<'a> {
    Staging(&'a mut FileStamps),
    Active {
        candidates: &'a FileStamps,
        verified: &'a mut FileStamps,
        reused: &'a mut usize,
    },
}

const PARALLEL_VERIFY_MIN_BYTES: u64 = 4 * 1024 * 1024;
const GIANT_FILE_MIN_BYTES: u64 = 32 * 1024 * 1024;
const GIANT_FILE_MIN_CHUNKS: usize = 256;
const GIANT_BATCH_TARGET_BYTES: usize = 2 * 1024 * 1024;
const MAX_VERIFY_WORKERS: usize = 8;

fn inspect_tree_inner(
    root: &Path,
    target: &TrustedTarget,
    mut stamps: ScanStamps<'_>,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(OperationProgress),
    chunk_mismatch: &mut dyn FnMut(&str, usize),
) -> Result<HealthReport, LauncherError> {
    let mut actual = BTreeMap::new();
    inventory(root, root, &mut actual)?;
    let expected = target
        .files
        .iter()
        .map(|file| (file.path.to_ascii_lowercase(), file))
        .collect::<Vec<_>>();
    let mut report = HealthReport::classified(InstallationHealth::Current);
    let mut completed = 0u64;
    let mut hashed_any = false;
    let total = target.total_bytes();

    // Phase 1: check presence and metadata-cache hits sequentially; queue uncached files for hashing.
    let mut results: Vec<Option<FileVerification>> = (0..expected.len()).map(|_| None).collect();
    let mut pending_hash: Vec<(usize, &PathBuf, &ManagedFile, u64)> = Vec::new();
    for (slot, (key, file)) in expected.iter().enumerate() {
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        match actual.get(key) {
            None => report.missing.push(file.path.clone()),
            Some(path) => {
                let candidate = match &stamps {
                    ScanStamps::Staging(_) => None,
                    ScanStamps::Active { candidates, .. } => candidates.get(&file.path),
                };
                if let Some(cached) = candidate {
                    let expected_size = file.size();
                    match check_cached_hit(path, expected_size, cached)? {
                        CacheCheck::Hit(verified) => {
                            completed += expected_size;
                            progress(OperationProgress {
                                stage: if hashed_any {
                                    ProgressStage::Verify
                                } else {
                                    ProgressStage::Inspect
                                },
                                completed,
                                total: Some(total),
                            });
                            results[slot] = Some(verified);
                        }
                        CacheCheck::Damaged => {
                            results[slot] = Some(FileVerification::Damaged);
                        }
                        CacheCheck::Miss => {
                            hashed_any = true;
                            pending_hash.push((slot, path, file, expected_size));
                        }
                    }
                } else {
                    hashed_any = true;
                    pending_hash.push((slot, path, file, file.size()));
                }
            }
        }
    }

    // Phase 2: content-verify uncached files (sequentially for tiny sets, in parallel for real trees).
    let pending_bytes: u64 = pending_hash.iter().map(|(_, _, _, size)| *size).sum();
    let workers = thread::available_parallelism()
        .map_or(1, |count| count.get())
        .clamp(1, MAX_VERIFY_WORKERS);

    if workers <= 1 || pending_bytes < PARALLEL_VERIFY_MIN_BYTES {
        for (slot, path, file, expected_size) in pending_hash {
            if cancellation.is_cancelled() {
                return Err(LauncherError::of(FailureCode::Cancelled));
            }
            let verified = verify_file_sequential(
                path,
                file,
                expected_size,
                cancellation,
                &mut completed,
                total,
                progress,
            )?;
            results[slot] = Some(verified);
        }
    } else {
        let mut giant_files = Vec::new();
        let mut normal_files = Vec::new();
        for item in pending_hash {
            if item.3 >= GIANT_FILE_MIN_BYTES && item.2.chunks.len() >= GIANT_FILE_MIN_CHUNKS {
                giant_files.push(item);
            } else {
                normal_files.push(item);
            }
        }

        // Giant files (e.g. pakchunk1-WindowsClient.ucas): 1 sequential reader + parallel BLAKE3 workers.
        for (slot, path, file, expected_size) in giant_files {
            if cancellation.is_cancelled() {
                return Err(LauncherError::of(FailureCode::Cancelled));
            }
            let verified = verify_giant_file_parallel(
                path,
                file,
                expected_size,
                workers,
                cancellation,
                &mut completed,
                total,
                progress,
            )?;
            results[slot] = Some(verified);
        }

        // Remaining files: LPT-scheduled across bounded worker threads.
        if !normal_files.is_empty() {
            normal_files.sort_unstable_by_key(|a| std::cmp::Reverse(a.3));
            let worker_count = workers.min(normal_files.len());
            let next_index = AtomicUsize::new(0);
            let failed = AtomicBool::new(false);
            let collected: Vec<Mutex<Option<FileVerification>>> =
                (0..normal_files.len()).map(|_| Mutex::new(None)).collect();
            let (tx, rx) = mpsc::channel::<VerifyMessage>();
            let first_error: Result<(), LauncherError> = thread::scope(|scope| {
                for _ in 0..worker_count {
                    let normal_files = &normal_files;
                    let next_index = &next_index;
                    let failed = &failed;
                    let collected = &collected;
                    let tx = tx.clone();
                    scope.spawn(move || {
                        let outcome = loop {
                            if failed.load(Ordering::Acquire) {
                                break Ok(());
                            }
                            let idx = next_index.fetch_add(1, Ordering::Relaxed);
                            let Some(&(_, path, file, expected_size)) = normal_files.get(idx)
                            else {
                                break Ok(());
                            };
                            match verify_file_worker(path, file, expected_size, cancellation, &tx) {
                                Ok(verified) => {
                                    *collected[idx].lock().unwrap() = Some(verified);
                                }
                                Err(err) => {
                                    failed.store(true, Ordering::Release);
                                    break Err(err);
                                }
                            }
                        };
                        let _ = tx.send(VerifyMessage::Done(outcome));
                    });
                }
                drop(tx);
                let mut done = 0usize;
                let mut err: Option<LauncherError> = None;
                while done < worker_count {
                    match rx.recv() {
                        Ok(VerifyMessage::Bytes(delta)) => {
                            completed = completed.saturating_add(delta).min(total);
                            progress(OperationProgress {
                                stage: ProgressStage::Verify,
                                completed,
                                total: Some(total),
                            });
                        }
                        Ok(VerifyMessage::Done(res)) => {
                            done += 1;
                            if let Err(failure) = res
                                && err.is_none()
                            {
                                err = Some(failure);
                            }
                        }
                        Err(_) => break,
                    }
                }
                err.map_or(Ok(()), Err)
            });
            first_error?;
            for ((slot, _, _, _), cell) in normal_files.into_iter().zip(collected) {
                results[slot] = cell.into_inner().unwrap();
            }
        }
    }

    // Phase 3: apply results in deterministic sorted expected order.
    for ((_, file), verified) in expected.iter().zip(results) {
        let Some(verified) = verified else {
            continue;
        };
        match verified {
            FileVerification::Verified {
                entry,
                reused,
                promotable,
            } => match &mut stamps {
                ScanStamps::Staging(entries) if promotable => {
                    entries.insert(file.path.clone(), entry);
                }
                ScanStamps::Staging(_) => {}
                ScanStamps::Active {
                    verified,
                    reused: count,
                    ..
                } => {
                    **count += usize::from(reused);
                    verified.insert(file.path.clone(), entry);
                }
            },
            FileVerification::ChunkMismatch(index) => {
                chunk_mismatch(&file.path, index);
                report.damaged.push(file.path.clone());
            }
            FileVerification::Damaged => report.damaged.push(file.path.clone()),
        }
    }

    let expected_keys = expected.iter().map(|(key, _)| key).collect::<BTreeSet<_>>();
    report.obsolete.extend(
        actual
            .iter()
            .filter(|(key, _)| !expected_keys.contains(key))
            .map(|(_, path)| {
                path.strip_prefix(root)
                    .expect("inventoried path is under root")
                    .to_string_lossy()
                    .replace('\\', "/")
            }),
    );
    if !report.damaged.is_empty() || !report.missing.is_empty() || !report.obsolete.is_empty() {
        report.classification = InstallationHealth::Damaged;
    }
    Ok(report)
}

enum VerifyMessage {
    Bytes(u64),
    Done(Result<(), LauncherError>),
}

enum CacheCheck {
    Hit(FileVerification),
    Miss,
    Damaged,
}

enum FileVerification {
    Verified {
        entry: CacheEntry,
        reused: bool,
        promotable: bool,
    },
    ChunkMismatch(usize),
    Damaged,
}

fn open_verified_file(
    path: &Path,
    expected_size: u64,
) -> Result<Option<(fs::File, CacheEntry)>, LauncherError> {
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    if fs::symlink_metadata(path)
        .map_err(|source| {
            LauncherError::of(FailureCode::Filesystem)
                .caused_by(source)
                .note(format!("inspecting managed file {}", path.display()))
        })?
        .file_type()
        .is_symlink()
    {
        return Err(LauncherError::of(FailureCode::UnsafePath));
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|source| {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if source.raw_os_error() == Some(libc::ELOOP) {
            return LauncherError::of(FailureCode::UnsafePath);
        }
        LauncherError::of(FailureCode::Filesystem)
            .caused_by(source)
            .note(format!("opening managed file {}", path.display()))
    })?;
    let before = file.metadata().map_err(|source| {
        LauncherError::of(FailureCode::Filesystem)
            .caused_by(source)
            .note(format!("reading metadata of {}", path.display()))
    })?;
    if !before.is_file() || before.file_type().is_symlink() || before.len() != expected_size {
        return Ok(None);
    }
    let stamp = metadata_stamp(&file, &before)?;
    let entry = CacheEntry {
        size: before.len(),
        stamp,
    };
    Ok(Some((file, entry)))
}

fn check_cached_hit(
    path: &Path,
    expected_size: u64,
    cached: &CacheEntry,
) -> Result<CacheCheck, LauncherError> {
    let Some((file, entry)) = open_verified_file(path, expected_size)? else {
        return Ok(CacheCheck::Damaged);
    };
    if cached != &entry {
        return Ok(CacheCheck::Miss);
    }
    let after = file
        .metadata()
        .map_err(|source| LauncherError::of(FailureCode::Filesystem).caused_by(source))?;
    if metadata_stamp(&file, &after)? != entry.stamp {
        return Ok(CacheCheck::Damaged);
    }
    Ok(CacheCheck::Hit(FileVerification::Verified {
        entry,
        reused: true,
        promotable: false,
    }))
}

fn finish_verified_file(
    path: &Path,
    file: &fs::File,
    entry: CacheEntry,
) -> Result<FileVerification, LauncherError> {
    let after = file.metadata().map_err(|source| {
        LauncherError::of(FailureCode::Filesystem)
            .caused_by(source)
            .note(format!("re-reading metadata of {}", path.display()))
    })?;
    if metadata_stamp(file, &after)? != entry.stamp || after.len() != entry.size {
        return Ok(FileVerification::Damaged);
    }
    Ok(FileVerification::Verified {
        entry,
        reused: false,
        promotable: promotion_stamp_supported(&after),
    })
}

fn verify_file_sequential(
    path: &Path,
    expected: &ManagedFile,
    expected_size: u64,
    cancellation: &CancellationToken,
    completed: &mut u64,
    total: u64,
    progress: &mut dyn FnMut(OperationProgress),
) -> Result<FileVerification, LauncherError> {
    let Some((file, entry)) = open_verified_file(path, expected_size)? else {
        return Ok(FileVerification::Damaged);
    };
    let mut file = BufReader::with_capacity(SEQUENTIAL_BUFFER, file);
    for (index, chunk) in expected.chunks.iter().enumerate() {
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        let digest = match hash_buffered_chunk(&mut file, chunk.size, cancellation)? {
            Some(digest) => digest,
            None => return Ok(FileVerification::Damaged),
        };
        let actual = u64::from_le_bytes(digest.as_bytes()[..8].try_into().expect("eight bytes"));
        *completed += chunk.size;
        progress(OperationProgress {
            stage: ProgressStage::Verify,
            completed: *completed,
            total: Some(total),
        });
        if actual != chunk.id {
            return Ok(FileVerification::ChunkMismatch(index));
        }
    }
    let mut trailing = [0];
    if file.read(&mut trailing).map_err(|source| {
        LauncherError::of(FailureCode::Filesystem)
            .caused_by(source)
            .note(format!("reading tail of managed file {}", path.display()))
    })? != 0
    {
        return Ok(FileVerification::Damaged);
    }
    finish_verified_file(path, file.get_ref(), entry)
}

fn verify_file_worker(
    path: &Path,
    expected: &ManagedFile,
    expected_size: u64,
    cancellation: &CancellationToken,
    progress: &mpsc::Sender<VerifyMessage>,
) -> Result<FileVerification, LauncherError> {
    let Some((file, entry)) = open_verified_file(path, expected_size)? else {
        return Ok(FileVerification::Damaged);
    };
    let mut file = BufReader::with_capacity(SEQUENTIAL_BUFFER, file);
    let mut unreported = 0u64;
    for (index, chunk) in expected.chunks.iter().enumerate() {
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        let digest = match hash_buffered_chunk(&mut file, chunk.size, cancellation)? {
            Some(digest) => digest,
            None => return Ok(FileVerification::Damaged),
        };
        let actual = u64::from_le_bytes(digest.as_bytes()[..8].try_into().expect("eight bytes"));
        unreported += chunk.size;
        if unreported >= 256 * 1024 {
            let _ = progress.send(VerifyMessage::Bytes(unreported));
            unreported = 0;
        }
        if actual != chunk.id {
            if unreported > 0 {
                let _ = progress.send(VerifyMessage::Bytes(unreported));
            }
            return Ok(FileVerification::ChunkMismatch(index));
        }
    }
    if unreported > 0 {
        let _ = progress.send(VerifyMessage::Bytes(unreported));
    }
    let mut trailing = [0];
    if file.read(&mut trailing).map_err(|source| {
        LauncherError::of(FailureCode::Filesystem)
            .caused_by(source)
            .note(format!("reading tail of managed file {}", path.display()))
    })? != 0
    {
        return Ok(FileVerification::Damaged);
    }
    finish_verified_file(path, file.get_ref(), entry)
}

#[allow(clippy::too_many_arguments)]
fn verify_giant_file_parallel(
    path: &Path,
    expected: &ManagedFile,
    expected_size: u64,
    workers: usize,
    cancellation: &CancellationToken,
    completed: &mut u64,
    total: u64,
    progress: &mut dyn FnMut(OperationProgress),
) -> Result<FileVerification, LauncherError> {
    let Some((mut file, entry)) = open_verified_file(path, expected_size)? else {
        return Ok(FileVerification::Damaged);
    };
    // Partition chunks into contiguous ~2 MiB batches so disk reads stay 100% sequential
    // while BLAKE3 hashing runs across all worker cores in memory.
    let mut batches: Vec<(usize, usize, usize)> = Vec::new();
    let mut start = 0usize;
    while start < expected.chunks.len() {
        let mut end = start;
        let mut bytes = 0usize;
        while end < expected.chunks.len() {
            let csize = usize::try_from(expected.chunks[end].size).unwrap_or(usize::MAX);
            if end > start && bytes.saturating_add(csize) > GIANT_BATCH_TARGET_BYTES {
                break;
            }
            bytes = bytes.saturating_add(csize);
            end += 1;
            if bytes >= GIANT_BATCH_TARGET_BYTES {
                break;
            }
        }
        batches.push((start, end, bytes));
        start = end;
    }

    let earliest_mismatch = AtomicUsize::new(usize::MAX);
    let stop = AtomicBool::new(false);
    let pool_depth = workers * 2;
    let (job_tx, job_rx) = mpsc::sync_channel::<(usize, usize, Vec<u8>)>(pool_depth);
    let job_rx = Mutex::new(job_rx);
    let (recycle_tx, recycle_rx) = mpsc::sync_channel::<Vec<u8>>(pool_depth);
    for _ in 0..pool_depth {
        let _ = recycle_tx.send(Vec::with_capacity(GIANT_BATCH_TARGET_BYTES));
    }
    let (prog_tx, prog_rx) = mpsc::channel::<u64>();

    let read_outcome: Result<bool, LauncherError> = thread::scope(|scope| {
        for _ in 0..workers {
            let job_rx = &job_rx;
            let recycle_tx = recycle_tx.clone();
            let prog_tx = prog_tx.clone();
            let earliest_mismatch = &earliest_mismatch;
            let stop = &stop;
            let chunks = &expected.chunks;
            scope.spawn(move || {
                loop {
                    let job = {
                        let Ok(rx) = job_rx.lock() else { break };
                        rx.recv().ok()
                    };
                    let Some((start_idx, end_idx, buf)) = job else {
                        break;
                    };
                    if stop.load(Ordering::Acquire) || cancellation.is_cancelled() {
                        let _ = recycle_tx.send(buf);
                        continue;
                    }
                    let mut off = 0usize;
                    let mut batch_done = 0u64;
                    for (idx, chunk) in chunks[start_idx..end_idx].iter().enumerate() {
                        let len = chunk.size as usize;
                        let digest = blake3::hash(&buf[off..off + len]);
                        off += len;
                        batch_done += chunk.size;
                        let actual = u64::from_le_bytes(
                            digest.as_bytes()[..8].try_into().expect("eight bytes"),
                        );
                        if actual != chunk.id {
                            earliest_mismatch.fetch_min(start_idx + idx, Ordering::AcqRel);
                            stop.store(true, Ordering::Release);
                            break;
                        }
                    }
                    if batch_done > 0 {
                        let _ = prog_tx.send(batch_done);
                    }
                    let _ = recycle_tx.send(buf);
                }
            });
        }
        drop(prog_tx);

        let mut short_read = false;
        for (start_idx, end_idx, batch_bytes) in batches {
            while let Ok(delta) = prog_rx.try_recv() {
                *completed = completed.saturating_add(delta).min(total);
                progress(OperationProgress {
                    stage: ProgressStage::Verify,
                    completed: *completed,
                    total: Some(total),
                });
            }
            if cancellation.is_cancelled() {
                stop.store(true, Ordering::Release);
                drop(job_tx);
                return Err(LauncherError::of(FailureCode::Cancelled));
            }
            if stop.load(Ordering::Acquire) {
                break;
            }
            let mut buf = recycle_rx
                .recv()
                .unwrap_or_else(|_| Vec::with_capacity(batch_bytes));
            buf.resize(batch_bytes, 0);
            let mut filled = 0usize;
            while filled < batch_bytes {
                let n = file.read(&mut buf[filled..]).map_err(|source| {
                    LauncherError::of(FailureCode::Filesystem)
                        .caused_by(source)
                        .note(format!("reading managed file {}", path.display()))
                })?;
                if n == 0 {
                    short_read = true;
                    break;
                }
                filled += n;
            }
            if short_read {
                stop.store(true, Ordering::Release);
                break;
            }
            if job_tx.send((start_idx, end_idx, buf)).is_err() {
                break;
            }
        }
        drop(job_tx);
        while let Ok(delta) = prog_rx.recv() {
            *completed = completed.saturating_add(delta).min(total);
            progress(OperationProgress {
                stage: ProgressStage::Verify,
                completed: *completed,
                total: Some(total),
            });
        }
        Ok(short_read)
    });

    if cancellation.is_cancelled() {
        return Err(LauncherError::of(FailureCode::Cancelled));
    }
    let short_read = read_outcome?;
    if short_read {
        return Ok(FileVerification::Damaged);
    }
    let mismatch = earliest_mismatch.load(Ordering::Acquire);
    if mismatch != usize::MAX {
        return Ok(FileVerification::ChunkMismatch(mismatch));
    }
    let mut trailing = [0];
    if file.read(&mut trailing).map_err(|source| {
        LauncherError::of(FailureCode::Filesystem)
            .caused_by(source)
            .note(format!("reading tail of managed file {}", path.display()))
    })? != 0
    {
        return Ok(FileVerification::Damaged);
    }
    finish_verified_file(path, &file, entry)
}

fn inventory(
    root: &Path,
    directory: &Path,
    files: &mut BTreeMap<String, PathBuf>,
) -> Result<(), LauncherError> {
    for entry in fs::read_dir(directory).map_err(|source| {
        LauncherError::of(FailureCode::Filesystem)
            .caused_by(source)
            .note(format!("listing directory {}", directory.display()))
    })? {
        let entry = entry.map_err(|source| {
            LauncherError::of(FailureCode::Filesystem)
                .caused_by(source)
                .note(format!(
                    "reading directory entry in {}",
                    directory.display()
                ))
        })?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).map_err(|source| {
            LauncherError::of(FailureCode::Filesystem)
                .caused_by(source)
                .note(format!("inspecting managed path {}", path.display()))
        })?;
        if metadata.file_type().is_symlink() {
            return Err(LauncherError::of(FailureCode::UnsafePath));
        }
        let relative = path
            .strip_prefix(root)
            .expect("directory entry is under root")
            .to_string_lossy()
            .replace('\\', "/");
        if relative == STATE_FILE || is_excluded(&relative) {
            continue;
        }
        if metadata.is_dir() {
            inventory(root, &path, files)?;
        } else if metadata.is_file() && files.insert(relative.to_ascii_lowercase(), path).is_some()
        {
            return Err(LauncherError::of(FailureCode::UnsafePath));
        }
    }
    Ok(())
}

fn is_excluded(relative: &str) -> bool {
    super::model::EXCLUDED_PATHS.iter().any(|excluded| {
        relative.eq_ignore_ascii_case(excluded)
            || relative.get(..excluded.len() + 1).is_some_and(|prefix| {
                prefix[..excluded.len()].eq_ignore_ascii_case(excluded) && prefix.ends_with('/')
            })
    })
}

fn is_empty(root: &Path) -> Result<bool, LauncherError> {
    Ok(fs::read_dir(root)
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))?
        .next()
        .is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffered_hash_consumes_only_the_requested_chunk() {
        let mut reader = BufReader::with_capacity(4, &b"abcde123"[..]);
        let token = CancellationToken::new();
        assert_eq!(
            hash_buffered_chunk(&mut reader, 5, &token).unwrap(),
            Some(blake3::hash(b"abcde"))
        );
        assert_eq!(
            hash_buffered_chunk(&mut reader, 3, &token).unwrap(),
            Some(blake3::hash(b"123"))
        );
        assert_eq!(hash_buffered_chunk(&mut reader, 1, &token).unwrap(), None);
        token.cancel();
        assert_eq!(
            hash_buffered_chunk(&mut reader, 1, &token),
            Err(LauncherError::of(FailureCode::Cancelled))
        );
    }
    use crate::updater::{Chunk, ManagedFile};
    use std::fs::File;
    use tempfile::TempDir;

    fn target(content: &[u8]) -> TrustedTarget {
        let digest = blake3::hash(content);
        TrustedTarget {
            channel: crate::channel::TftChannel::Pbe,
            version_set: "pbe-global".to_owned(),
            release_id: 1,
            release_version: "test".to_string(),
            manifest_sha256: "1".repeat(64),
            rman_version: [2, 1],
            locale: "en_US".to_string(),
            components: Vec::new(),
            files: vec![ManagedFile::new(
                "TFT/content.bin",
                vec![Chunk {
                    id: u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap()),
                    size: content.len() as u64,
                }],
            )],
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn promotion_reuses_stamps_but_rehashes_a_changed_file() {
        let temporary = TempDir::new().unwrap();
        let staging = temporary.path().join("staging");
        let root = temporary.path().join("managed");
        let cache = temporary.path().join("verification.sqlite3");
        let token = CancellationToken::new();
        let mut target = target(b"abc");
        let digest = blake3::hash(b"def");
        target.files[0].chunks.push(Chunk {
            id: u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap()),
            size: 3,
        });
        fs::create_dir_all(staging.join("TFT")).unwrap();
        fs::write(staging.join("TFT/content.bin"), b"abcdef").unwrap();
        let (_, proof) =
            inspect_staging(&staging, &target, &token, &mut |_| {}, &mut |_, _| {}).unwrap();
        let proof = proof.unwrap();
        let supports_stamps = !proof.files.is_empty();
        fs::rename(staging, &root).unwrap();

        let inspect = |mode, events: &mut Vec<_>| {
            inspect_tree_cached(
                &root,
                &cache,
                &target,
                &"2".repeat(32),
                mode,
                &token,
                &mut |event| events.push(event.completed),
            )
            .unwrap()
            .classification
        };
        let mut events = Vec::new();
        assert_eq!(
            inspect(VerificationMode::Promoted(&proof), &mut events),
            InstallationHealth::Current
        );
        assert_eq!(events, if supports_stamps { vec![6] } else { vec![3, 6] });
        events.clear();
        assert_eq!(
            inspect(VerificationMode::Deep, &mut events),
            InstallationHealth::Current
        );
        assert_eq!(events, [3, 6]);

        // A byte-identical replacement is rehashed because it has a different inode.
        let content = root.join("TFT/content.bin");
        let replacement = root.join("TFT/replacement.tmp");
        fs::write(&replacement, b"abcdef").unwrap();
        fs::rename(&replacement, &content).unwrap();
        events.clear();
        assert_eq!(
            inspect(VerificationMode::Promoted(&proof), &mut events),
            InstallationHealth::Current
        );
        assert_eq!(events, [3, 6]);
        fs::write(content, b"abcxyz").unwrap();
        assert_eq!(
            inspect(VerificationMode::Promoted(&proof), &mut Vec::new()),
            InstallationHealth::Damaged
        );
    }

    #[test]
    fn unchanged_quick_inspection_does_not_rewrite_cache_but_misses_and_deep_do() {
        let temporary = TempDir::new().unwrap();
        let root = temporary.path().join("managed");
        let verification_cache = temporary.path().join("verification.sqlite3");
        let generation = "2".repeat(32);
        let content = b"owned content";
        let target = target(content);
        fs::create_dir_all(root.join("TFT")).unwrap();
        fs::write(root.join("TFT/content.bin"), content).unwrap();
        let inspect = |mode| {
            inspect_tree_cached(
                &root,
                &verification_cache,
                &target,
                &generation,
                mode,
                &CancellationToken::new(),
                &mut |_| {},
            )
            .unwrap()
            .classification
        };
        assert_eq!(inspect(VerificationMode::Deep), InstallationHealth::Current);
        let audit = rusqlite::Connection::open(&verification_cache).unwrap();
        audit
            .execute_batch(
                "CREATE TABLE writes (action TEXT);
                 CREATE TRIGGER cache_insert AFTER INSERT ON verified_files
                 BEGIN INSERT INTO writes VALUES ('insert'); END;
                 CREATE TRIGGER cache_delete AFTER DELETE ON verified_files
                 BEGIN INSERT INTO writes VALUES ('delete'); END;",
            )
            .unwrap();
        let writes = || {
            audit
                .query_row("SELECT COUNT(*) FROM writes", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap()
        };

        assert_eq!(
            inspect(VerificationMode::Quick),
            InstallationHealth::Current
        );
        assert_eq!(writes(), 0);
        assert_eq!(inspect(VerificationMode::Deep), InstallationHealth::Current);
        assert_eq!(writes(), 2);

        audit
            .execute("UPDATE verified_files SET stamp = X'00'", [])
            .unwrap();
        assert_eq!(
            inspect(VerificationMode::Quick),
            InstallationHealth::Current
        );
        assert_eq!(writes(), 4);
        assert_eq!(
            inspect(VerificationMode::Quick),
            InstallationHealth::Current
        );
        assert_eq!(writes(), 4);

        audit.execute("DELETE FROM verified_files", []).unwrap();
        assert_eq!(
            inspect(VerificationMode::Quick),
            InstallationHealth::Current
        );
        assert_eq!(writes(), 6);

        fs::write(root.join("TFT/content.bin"), b"damaged").unwrap();
        assert_eq!(
            inspect(VerificationMode::Quick),
            InstallationHealth::Damaged
        );
        assert_eq!(writes(), 7);
    }

    #[test]
    fn quick_mode_uses_cache_while_deep_mode_ignores_it() {
        let temporary = TempDir::new().unwrap();
        let root = temporary.path().join("managed");
        let verification_cache = temporary.path().join("verification.sqlite3");
        let generation = "2".repeat(32);
        let content = b"owned content";
        let target = target(content);
        fs::create_dir_all(root.join("TFT")).unwrap();
        fs::write(root.join("TFT/content.bin"), content).unwrap();

        let deep = inspect_tree_cached(
            &root,
            &verification_cache,
            &target,
            &generation,
            VerificationMode::Deep,
            &CancellationToken::new(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(deep.classification, InstallationHealth::Current);

        fs::write(root.join("TFT/content.bin"), b"other content").unwrap();
        let file = File::open(root.join("TFT/content.bin")).unwrap();
        let metadata = file.metadata().unwrap();
        let poisoned = BTreeMap::from([(
            "TFT/content.bin".to_string(),
            CacheEntry {
                size: metadata.len(),
                stamp: metadata_stamp(&file, &metadata).unwrap(),
            },
        )]);
        VerificationCache::open(&verification_cache)
            .unwrap()
            .replace(&generation, &target.manifest_sha256, &poisoned)
            .unwrap();

        let quick = inspect_tree_cached(
            &root,
            &verification_cache,
            &target,
            &generation,
            VerificationMode::Quick,
            &CancellationToken::new(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(quick.classification, InstallationHealth::Current);

        let deep = inspect_tree_cached(
            &root,
            &verification_cache,
            &target,
            &generation,
            VerificationMode::Deep,
            &CancellationToken::new(),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(deep.classification, InstallationHealth::Damaged);
        assert_eq!(deep.damaged, ["TFT/content.bin"]);
        assert!(
            VerificationCache::open(&verification_cache)
                .unwrap()
                .load(&generation, &target.manifest_sha256)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn quick_inspection_reports_inspect_on_cache_hit_and_verify_when_hashing_disk() {
        let temporary = TempDir::new().unwrap();
        let root = temporary.path().join("managed");
        let verification_cache = temporary.path().join("verification.sqlite3");
        let generation = "3".repeat(32);
        let first = b"first file";
        let second = b"second file";
        let first_digest = blake3::hash(first);
        let second_digest = blake3::hash(second);
        let target = TrustedTarget {
            channel: crate::channel::TftChannel::Pbe,
            version_set: "pbe-global".to_string(),
            release_id: 1,
            release_version: "rls-test".to_string(),
            manifest_sha256: "b".repeat(64),
            rman_version: [2, 1],
            locale: "en_US".to_string(),
            components: Vec::new(),
            files: vec![
                ManagedFile::new(
                    "TFT/a.bin",
                    vec![Chunk {
                        id: u64::from_le_bytes(first_digest.as_bytes()[..8].try_into().unwrap()),
                        size: first.len() as u64,
                    }],
                ),
                ManagedFile::new(
                    "TFT/b.bin",
                    vec![Chunk {
                        id: u64::from_le_bytes(second_digest.as_bytes()[..8].try_into().unwrap()),
                        size: second.len() as u64,
                    }],
                ),
            ],
        };
        fs::create_dir_all(root.join("TFT")).unwrap();
        fs::write(root.join("TFT/a.bin"), first).unwrap();
        fs::write(root.join("TFT/b.bin"), second).unwrap();

        let mut cold_stages = Vec::new();
        let cold = inspect_tree_cached(
            &root,
            &verification_cache,
            &target,
            &generation,
            VerificationMode::Quick,
            &CancellationToken::new(),
            &mut |event| cold_stages.push(event.stage),
        )
        .unwrap();
        assert_eq!(cold.classification, InstallationHealth::Current);
        assert_eq!(cold_stages, [ProgressStage::Verify, ProgressStage::Verify]);

        let mut warm_stages = Vec::new();
        let warm = inspect_tree_cached(
            &root,
            &verification_cache,
            &target,
            &generation,
            VerificationMode::Quick,
            &CancellationToken::new(),
            &mut |event| warm_stages.push(event.stage),
        )
        .unwrap();
        assert_eq!(warm.classification, InstallationHealth::Current);
        assert_eq!(
            warm_stages,
            [ProgressStage::Inspect, ProgressStage::Inspect]
        );

        // Invalidate only the first file's stamp; once hashing starts, the rest
        // of the pass stays in Verify so the UI does not flicker back.
        let conn = rusqlite::Connection::open(&verification_cache).unwrap();
        conn.execute(
            "UPDATE verified_files SET stamp = X'00' WHERE path = 'TFT/a.bin'",
            [],
        )
        .unwrap();
        drop(conn);

        let mut partial_stages = Vec::new();
        let partial = inspect_tree_cached(
            &root,
            &verification_cache,
            &target,
            &generation,
            VerificationMode::Quick,
            &CancellationToken::new(),
            &mut |event| partial_stages.push(event.stage),
        )
        .unwrap();
        assert_eq!(partial.classification, InstallationHealth::Current);
        assert_eq!(
            partial_stages,
            [ProgressStage::Verify, ProgressStage::Verify]
        );
    }
}
