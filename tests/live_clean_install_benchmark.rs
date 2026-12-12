#![cfg(target_os = "linux")]

#[path = "support/progress_trace.rs"]
mod progress_trace;

use progress_trace::ProgressTrace;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use spatula::config::{CapabilitySources, ConfigurationSource, LauncherPreferences, RuntimeConfig};
use spatula::operation::{CancellationToken, TargetResolver};
use spatula::runtime::{RuntimeManager, RuntimeTimings};
use spatula::services::{AuthenticatedReleaseResolver, HttpTimeouts, UreqSource};
use spatula::updater::ReconcileTimings;

const ENABLE_ENV: &str = "SPATULA_LIVE_CLEAN_INSTALL_BENCH";
const PARENT_ENV: &str = "SPATULA_BENCH_PARENT";
const REPETITIONS_ENV: &str = "SPATULA_BENCH_REPETITIONS";
const WORKERS_ENV: &str = "SPATULA_BENCH_WORKERS";

#[derive(Clone, Debug, Eq, PartialEq)]
struct InventoryEntry {
    path: Vec<u8>,
    kind: u8,
    mode: u32,
    size: u64,
    digest_or_target: Vec<u8>,
}

#[derive(Debug)]
struct Measurement {
    workers: usize,
    target_version: String,
    runtime_release: String,
    runtime_digest: String,
    inventory_digest: String,
    inventory_entries: usize,
    resolve: Duration,
    reconcile: Duration,
    reconcile_timings: ReconcileTimings,
    runtime_acquire: Duration,
    parallel: Duration,
    inspect: Duration,
    prefix: Duration,
    total: Duration,
    runtime_timings: RuntimeTimings,
    prefix_timings: RuntimeTimings,
}

#[test]
#[ignore = "downloads current PBE and Wine releases; requires explicit live benchmark opt-in"]
fn compare_clean_install_worker_budgets() {
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .try_init();
    assert_eq!(
        std::env::var(ENABLE_ENV).as_deref(),
        Ok("1"),
        "set {ENABLE_ENV}=1 to authorize this live benchmark"
    );
    let parent = PathBuf::from(std::env::var_os(PARENT_ENV).expect("set SPATULA_BENCH_PARENT"));
    assert!(parent.is_absolute(), "{PARENT_ENV} must be absolute");
    let parent = parent.canonicalize().expect("benchmark parent must exist");
    let repetitions = std::env::var(REPETITIONS_ENV)
        .ok()
        .map(|value| value.parse::<usize>().expect("invalid repetition count"))
        .unwrap_or(5);
    assert!(repetitions > 0, "at least one repetition is required");
    let commit = std::process::Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|value| value.trim().to_owned())
        .unwrap_or_else(|| "unknown".to_owned());
    let dirty = std::process::Command::new("git")
        .args(["status", "--porcelain"])
        .output()
        .ok()
        .is_some_and(|output| output.status.success() && !output.stdout.is_empty());
    println!(
        "BENCH_CONTEXT commit={commit} dirty={dirty} parent={} device={} repetitions={repetitions}",
        parent.display(),
        fs::metadata(&parent)
            .expect("benchmark parent metadata")
            .dev()
    );

    let mut expected_inventory = None;
    let mut expected_identity = None;
    let mut measurements = Vec::new();
    let single_worker = std::env::var(WORKERS_ENV).ok().map(|value| {
        let workers = value
            .parse::<usize>()
            .expect("invalid single worker budget");
        assert!(matches!(workers, 2 | 3), "{WORKERS_ENV} must be 2 or 3");
        workers
    });
    let trace_dir = progress_trace::directory();
    for repetition in 0..repetitions {
        let budgets: Vec<usize> = match single_worker {
            Some(workers) => vec![workers],
            None if repetition % 2 == 0 => vec![2, 3],
            None => vec![3, 2],
        };
        for workers in budgets {
            let trial = tempfile::Builder::new()
                .prefix(&format!("spatula-live-bench-{repetition}-{workers}-"))
                .tempdir_in(&parent)
                .expect("atomically create benchmark root");
            // Paired budgets run two independent reconciles per outer repetition.
            let mut trace =
                ProgressTrace::new(trace_dir.as_deref(), "clean", measurements.len() + 1);
            let (measurement, inventory) = run_trial(trial.path(), workers, &mut trace);
            let identity = (
                measurement.target_version.clone(),
                measurement.runtime_release.clone(),
                measurement.runtime_digest.clone(),
            );
            if let Some(expected) = &expected_identity {
                assert_eq!(
                    &identity, expected,
                    "release identity changed during benchmark"
                );
            } else {
                expected_identity = Some(identity);
            }
            if let Some(expected) = &expected_inventory {
                assert_eq!(&inventory, expected, "clean-install inventory changed");
            } else {
                expected_inventory = Some(inventory);
            }
            print_measurement(repetition + 1, &measurement);
            measurements.push(measurement);
            trial
                .close()
                .expect("remove benchmark root before the next trial");
            trace.save().expect("write clean-install progress trace");
        }
    }

    match single_worker {
        Some(workers) => print_summary(&measurements, workers),
        None => {
            print_summary(&measurements, 2);
            print_summary(&measurements, 3);
            for (index, pair) in measurements.as_chunks::<2>().0.iter().enumerate() {
                let two = pair
                    .iter()
                    .find(|measurement| measurement.workers == 2)
                    .unwrap();
                let three = pair
                    .iter()
                    .find(|measurement| measurement.workers == 3)
                    .unwrap();
                println!(
                    "PAIRED repetition={} two_minus_three_ms={}",
                    index + 1,
                    two.total.as_millis() as i128 - three.total.as_millis() as i128
                );
            }
        }
    }
}

fn run_trial(
    root: &Path,
    workers: usize,
    trace: &mut ProgressTrace,
) -> (Measurement, Vec<InventoryEntry>) {
    assert!(matches!(workers, 2 | 3));
    let preferences = LauncherPreferences::new(root, "en_US").expect("valid benchmark preferences");
    let config = RuntimeConfig::new(
        ConfigurationSource::Environment,
        preferences,
        CapabilitySources::default(),
    )
    .expect("valid benchmark configuration");
    let source = Arc::new(UreqSource::new(HttpTimeouts::default()).expect("HTTP source"));
    let resolver = AuthenticatedReleaseResolver::with_locale(
        config.launcher_paths(),
        Arc::clone(&source),
        "en_US",
    );
    let runtime = RuntimeManager::new(config.storage.clone());
    let cancellation = CancellationToken::new();

    let total_started = Instant::now();
    let resolve_started = Instant::now();
    let target = resolver
        .resolve(&cancellation, &mut |_| {})
        .expect("trusted PBE target resolution");
    let resolve = resolve_started.elapsed();
    let target_version = target
        .current_release_version()
        .expect("resolved target version")
        .to_owned();

    let parallel_started = Instant::now();
    let mut runtime_timings = RuntimeTimings::default();
    let mut reconcile_timings = ReconcileTimings::default();
    let ((health, reconcile), (runtime_state, runtime_acquire)) = std::thread::scope(|scope| {
        let runtime_manager = &runtime;
        let runtime_source = &source;
        let runtime_cancellation = &cancellation;
        let runtime_timings = &mut runtime_timings;
        let reconcile_timings = &mut reconcile_timings;
        let runtime_worker = scope.spawn(move || {
            let started = Instant::now();
            let result = runtime_manager.ensure_latest(
                runtime_source.as_ref(),
                runtime_source.as_ref(),
                runtime_cancellation,
                &mut |_| {},
                Some(runtime_timings),
            );
            (result, started.elapsed())
        });
        let started = Instant::now();
        let health = target.reconcile(
            workers,
            &cancellation,
            &mut |event| trace.record(resolve_started, event),
            Some(reconcile_timings),
        );
        let end = Instant::now();
        let reconcile = end - started;
        trace.finish(end - resolve_started);
        let runtime_result = runtime_worker.join().expect("runtime worker did not panic");
        ((health, reconcile), runtime_result)
    });
    if health.is_err() || runtime_state.is_err() {
        eprintln!(
            "TRIAL_FAILURE pbe_reconcile={:?} wine_acquire={:?}",
            health.as_ref().err(),
            runtime_state.as_ref().err()
        );
    }
    let health = health.expect("PBE reconcile");
    let runtime_state = runtime_state.expect("Wine acquisition");
    let parallel = parallel_started.elapsed();

    let inspect_started = Instant::now();
    target
        .inspect(&cancellation, &mut |_| {})
        .expect("active PBE inspection");
    let inspect = inspect_started.elapsed();
    let prefix_started = Instant::now();
    let mut prefix_timings = RuntimeTimings::default();
    runtime
        .ensure_prefix(&cancellation, &mut |_| {}, Some(&mut prefix_timings))
        .expect("Wine prefix bootstrap");
    let prefix = prefix_started.elapsed();
    let total = total_started.elapsed();

    assert_eq!(
        health.classification,
        spatula::updater::InstallationHealth::Current
    );
    let verified = target
        .verify(&cancellation, &mut |_| {})
        .expect("deep PBE verification");
    assert_eq!(
        verified.classification,
        spatula::updater::InstallationHealth::Current
    );
    let inventory = canonical_inventory(root).expect("canonical inventory");
    assert_no_transaction_leftovers(root);
    let inventory_digest = hash_inventory(&inventory);

    (
        Measurement {
            workers,
            target_version,
            runtime_release: runtime_state.release_id().to_owned(),
            runtime_digest: runtime_state.artifact_sha256().to_owned(),
            inventory_digest,
            inventory_entries: inventory.len(),
            resolve,
            reconcile,
            reconcile_timings,
            runtime_acquire,
            parallel,
            inspect,
            prefix,
            total,
            runtime_timings,
            prefix_timings,
        },
        inventory,
    )
}

fn assert_no_transaction_leftovers(root: &Path) {
    let cache = root.join("cache");
    assert!(
        fs::read_dir(&cache)
            .expect("read cache after commit")
            .next()
            .is_none(),
        "successful commit left range artifacts in cache"
    );
    let install_parent = root.join("installs");
    for entry in fs::read_dir(&install_parent).expect("read install parent") {
        let entry = entry.expect("install parent entry");
        let name = entry.file_name();
        assert!(
            name.as_bytes() == b"pbe" || name.as_bytes() == b".pbe.update.lck",
            "successful reconcile left a staging, backup, or journal sibling"
        );
    }
    for entry in fs::read_dir(root.join("wine")).expect("read Wine root") {
        let entry = entry.expect("Wine root entry");
        let name = entry.file_name();
        let bytes = name.as_bytes();
        assert!(
            bytes == b"runtime" || bytes == b"prefix" || bytes == b".runtime-state.json",
            "successful runtime preparation left transient artifact: {}",
            name.to_string_lossy()
        );
    }
}

fn canonical_inventory(root: &Path) -> std::io::Result<Vec<InventoryEntry>> {
    let mut entries = Vec::new();
    inventory_tree(root, &root.join("installs/pbe"), &mut entries)?;
    inventory_normalized_pbe_state(root, &mut entries)?;
    inventory_tree(root, &root.join("wine/runtime"), &mut entries)?;
    inventory_path(root, &root.join("wine/.runtime-state.json"), &mut entries)?;
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(entries)
}

fn inventory_normalized_pbe_state(
    root: &Path,
    entries: &mut Vec<InventoryEntry>,
) -> std::io::Result<()> {
    let path = root.join("installs/pbe/.tft-launcher-state.json");
    let metadata = fs::symlink_metadata(&path)?;
    let bytes = fs::read(&path)?;
    let mut state: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    state
        .as_object_mut()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "state is not object"))?
        .remove("generation");
    let normalized = serde_json::to_vec(&state)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    entries.push(InventoryEntry {
        path: b"installs/pbe/.tft-launcher-state.json".to_vec(),
        kind: b'f',
        mode: metadata.mode() & 0o7777,
        size: normalized.len() as u64,
        digest_or_target: Sha256::digest(normalized).to_vec(),
    });
    Ok(())
}

fn inventory_tree(
    root: &Path,
    path: &Path,
    entries: &mut Vec<InventoryEntry>,
) -> std::io::Result<()> {
    inventory_path(root, path, entries)?;
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        let mut children = fs::read_dir(path)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()?;
        children.sort_by(|left, right| {
            left.as_os_str()
                .as_bytes()
                .cmp(right.as_os_str().as_bytes())
        });
        for child in children {
            if child == root.join("installs/pbe/.tft-launcher-state.json") {
                continue;
            }
            inventory_tree(root, &child, entries)?;
        }
    }
    Ok(())
}

fn inventory_path(
    root: &Path,
    path: &Path,
    entries: &mut Vec<InventoryEntry>,
) -> std::io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    let relative = path.strip_prefix(root).expect("inventory path inside root");
    let (kind, size, digest_or_target) = if metadata.file_type().is_symlink() {
        (
            b'l',
            0,
            fs::read_link(path)?.as_os_str().as_bytes().to_vec(),
        )
    } else if metadata.is_dir() {
        (b'd', 0, Vec::new())
    } else if metadata.is_file() {
        (b'f', metadata.len(), hash_file(path)?)
    } else {
        (b'?', metadata.len(), Vec::new())
    };
    entries.push(InventoryEntry {
        path: relative.as_os_str().as_bytes().to_vec(),
        kind,
        mode: metadata.mode() & 0o7777,
        size,
        digest_or_target,
    });
    Ok(())
}

fn hash_file(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().to_vec())
}

fn hash_inventory(entries: &[InventoryEntry]) -> String {
    let mut hasher = Sha256::new();
    for entry in entries {
        hasher.update((entry.path.len() as u64).to_le_bytes());
        hasher.update(&entry.path);
        hasher.update([entry.kind]);
        hasher.update(entry.mode.to_le_bytes());
        hasher.update(entry.size.to_le_bytes());
        hasher.update((entry.digest_or_target.len() as u64).to_le_bytes());
        hasher.update(&entry.digest_or_target);
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn print_measurement(repetition: usize, measurement: &Measurement) {
    println!(
        "BENCH repetition={repetition} workers={} target={} runtime={} inventory_entries={} inventory_sha256={} resolve_ms={} reconcile_ms={} runtime_acquire_ms={} parallel_ms={} inspect_ms={} prefix_ms={} total_ms={} reconcile_plan_ms={} reconcile_acquisition_ms={} reconcile_materialize_ms={} reconcile_staged_verify_ms={} reconcile_flush_ms={} reconcile_promote_ms={} reconcile_deep_verify_ms={} reconcile_cleanup_ms={} reconcile_sum_ms={} runtime_resolve_ms={} runtime_download_ms={} runtime_digest_ms={} runtime_extract_ms={} runtime_validate_ms={} runtime_promote_ms={} runtime_sum_ms={} prefix_wineboot_ms={} prefix_graphics_ms={} prefix_sum_ms={}",
        measurement.workers,
        measurement.target_version,
        measurement.runtime_release,
        measurement.inventory_entries,
        measurement.inventory_digest,
        measurement.resolve.as_millis(),
        measurement.reconcile.as_millis(),
        measurement.runtime_acquire.as_millis(),
        measurement.parallel.as_millis(),
        measurement.inspect.as_millis(),
        measurement.prefix.as_millis(),
        measurement.total.as_millis(),
        measurement.reconcile_timings.plan.as_millis(),
        measurement.reconcile_timings.acquisition.as_millis(),
        measurement.reconcile_timings.materialize.as_millis(),
        measurement.reconcile_timings.staged_verify.as_millis(),
        measurement.reconcile_timings.flush.as_millis(),
        measurement.reconcile_timings.promote.as_millis(),
        measurement.reconcile_timings.deep_verify.as_millis(),
        measurement.reconcile_timings.cleanup.as_millis(),
        measurement.reconcile_timings.total().as_millis(),
        measurement.runtime_timings.resolve.as_millis(),
        measurement.runtime_timings.download.as_millis(),
        measurement.runtime_timings.digest.as_millis(),
        measurement.runtime_timings.extract.as_millis(),
        measurement.runtime_timings.validate.as_millis(),
        measurement.runtime_timings.promote.as_millis(),
        measurement.runtime_timings.total().as_millis(),
        measurement.prefix_timings.wineboot.as_millis(),
        measurement.prefix_timings.graphics.as_millis(),
        measurement.prefix_timings.total().as_millis(),
    );
}

fn print_summary(measurements: &[Measurement], workers: usize) {
    let mut totals = measurements
        .iter()
        .filter(|measurement| measurement.workers == workers)
        .map(|measurement| measurement.total.as_millis())
        .collect::<Vec<_>>();
    totals.sort_unstable();
    let middle = totals.len() / 2;
    let median = if totals.len() % 2 == 0 {
        totals[middle - 1] + (totals[middle] - totals[middle - 1]) / 2
    } else {
        totals[middle]
    };
    println!(
        "SUMMARY workers={workers} samples={} median_ms={median} min_ms={} max_ms={}",
        totals.len(),
        totals[0],
        totals[totals.len() - 1]
    );
}
