#![cfg(target_os = "linux")]

#[path = "support/progress_trace.rs"]
mod progress_trace;

use progress_trace::ProgressTrace;
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use spatula::channel::ReleaseTrack;
use spatula::config::LauncherPaths;
use spatula::operation::{CancellationToken, TargetResolver};
use spatula::services::{AuthenticatedReleaseResolver, HttpTimeouts, UreqSource};
use spatula::updater::{
    InstallationHealth, LocalInstallStatus, ReconcileTimings, inspect_local_install_for,
    validate_managed_paths,
};

const STATE: &str = ".tft-launcher-state.json";
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

// Never traverse the source tree: deserialize only the managed file allowlist.
#[derive(Deserialize)]
struct FileList {
    managed_files: Vec<FilePath>,
}
#[derive(Deserialize)]
struct FilePath {
    path: String,
}

fn checked(path: &Path, regular_file: bool) {
    assert!(path.is_absolute(), "benchmark paths must be absolute");
    assert!(
        path.components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
    );
    for ancestor in path.ancestors() {
        let metadata = fs::symlink_metadata(ancestor).expect("benchmark path metadata");
        assert!(!metadata.file_type().is_symlink(), "symlink refused");
        assert!(metadata.is_file() || metadata.is_dir());
        assert_eq!(metadata.is_file(), ancestor == path && regular_file);
    }
}

fn managed_paths(root: &Path) -> Result<(String, Vec<String>, Vec<u8>)> {
    checked(root, false);
    checked(&root.join(STATE), true);
    let local = inspect_local_install_for(root, ReleaseTrack::pbe())?;
    assert_eq!(local.status, LocalInstallStatus::Owned);
    let bytes = fs::read(root.join(STATE))?;
    let state: FileList = serde_json::from_slice(&bytes)?;
    let mut paths: Vec<_> = state.managed_files.into_iter().map(|f| f.path).collect();
    assert!(!paths.is_empty(), "empty managed file allowlist");
    validate_managed_paths(paths.iter().map(String::as_str).chain([STATE]))?;
    for path in &paths {
        let folded = path.to_ascii_lowercase();
        for excluded in
            "engine/saved tft/.sentry-native tft/saved account.json auth-profile client wine"
                .split_whitespace()
        {
            assert!(
                folded != excluded && !folded.starts_with(&format!("{excluded}/")),
                "excluded data refused"
            );
        }
        checked(&root.join(path), true);
    }
    paths.sort();
    Ok((
        local.installed_release_version.expect("source version"),
        paths,
        Sha256::digest(bytes).to_vec(),
    ))
}

fn clone_file(source: &Path, destination: &Path) -> Result<()> {
    checked(source, true);
    fs::create_dir_all(destination.parent().unwrap())?;
    checked(destination.parent().unwrap(), false);
    let input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(source)?;
    assert!(input.metadata()?.is_file());
    let output = File::create_new(destination)?;
    // FICLONE shares extents, never inodes; fail rather than silently copying gigabytes.
    const FICLONE: libc::c_ulong = 0x4004_9409;
    let result = unsafe { libc::ioctl(output.as_raw_fd(), FICLONE, input.as_raw_fd()) };
    if result != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    output.set_permissions(input.metadata()?.permissions())?;
    Ok(())
}

#[test]
#[ignore = "installs or updates isolated PBE trees; requires explicit live opt-in"]
fn repeat_pbe_reconcile() -> Result<()> {
    let update = std::env::var("SPATULA_LIVE_UPDATE_BENCH").as_deref() == Ok("1");
    let clean = std::env::var("SPATULA_LIVE_ENSURE_BENCH").as_deref() == Ok("1");
    assert_ne!(update, clean, "opt into exactly one live benchmark");
    let source = update.then(|| {
        PathBuf::from(std::env::var_os("SPATULA_BENCH_SOURCE").expect("set SPATULA_BENCH_SOURCE"))
    });
    let source = source.as_deref();
    let kind = if source.is_some() { "update" } else { "clean" };
    let label = if source.is_some() { "UPDATE" } else { "ENSURE" };
    let parent =
        PathBuf::from(std::env::var_os("SPATULA_BENCH_PARENT").expect("set SPATULA_BENCH_PARENT"));
    checked(&parent, false);

    let trace_dir = progress_trace::directory();
    let snapshot = if let Some(root) = source {
        checked(root, false);
        assert!(!parent.starts_with(root), "scratch overlaps source");
        if let Some(dir) = &trace_dir {
            assert!(!dir.starts_with(root), "trace directory overlaps source");
        }
        Some((root, managed_paths(root)?))
    } else {
        None
    };
    let repetitions = std::env::var("SPATULA_BENCH_REPETITIONS")
        .map(|v| v.parse::<usize>().expect("repetitions integer"))
        .unwrap_or(2);
    assert!((1..=4).contains(&repetitions));
    let mut expected_version = None;
    let mut expected_manifest = None;
    let mut expected_inventory = None;
    let mut totals = Vec::new();
    for repetition in 1..=repetitions {
        let mut trace = ProgressTrace::new(trace_dir.as_deref(), kind, repetition);
        let trial = tempfile::Builder::new()
            .prefix("spatula-update-bench-")
            .tempdir_in(&parent)?;
        let install = trial.path().join("installs/pbe");
        if let Some((root, original)) = &snapshot {
            assert!(managed_paths(root)? == *original, "source state changed");
            for path in original.1.iter().map(String::as_str).chain([STATE]) {
                clone_file(&root.join(path), &install.join(path))?;
            }
            assert!(managed_paths(&install)? == *original, "snapshot drift");
        }
        let paths = LauncherPaths::new(
            &install,
            trial.path().join("cache"),
            trial.path().join("verification.sqlite3"),
        )?;
        let http = Arc::new(UreqSource::new(HttpTimeouts::default())?);
        let resolver = AuthenticatedReleaseResolver::with_locale(paths, http, "en_US");
        let cancellation = CancellationToken::new();
        let started = Instant::now();
        let target = resolver.resolve(&cancellation, &mut |_| {})?;
        let resolve = started.elapsed();
        let version = target
            .current_release_version()
            .expect("target version")
            .to_owned();
        if let Some((_, original)) = &snapshot {
            assert_ne!(version, original.0, "source must be old, not a no-op");
        }
        if let Some(expected) = &expected_version {
            assert_eq!(&version, expected, "release drift invalidates benchmark");
        }
        expected_version = Some(version.clone());
        let mut timings = ReconcileTimings::default();
        let reconcile_started = Instant::now();
        let health = target.reconcile(
            spatula::updater::DEFAULT_DOWNLOAD_WORKERS,
            &cancellation,
            &mut |event| trace.record(started, event),
            Some(&mut timings),
        )?;
        let end = Instant::now();
        let reconcile = end - reconcile_started;
        let total = end - started;
        trace.finish(total);
        assert_eq!(health.classification, InstallationHealth::Current);
        let verified = target.verify(&cancellation, &mut |_| {})?;
        assert_eq!(verified.classification, InstallationHealth::Current);
        let (installed_version, paths, _) = managed_paths(&install)?;
        assert_eq!(installed_version, version);
        let state: serde_json::Value = serde_json::from_slice(&fs::read(install.join(STATE))?)?;
        let manifest = state["manifest_sha256"].as_str().expect("manifest digest");
        if let Some(expected) = &expected_manifest {
            assert_eq!(manifest, expected, "manifest drift invalidates benchmark");
        }
        expected_manifest = Some(manifest.to_owned());
        let mut inventory = Vec::new();
        let mut bytes = 0_u64;
        let mut buffer = vec![0_u8; 1024 * 1024];
        for path in paths {
            let mut file = File::open(install.join(&path))?;
            let mut hash = Sha256::new();
            loop {
                let count = file.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                bytes += count as u64;
                hash.update(&buffer[..count]);
            }
            inventory.push((path, hash.finalize().to_vec()));
        }
        if let Some(expected) = &expected_inventory {
            assert!(&inventory == expected, "managed content differs");
        }
        let inventory_digest = Sha256::digest(serde_json::to_vec(&inventory)?);
        println!(
            "{label}_BENCH repetition={repetition} source={} target={version} manifest={manifest} inventory={inventory_digest:x} files={} bytes={bytes} resolve_ms={} reconcile_ms={} total_ms={} phases={timings:?}",
            snapshot
                .as_ref()
                .map_or("empty", |(_, original)| original.0.as_str()),
            inventory.len(),
            resolve.as_millis(),
            reconcile.as_millis(),
            total.as_millis()
        );
        expected_inventory = Some(inventory);
        totals.push(total.as_millis());
        if let Some((root, original)) = &snapshot {
            assert!(managed_paths(root)? == *original, "source state drift");
        }
        trial.close()?;
        trace.save()?;
    }
    totals.sort_unstable();
    println!(
        "{label}_SUMMARY samples={} sorted_total_ms={totals:?}",
        totals.len()
    );
    Ok(())
}
