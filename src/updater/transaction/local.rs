//! Select verified local chunk sources, including legacy manifest layouts.

use super::{ChunkExemptions, ClonePlanning, ContentSource, LOCAL_INPUT_BUFFER, LocalChunk};
use crate::error::{FailureCode, LauncherError};
use crate::operation::CancellationToken;
use crate::updater::health;
use crate::updater::model::{Chunk, TrustedTarget};
use crate::updater::parsing::{AuthenticatedManifest, PinnedRmanKey, parse_rman};
use crate::updater::state::InstallState;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

#[allow(clippy::too_many_arguments)]
pub(super) fn reusable_local_chunks(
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
        cancellation.check()?;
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
        cancellation.check()?;
        let path = root.join(record.path());

        if let Some(sizes) = record.chunk_sizes() {
            if defer_local {
                let mut file_info: Option<Option<(u64, Arc<[u8]>)>> = None;
                let mut offset = 0u64;
                for (id, &size) in record.chunk_ids().zip(sizes) {
                    cancellation.check()?;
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
                cancellation.check()?;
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
                cancellation.check()?;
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

pub(super) fn load_installed_manifest(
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
    cancellation.check()?;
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
    cancellation.check()?;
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

pub(super) fn open_local_file(path: &Path) -> Result<Option<File>, LauncherError> {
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
