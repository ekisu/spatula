//! Reconstruct staged files from verified local chunks, clone hints and compressed ranges.

use super::files::{preallocate_sequential, staging_io, try_clone_staging_file};
use super::local::open_local_file;
use super::ranges::{RangeIndex, RangeStore};
use super::{
    ChunkExemptions, CloneSource, LOCAL_INPUT_BUFFER, LocalChunk, MATERIALIZE_WRITE_BUFFER,
    ZERO_BLOCK,
};
use crate::error::{FailureCode, LauncherError};
use crate::operation::CancellationToken;
use crate::updater::health;
use crate::updater::model::{Chunk, ManagedFile};
use crate::updater::parsing::{AuthenticatedManifest, ChunkDecoder};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::thread;

/// Unique per-file temp name: appending to the full file name (not
/// `with_extension`) keeps `a.pak` and `a.ucas` temp files distinct, so the
/// staging temp path can never alias a sibling file.
pub(super) fn materialize_temporary(destination: &Path) -> PathBuf {
    let mut name = destination.as_os_str().to_os_string();
    name.push(".spatula-part");
    destination.with_file_name(name)
}

pub(super) struct MaterializationSources<'a> {
    pub(super) manifest: &'a AuthenticatedManifest,
    pub(super) ranges: &'a RangeIndex,
    pub(super) local_chunks: &'a BTreeMap<u64, LocalChunk>,
    pub(super) clone_sources: &'a BTreeMap<String, CloneSource>,
    pub(super) exempt: &'a ChunkExemptions,
}

pub(super) struct ClonedDraft<'a> {
    pub(super) retained: &'a [bool],
    // None means retained bytes get their first hash at the uncached staging gate.
    pub(super) input: Option<BufReader<File>>,
    pub(super) offset: Option<u64>,
}

impl ClonedDraft<'_> {
    fn can_retain(
        &mut self,
        index: usize,
        offset: u64,
        chunk: &Chunk,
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

pub(super) struct MaterializeContext {
    decoder: ChunkDecoder,
    local_inputs: HashMap<PathBuf, LocalInput>,
    clock: u64,
}

impl MaterializeContext {
    pub(super) fn new() -> Result<Self, LauncherError> {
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

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Materialized {
    Ready,
    UncheckedClone,
    NeedsVerifiedSources,
}

pub(super) fn materialize_worker_count() -> usize {
    thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .clamp(1, MAX_MATERIALIZE_WORKERS)
}

#[cfg(test)]
pub(super) fn materialize(
    file: &ManagedFile,
    sources: &MaterializationSources<'_>,
    ctx: &mut MaterializeContext,
    staging: &Path,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(u64),
) -> Result<Materialized, LauncherError> {
    materialize_with_store(file, sources, None, ctx, staging, cancellation, progress)
}

pub(super) fn materialize_with_store(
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
            preallocate_sequential(&output, file.size())?;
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

pub(super) fn materialize_chunk_to_sink<W: Write>(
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
            cancellation.check()?;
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
pub(super) fn write_materialized_chunks(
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
        cancellation.check()?;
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
        cancellation.check()?;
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
        cancellation.check()?;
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
