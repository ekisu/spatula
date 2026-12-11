//! Acquire one resumable range in memory or on disk and report byte progress.

use super::files::reject_symlink;
use super::ranges::RangeStore;
use super::{ContentSource, DownloadRange, MATERIALIZE_WRITE_BUFFER, PipelineMsg};
use crate::error::{FailureCode, LauncherError};
use crate::operation::CancellationToken;
use std::fs::{self, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::{Arc, mpsc};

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

pub(super) fn obtain_range(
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
    cancellation.check()?;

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
            if let Err(error) = cancellation.check() {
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
        cancellation.check()?;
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
