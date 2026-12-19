//! Schedule downloads and staging jobs, including bounded windows for large files.

use super::download::obtain_range;
use super::files::{copy_excluded, copy_regular, preallocate_sequential, staging_io};
use super::materialize::{
    MaterializationSources, MaterializeContext, Materialized, materialize_chunk_to_sink,
    materialize_temporary, materialize_with_store, materialize_worker_count,
};
use super::ranges::{RangeIndex, RangeStore, retained_range_bytes};
use super::{
    ChunkExemptions, ContentSource, DownloadRange, LocalChunk, MATERIALIZE_WRITE_BUFFER,
    PipelineMsg, PreparedPlan,
};
use crate::config::LauncherPaths;
use crate::error::{FailureCode, LauncherError};
use crate::operation::{CancellationToken, OperationProgress, ProgressStage};
use crate::updater::model::{Chunk, ManagedFile};
use crate::updater::parsing::AuthenticatedManifest;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

const GIANT_MATERIALIZE_BYTES: u64 = 16 * 1024 * 1024;
const GIANT_MATERIALIZE_CHUNKS: usize = 128;
const MATERIALIZE_BATCH_TARGET_BYTES: u64 = 4 * 1024 * 1024;
const PROGRESS_COALESCE_BYTES: u64 = 64 * 1024;
pub(super) enum MaterializePass<'a> {
    Ready(Vec<&'a str>),
    NeedsVerifiedSources,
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
pub(super) fn stage_pipeline<'a>(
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
        cancellation.check()?;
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
        cancellation.check()?;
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
            if let Err(error) = preallocate_sequential(&output, file.size()) {
                drop(output);
                let _ = fs::remove_file(&temporary);
                return Err(error);
            }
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
                        cancellation.check()?;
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
                                    cancellation.check()?;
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
