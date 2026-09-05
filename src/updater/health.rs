use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::channel::ReleaseTrack;
use crate::error::{FailureCode, LauncherError};
use crate::operation::{CancellationToken, OperationProgress, ProgressStage};

use super::model::{HealthReport, InstallationHealth, ManagedFile, STATE_FILE, TrustedTarget};
use super::state::InstallState;
use super::verification_cache::{CacheEntry, VerificationCache, metadata_stamp};

#[derive(Clone, Copy)]
pub(crate) enum VerificationMode {
    Quick,
    Deep,
}

type CacheSession<'a> = (
    &'a BTreeMap<String, CacheEntry>,
    &'a mut BTreeMap<String, CacheEntry>,
);

const HASH_BUFFER: usize = 64 * 1024;

pub(crate) fn hash_chunk(
    reader: &mut impl Read,
    len: u64,
    cancellation: &CancellationToken,
) -> Result<Option<blake3::Hash>, LauncherError> {
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0u8; HASH_BUFFER];
    let mut remaining = len;
    while remaining > 0 {
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        let want = remaining.min(HASH_BUFFER as u64) as usize;
        let mut filled = 0;
        while filled < want {
            let n = reader
                .read(&mut buffer[filled..want])
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            if n == 0 {
                return Ok(None);
            }
            filled += n;
        }
        hasher.update(&buffer[..want]);
        remaining -= want as u64;
    }
    Ok(Some(hasher.finalize()))
}

pub(crate) fn inspect(
    root: &Path,
    verification_cache: &Path,
    target: &TrustedTarget,
    mode: VerificationMode,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(OperationProgress),
) -> Result<HealthReport, LauncherError> {
    if cancellation.is_cancelled() {
        return Err(LauncherError::of(FailureCode::Cancelled));
    }
    if super::transaction::has_journal(root)? {
        let target_track =
            ReleaseTrack::from_state(target.channel.slug(), Some(&target.version_set))
                .expect("trusted target has a validated release track");
        if super::transaction::journal_release_track(root)
            .is_ok_and(|track| track.is_some_and(|track| track != target_track))
        {
            return Ok(HealthReport::classified(InstallationHealth::Foreign));
        }
        if root.join(STATE_FILE).is_file()
            && InstallState::load(root).is_ok_and(|state| !state.matches_track(target_track))
        {
            return Ok(HealthReport::classified(InstallationHealth::Foreign));
        }
        return Ok(HealthReport::classified(InstallationHealth::Interrupted));
    }
    if !root.exists() {
        return Ok(HealthReport::classified(InstallationHealth::Absent));
    }
    if !root.is_dir() {
        return Ok(HealthReport::classified(InstallationHealth::Foreign));
    }
    if is_empty(root)? {
        return Ok(HealthReport::classified(InstallationHealth::Absent));
    }
    if !root.join(STATE_FILE).is_file() {
        return Ok(HealthReport::classified(InstallationHealth::Foreign));
    }

    let state = match InstallState::load(root) {
        Ok(state) => state,
        Err(failure) if failure.classification() == FailureCode::UntrustedRelease => {
            return Ok(HealthReport::classified(InstallationHealth::Foreign));
        }
        Err(error) => return Err(error),
    };
    let target_track = ReleaseTrack::from_state(target.channel.slug(), Some(&target.version_set))
        .expect("trusted target has a validated release track");
    if !state.matches_track(target_track) {
        return Ok(HealthReport::classified(InstallationHealth::Foreign));
    }
    if !state.matches_identity(target) {
        return Ok(HealthReport::classified(InstallationHealth::Outdated));
    }
    if !state.matches_selection(target) {
        let mut report = HealthReport::classified(InstallationHealth::Damaged);
        report.damaged.push(STATE_FILE.to_string());
        return Ok(report);
    }

    inspect_tree_cached(
        root,
        verification_cache,
        target,
        state.generation(),
        mode,
        cancellation,
        progress,
    )
}

pub(crate) fn inspect_tree(
    root: &Path,
    target: &TrustedTarget,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(OperationProgress),
) -> Result<HealthReport, LauncherError> {
    inspect_tree_inner(root, target, None, cancellation, progress)
}

pub(crate) fn inspect_tree_cached(
    root: &Path,
    verification_cache: &Path,
    target: &TrustedTarget,
    generation: &str,
    mode: VerificationMode,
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
    let cached = if matches!(mode, VerificationMode::Quick) {
        cache
            .as_ref()
            .and_then(|cache| cache.load(generation, &target.manifest_sha256).ok())
    } else {
        None
    }
    .unwrap_or_default();
    let mut verified = BTreeMap::new();
    let report = inspect_tree_inner(
        root,
        target,
        Some((&cached, &mut verified)),
        cancellation,
        progress,
    )?;
    if let Some(cache) = cache.as_mut() {
        let result = if report.classification == InstallationHealth::Current {
            if matches!(mode, VerificationMode::Quick) && cached == verified {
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

fn inspect_tree_inner(
    root: &Path,
    target: &TrustedTarget,
    mut cache: Option<CacheSession<'_>>,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(OperationProgress),
) -> Result<HealthReport, LauncherError> {
    let mut actual = BTreeMap::new();
    inventory(root, root, &mut actual)?;
    let expected = target
        .files
        .iter()
        .map(|file| (file.path.to_ascii_lowercase(), file))
        .collect::<BTreeMap<_, _>>();
    let mut report = HealthReport::classified(InstallationHealth::Current);
    let mut completed = 0;
    let total = target.total_bytes();

    for (key, file) in &expected {
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        match actual.get(key) {
            None => report.missing.push(file.path.clone()),
            Some(path) => {
                let cached = cache
                    .as_ref()
                    .and_then(|(cached, _)| cached.get(&file.path));
                let verified = verify_file(
                    path,
                    file,
                    cached,
                    cancellation,
                    &mut completed,
                    total,
                    progress,
                )?;
                if let Some(entry) = verified {
                    if let Some((_, entries)) = cache.as_mut() {
                        entries.insert(file.path.clone(), entry);
                    }
                } else {
                    report.damaged.push(file.path.clone());
                }
            }
        }
    }

    let expected_keys = expected.keys().collect::<BTreeSet<_>>();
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

fn verify_file(
    path: &Path,
    expected: &ManagedFile,
    cached: Option<&CacheEntry>,
    cancellation: &CancellationToken,
    completed: &mut u64,
    total: u64,
    progress: &mut dyn FnMut(OperationProgress),
) -> Result<Option<CacheEntry>, LauncherError> {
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
    let mut file = File::open(path).map_err(|source| {
        LauncherError::of(FailureCode::Filesystem)
            .caused_by(source)
            .note(format!("opening managed file {}", path.display()))
    })?;
    let before = file.metadata().map_err(|source| {
        LauncherError::of(FailureCode::Filesystem)
            .caused_by(source)
            .note(format!("reading metadata of {}", path.display()))
    })?;
    if !before.is_file() || before.file_type().is_symlink() || before.len() != expected.size() {
        return Ok(None);
    }
    let stamp = metadata_stamp(&file, &before)?;
    let entry = CacheEntry {
        size: before.len(),
        stamp,
    };
    if cached == Some(&entry) {
        *completed += expected.size();
        progress(OperationProgress {
            stage: ProgressStage::Inspect,
            completed: *completed,
            total: Some(total),
        });
        return Ok(Some(entry));
    }

    for chunk in &expected.chunks {
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        let digest = match hash_chunk(&mut file, chunk.size, cancellation)? {
            Some(digest) => digest,
            None => return Ok(None),
        };
        let actual = u64::from_le_bytes(digest.as_bytes()[..8].try_into().expect("eight bytes"));
        *completed += chunk.size;
        progress(OperationProgress {
            stage: ProgressStage::Inspect,
            completed: *completed,
            total: Some(total),
        });
        if actual != chunk.id {
            return Ok(None);
        }
    }
    let mut trailing = [0];
    if file.read(&mut trailing).map_err(|source| {
        LauncherError::of(FailureCode::Filesystem)
            .caused_by(source)
            .note(format!("reading tail of managed file {}", path.display()))
    })? != 0
    {
        return Ok(None);
    }
    let after = file.metadata().map_err(|source| {
        LauncherError::of(FailureCode::Filesystem)
            .caused_by(source)
            .note(format!("re-reading metadata of {}", path.display()))
    })?;
    if metadata_stamp(&file, &after)? != entry.stamp || after.len() != entry.size {
        return Ok(None);
    }
    Ok(Some(entry))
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
    use crate::updater::{Chunk, ManagedFile};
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
}
