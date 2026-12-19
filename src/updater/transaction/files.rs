//! Filesystem primitives for cloning, copying, durable replacement and tree cleanup.

use crate::error::{FailureCode, LauncherError};
use crate::operation::CancellationToken;
use crate::updater::model::EXCLUDED_PATHS;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

pub(super) fn staging_io(error: io::Error) -> LauncherError {
    LauncherError::of(FailureCode::Filesystem).caused_by(error)
}

/// Preallocate a sequential output file before writing its chunks so a
/// mechanical disk can allocate contiguous extents instead of growing the file
/// incrementally. Best effort on filesystems without `fallocate`; only real
/// space exhaustion is surfaced.
#[cfg(target_os = "linux")]
pub(super) fn preallocate_sequential(file: &File, size: u64) -> Result<(), LauncherError> {
    use std::os::fd::AsRawFd;

    const MIN_PREALLOCATE_BYTES: u64 = 1024 * 1024;
    if size < MIN_PREALLOCATE_BYTES {
        return Ok(());
    }
    let Ok(size) = libc::off_t::try_from(size) else {
        return Ok(());
    };
    // SAFETY: `file` owns an open writable descriptor; fallocate only reserves
    // blocks for that descriptor and does not change the file offset.
    if unsafe { libc::fallocate(file.as_raw_fd(), 0, 0, size) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ENOSPC) | Some(libc::EDQUOT) => {
            Err(LauncherError::of(FailureCode::InsufficientSpace).caused_by(error))
        }
        _ => {
            log::debug!("fallocate preallocation unavailable: os_error={error}");
            Ok(())
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn preallocate_sequential(_file: &File, _size: u64) -> Result<(), LauncherError> {
    Ok(())
}

/// Resolve the mount source for `canonical_path` from `/proc/self/mountinfo`.
/// Chooses the longest mountpoint prefix (component-aware) and unescapes the
/// kernel's octal path escapes.
#[cfg(target_os = "linux")]
pub(super) fn parse_mountinfo_source(mountinfo: &str, canonical_path: &Path) -> Option<PathBuf> {
    let mut best: Option<(usize, PathBuf)> = None;
    for line in mountinfo.lines() {
        let fields = line.split_ascii_whitespace().collect::<Vec<_>>();
        if fields.len() < 10 {
            continue;
        }
        let Some(offset) = fields.iter().skip(6).position(|field| *field == "-") else {
            continue;
        };
        let separator = offset + 6;
        if fields.len() <= separator + 2 {
            continue;
        }
        let mount_point = unescape_mountinfo_field(fields[4]);
        if !canonical_path.starts_with(&mount_point) {
            continue;
        }
        let source = unescape_mountinfo_field(fields[separator + 2]);
        let length = mount_point.as_os_str().len();
        if best
            .as_ref()
            .is_none_or(|(best_len, _)| length >= *best_len)
        {
            best = Some((length, source));
        }
    }
    best.map(|(_, source)| source)
}

#[cfg(target_os = "linux")]
fn unescape_mountinfo_field(value: &str) -> PathBuf {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 3 < bytes.len() {
            let digits = &bytes[index + 1..index + 4];
            if digits.iter().all(|digit| (b'0'..=b'7').contains(digit)) {
                out.push(
                    ((digits[0] - b'0') << 6) | ((digits[1] - b'0') << 3) | (digits[2] - b'0'),
                );
                index += 4;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    OsString::from_vec(out).into()
}

/// Check the Linux sysfs rotational bit for a block device or stacked device
/// such as DM/LUKS/LVM/mdraid. Partitions expose `queue/rotational` on their
/// parent disk; mapped devices expose their base devices under `slaves/`.
#[cfg(target_os = "linux")]
pub(super) fn is_rotational_sysfs(block_dir: &Path) -> bool {
    let mut visited = std::collections::HashSet::new();
    is_rotational_sysfs_inner(block_dir, &mut visited, 0)
}

#[cfg(target_os = "linux")]
fn is_rotational_sysfs_inner(
    block_dir: &Path,
    visited: &mut std::collections::HashSet<PathBuf>,
    depth: usize,
) -> bool {
    const MAX_DEPTH: usize = 16;
    if depth > MAX_DEPTH {
        return false;
    }
    let canonical = fs::canonicalize(block_dir).unwrap_or_else(|_| block_dir.to_path_buf());
    if !visited.insert(canonical.clone()) {
        return false;
    }
    let slaves = canonical.join("slaves");
    if let Ok(entries) = fs::read_dir(&slaves) {
        let mut any_slave = false;
        for entry in entries.flatten() {
            any_slave = true;
            if is_rotational_sysfs_inner(&entry.path(), visited, depth + 1) {
                return true;
            }
        }
        if any_slave {
            return false;
        }
    }
    if let Some(rotational) = rotational_flag(&canonical.join("queue/rotational")) {
        return rotational;
    }
    canonical
        .parent()
        .and_then(|parent| rotational_flag(&parent.join("queue/rotational")))
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn rotational_flag(path: &Path) -> Option<bool> {
    fs::read_to_string(path)
        .ok()
        .map(|value| value.trim() == "1")
}

#[cfg(target_os = "linux")]
fn device_major_minor(device: u64) -> (u64, u64) {
    let major = ((device & 0x0000_0000_000f_ff00) >> 8) | ((device & 0xffff_f000_0000_0000) >> 32);
    let minor = (device & 0xff) | ((device & 0x0000_0fff_fff0_0000) >> 12);
    (major, minor)
}

#[cfg(target_os = "linux")]
fn btrfs_multi_device_rotational(block_dir: &Path) -> Option<bool> {
    let canonical = fs::canonicalize(block_dir).ok()?;
    let filesystems = fs::read_dir("/sys/fs/btrfs").ok()?;
    for filesystem in filesystems.flatten() {
        let devices_dir = filesystem.path().join("devices");
        let Ok(devices) = fs::read_dir(&devices_dir) else {
            continue;
        };
        let device_paths = devices
            .flatten()
            .map(|entry| entry.path())
            .collect::<Vec<_>>();
        let belongs = device_paths
            .iter()
            .any(|device| fs::canonicalize(device).ok().as_deref() == Some(canonical.as_path()));
        if belongs {
            return Some(
                device_paths
                    .iter()
                    .any(|device| is_rotational_sysfs(device)),
            );
        }
    }
    None
}

/// Whether the filesystem containing `path` is backed by rotational storage.
/// Returns false on non-Linux platforms and whenever the device cannot be
/// resolved, so solid-state storage keeps the reflink fast path.
#[cfg(target_os = "linux")]
pub(super) fn is_rotational_storage(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;

    let canonical = match fs::canonicalize(path) {
        Ok(path) => path,
        Err(_) => return false,
    };
    let metadata = match fs::metadata(&canonical) {
        Ok(metadata) => metadata,
        Err(_) => return false,
    };
    let (mut major, mut minor) = device_major_minor(metadata.dev());
    let mut resolved_from_mountinfo = false;
    if major == 0 {
        // Btrfs (and overlay-style filesystems) report an anonymous st_dev that
        // has no /sys/dev/block entry; map the mountpoint back to its source.
        let mountinfo = match fs::read_to_string("/proc/self/mountinfo") {
            Ok(mountinfo) => mountinfo,
            Err(_) => return false,
        };
        let Some(source) = parse_mountinfo_source(&mountinfo, &canonical) else {
            return false;
        };
        let source_metadata = match fs::metadata(&source) {
            Ok(metadata) => metadata,
            Err(_) => return false,
        };
        let device = if source_metadata.rdev() != 0 {
            source_metadata.rdev()
        } else {
            source_metadata.dev()
        };
        let (source_major, source_minor) = device_major_minor(device);
        if source_major == 0 {
            return false;
        }
        major = source_major;
        minor = source_minor;
        resolved_from_mountinfo = true;
    }
    let block_dir = PathBuf::from(format!("/sys/dev/block/{major}:{minor}"));
    if !block_dir.exists() {
        return false;
    }
    if resolved_from_mountinfo && let Some(rotational) = btrfs_multi_device_rotational(&block_dir) {
        return rotational;
    }
    is_rotational_sysfs(&block_dir)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn is_rotational_storage(_path: &Path) -> bool {
    false
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn try_clone_staging_file(
    source: &Path,
    temporary: &Path,
) -> Result<Option<File>, LauncherError> {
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
pub(super) fn try_clone_staging_file(
    _source: &Path,
    _temporary: &Path,
) -> Result<Option<File>, LauncherError> {
    Ok(None)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn probe_reflink_support(parent: &Path, source: &Path) -> bool {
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
pub(super) fn probe_reflink_support(_parent: &Path, _source: &Path) -> bool {
    false
}

pub(super) fn copy_regular(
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

pub(super) fn copy_excluded(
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
    cancellation.check()?;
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

pub(super) const MAX_SYNC_WORKERS: usize = 32;

pub(super) fn sync_paths_parallel<F>(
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

pub(super) fn sync_tree(root: &Path) -> Result<(), LauncherError> {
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

pub(super) fn tree_bytes(root: &Path) -> Result<u64, LauncherError> {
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

pub(super) fn remove_tree(path: &Path) -> Result<(), LauncherError> {
    if fs::symlink_metadata(path)
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))?
        .file_type()
        .is_symlink()
    {
        return Err(LauncherError::of(FailureCode::UnsafePath));
    }
    fs::remove_dir_all(path).map_err(|_| LauncherError::of(FailureCode::Filesystem))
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

pub(super) fn durable_replace(path: &Path, bytes: &[u8]) -> Result<(), LauncherError> {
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

pub(super) fn sync_parent(path: &Path) -> Result<(), LauncherError> {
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

pub(super) fn reject_symlink(path: &Path) -> Result<(), LauncherError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(LauncherError::of(FailureCode::UnsafePath))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(LauncherError::of(FailureCode::Filesystem)),
    }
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

pub(super) fn generation() -> Result<String, LauncherError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}
