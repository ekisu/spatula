//! Plan bundle ranges, index compressed bytes and manage the transient work set.

use super::files::reject_symlink;
use super::{ChunkExemptions, DownloadRange, LocalChunk};
use crate::error::{FailureCode, LauncherError};
use crate::updater::model::TrustedTarget;
use crate::updater::parsing::{AuthenticatedManifest, RmanChunk};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

const RANGE_MERGE_GAP: u64 = 1024 * 1024;
pub(super) fn download_ranges(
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

pub(super) fn retained_range_bytes(
    cache: &Path,
    range: &DownloadRange,
) -> Result<u64, LauncherError> {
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

pub(super) struct RangeStore {
    memory: Mutex<HashMap<PathBuf, Arc<[u8]>>>,
    reserved: AtomicU64,
    budget: u64,
}

impl RangeStore {
    pub(super) fn new() -> Self {
        Self {
            memory: Mutex::new(HashMap::new()),
            reserved: AtomicU64::new(0),
            budget: memory_range_budget(),
        }
    }

    pub(super) fn contains(&self, path: &Path) -> bool {
        self.memory.lock().unwrap().contains_key(path)
    }

    pub(super) fn get(&self, path: &Path) -> Option<Arc<[u8]>> {
        self.memory.lock().unwrap().get(path).cloned()
    }

    pub(super) fn try_reserve(&self, bytes: u64) -> bool {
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

    pub(super) fn release(&self, bytes: u64) {
        self.reserved.fetch_sub(bytes, Ordering::AcqRel);
    }

    pub(super) fn insert(&self, path: PathBuf, data: Arc<[u8]>) {
        let mut guard = self.memory.lock().unwrap();
        if let Some(previous) = guard.insert(path, data) {
            self.release(previous.len() as u64);
        }
    }

    pub(super) fn evict(&self, path: &Path) {
        if let Some(removed) = self.memory.lock().unwrap().remove(path) {
            self.release(removed.len() as u64);
        }
    }

    pub(super) fn retain_ranges(&self, cache: &Path, ranges: &[DownloadRange]) {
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

    pub(super) fn clear(&self) {
        let mut guard = self.memory.lock().unwrap();
        guard.clear();
        self.reserved.store(0, Ordering::Release);
    }

    pub(super) fn spill_to_disk(&self) {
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

#[derive(Debug)]
pub(super) struct RangeEntry {
    pub(super) start: u64,
    end: u64,
    pub(super) path: PathBuf,
    pub(super) bytes: OnceLock<Option<Arc<[u8]>>>,
}

#[derive(Default)]
pub(super) struct RangeIndex {
    entries: Vec<RangeEntry>,
    by_bundle: HashMap<u64, Vec<(u64, usize)>>,
}

impl RangeIndex {
    #[cfg(test)]
    pub(super) fn new(ranges: &[DownloadRange], cache: &Path, store: Option<&RangeStore>) -> Self {
        let index = Self::pending(ranges, cache);
        for (id, entry) in index.entries.iter().enumerate() {
            let bytes = store.and_then(|s| s.get(&entry.path));
            index.mark_ready(id, bytes);
        }
        index
    }

    pub(super) fn pending(ranges: &[DownloadRange], cache: &Path) -> Self {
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

    pub(super) fn entry(&self, id: usize) -> &RangeEntry {
        &self.entries[id]
    }

    pub(super) fn mark_ready(&self, id: usize, bytes: Option<Arc<[u8]>>) {
        let _ = self.entries[id].bytes.set(bytes);
    }

    pub(super) fn lookup_id(&self, chunk: &RmanChunk) -> Result<Option<usize>, LauncherError> {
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

    pub(super) fn lookup(&self, chunk: &RmanChunk) -> Result<Option<&RangeEntry>, LauncherError> {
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

pub(super) fn purge_work_set(cache: &Path, ranges: &[DownloadRange]) -> Result<(), LauncherError> {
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

pub(super) fn clear_work_set(cache: &Path) -> Result<(), LauncherError> {
    for (_, path) in work_set_entries(cache)? {
        fs::remove_file(path).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    }
    Ok(())
}
