use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use spatula::channel::{LiveRegion, ReleaseTrack};
use spatula::config::LauncherPaths;
use spatula::error::{FailureCode, LauncherError};
use spatula::operation::{CancellationToken, OperationProgress, ProgressStage};
use spatula::updater::{
    AuthenticatedManifest, Bundle, ContentSource, InstallationHealth, ManifestFile, RangeResponse,
    Release, RmanChunk, SpaceProbe, Updater,
};
use tempfile::TempDir;

struct MemorySource {
    bundle: Vec<u8>,
    calls: AtomicUsize,
    malformed_range: bool,
}

impl ContentSource for MemorySource {
    fn read_bundle_range(
        &self,
        _bundle_id: u64,
        start: u64,
        end: u64,
        sink: &mut dyn Write,
        _cancellation: &CancellationToken,
        _progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<RangeResponse, LauncherError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let observed_start = if self.malformed_range {
            start + 1
        } else {
            start
        };
        sink.write_all(&self.bundle[observed_start as usize..=end as usize])
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        Ok(RangeResponse {
            start: observed_start,
            end,
            total: self.bundle.len() as u64,
        })
    }
}

struct Space(u64);

impl SpaceProbe for Space {
    fn available(&self, _path: &Path) -> Result<u64, LauncherError> {
        Ok(self.0)
    }
    fn same_volume(&self, _left: &Path, _right: &Path) -> Result<bool, LauncherError> {
        Ok(true)
    }
}

struct BlockingSource {
    bundle: Vec<u8>,
    gate: Arc<(Mutex<(bool, bool)>, Condvar)>,
}

impl ContentSource for BlockingSource {
    fn read_bundle_range(
        &self,
        _bundle_id: u64,
        start: u64,
        end: u64,
        sink: &mut dyn Write,
        _cancellation: &CancellationToken,
        _progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<RangeResponse, LauncherError> {
        let (lock, changed) = &*self.gate;
        let mut state = lock.lock().unwrap();
        state.0 = true;
        changed.notify_all();
        while !state.1 {
            state = changed.wait(state).unwrap();
        }
        sink.write_all(&self.bundle[start as usize..=end as usize])
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        Ok(RangeResponse {
            start,
            end,
            total: self.bundle.len() as u64,
        })
    }
}

struct ResumeSource {
    bundle: Vec<u8>,
    observed_start: Mutex<Option<u64>>,
}

impl ContentSource for ResumeSource {
    fn read_bundle_range(
        &self,
        _bundle_id: u64,
        start: u64,
        end: u64,
        sink: &mut dyn Write,
        _cancellation: &CancellationToken,
        _progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<RangeResponse, LauncherError> {
        *self.observed_start.lock().unwrap() = Some(start);
        sink.write_all(&self.bundle[start as usize..=end as usize])
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        Ok(RangeResponse {
            start,
            end,
            total: self.bundle.len() as u64,
        })
    }
}

struct ChunkingSource {
    bundle: Vec<u8>,
    write_calls: AtomicUsize,
}

struct SlowChunkingSource {
    bundle: Vec<u8>,
}

impl ContentSource for SlowChunkingSource {
    fn read_bundle_range(
        &self,
        _bundle_id: u64,
        start: u64,
        end: u64,
        sink: &mut dyn Write,
        cancellation: &CancellationToken,
        _progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<RangeResponse, LauncherError> {
        let mut at = start as usize;
        while at <= end as usize {
            if cancellation.is_cancelled() {
                return Err(LauncherError::of(FailureCode::Cancelled));
            }
            let next = (at + 1024).min(end as usize + 1);
            sink.write_all(&self.bundle[at..next])
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            at = next;
            thread::sleep(Duration::from_millis(1));
        }
        Ok(RangeResponse {
            start,
            end,
            total: self.bundle.len() as u64,
        })
    }
}

impl ContentSource for ChunkingSource {
    fn read_bundle_range(
        &self,
        _bundle_id: u64,
        start: u64,
        end: u64,
        sink: &mut dyn Write,
        _cancellation: &CancellationToken,
        _progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<RangeResponse, LauncherError> {
        let mut slice = &self.bundle[start as usize..=end as usize];
        while !slice.is_empty() {
            let take = slice.len().min(7);
            sink.write_all(&slice[..take])
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            self.write_calls.fetch_add(1, Ordering::SeqCst);
            slice = &slice[take..];
        }
        Ok(RangeResponse {
            start,
            end,
            total: self.bundle.len() as u64,
        })
    }
}

fn build_bundle(content: &[u8], bundle_id: u64) -> (RmanChunk, Bundle, Vec<u8>) {
    let encoded = zstd::encode_all(content, 1).unwrap();
    let id = u64::from_le_bytes(blake3::hash(content).as_bytes()[..8].try_into().unwrap());
    let chunk = RmanChunk {
        id,
        bundle_id,
        offset: 0,
        compressed_size: encoded.len() as u32,
        uncompressed_size: content.len() as u32,
    };
    let mut rbun = encoded;
    rbun.extend(id.to_le_bytes());
    rbun.extend((content.len() as u32).to_le_bytes());
    rbun.extend(chunk.compressed_size.to_le_bytes());
    rbun.extend(bundle_id.to_le_bytes());
    rbun.extend(1u32.to_le_bytes());
    rbun.extend(1u32.to_le_bytes());
    rbun.extend(b"RBUN");
    (
        chunk,
        Bundle {
            id: bundle_id,
            chunks: vec![chunk],
        },
        rbun,
    )
}

fn fixture_with_content(temporary: &TempDir, content: &[u8]) -> (Updater, Vec<u8>, Vec<u8>) {
    let (chunk, bundle, rbun) = build_bundle(content, 7);
    let manifest = AuthenticatedManifest {
        version: [2, 1],
        id: 0x10,
        sha256: "1".repeat(64),
        bundles: vec![bundle],
        chunks: BTreeMap::from([(chunk.id, chunk)]),
        flags: BTreeMap::from([(1, "en_US".to_string())]),
        files: vec![ManifestFile {
            path: "TFT/content.bin".to_string(),
            chunk_ids: vec![chunk.id],
            flags: BTreeSet::new(),
            link: None,
        }],
    };
    let release = Release {
        manifest_url: "fixture".to_string(),
        manifest_id: 0x10,
        version: "rls-1.2.3.4".to_string(),
    };
    let paths = LauncherPaths::new(
        temporary.path().join("managed"),
        temporary.path().join("cache"),
        temporary.path().join("verification.sqlite3"),
    )
    .unwrap();
    (
        Updater::from_authenticated(paths, &release, manifest, "en_US", &[]).unwrap(),
        rbun,
        content.to_vec(),
    )
}

struct MultiSource {
    bundles: BTreeMap<u64, Vec<u8>>,
}

impl ContentSource for MultiSource {
    fn read_bundle_range(
        &self,
        bundle_id: u64,
        start: u64,
        end: u64,
        sink: &mut dyn Write,
        _cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<RangeResponse, LauncherError> {
        let bytes = self
            .bundles
            .get(&bundle_id)
            .ok_or(LauncherError::of(FailureCode::Filesystem))?;
        sink.write_all(&bytes[start as usize..=end as usize])
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        progress(OperationProgress {
            stage: ProgressStage::Download,
            completed: end + 1,
            total: Some(end + 1),
        });
        Ok(RangeResponse {
            start,
            end,
            total: bytes.len() as u64,
        })
    }
}

fn fixture(temporary: &TempDir) -> (Updater, Vec<u8>, Vec<u8>) {
    fixture_with_content(temporary, b"owned content")
}

fn multi_fixture(temporary: &TempDir) -> (Updater, BTreeMap<u64, Vec<u8>>) {
    let (chunk_a, bundle_a, rbun_a) = build_bundle(b"first bundle content", 7);
    let (chunk_b, bundle_b, rbun_b) = build_bundle(b"second bundle content", 8);
    let manifest = AuthenticatedManifest {
        version: [2, 1],
        id: 0x10,
        sha256: "1".repeat(64),
        bundles: vec![bundle_a, bundle_b],
        chunks: BTreeMap::from([(chunk_a.id, chunk_a), (chunk_b.id, chunk_b)]),
        flags: BTreeMap::from([(1, "en_US".to_string())]),
        files: vec![
            ManifestFile {
                path: "TFT/content.bin".to_string(),
                chunk_ids: vec![chunk_a.id],
                flags: BTreeSet::new(),
                link: None,
            },
            ManifestFile {
                path: "TFT/content2.bin".to_string(),
                chunk_ids: vec![chunk_b.id],
                flags: BTreeSet::new(),
                link: None,
            },
        ],
    };
    let release = Release {
        manifest_url: "fixture".to_string(),
        manifest_id: 0x10,
        version: "rls-1.2.3.4".to_string(),
    };
    let paths = LauncherPaths::new(
        temporary.path().join("managed"),
        temporary.path().join("cache"),
        temporary.path().join("verification.sqlite3"),
    )
    .unwrap();
    (
        Updater::from_authenticated(paths, &release, manifest, "en_US", &[]).unwrap(),
        BTreeMap::from([(7, rbun_a), (8, rbun_b)]),
    )
}

type FixtureFiles<'a> = Vec<(&'a str, Vec<(&'a [u8], u64)>)>;

fn release_fixture(
    temporary: &TempDir,
    manifest_id: u64,
    version: &str,
    files: FixtureFiles<'_>,
) -> (Updater, BTreeMap<u64, Vec<u8>>) {
    release_fixture_for(temporary, ReleaseTrack::pbe(), manifest_id, version, files)
}

fn release_fixture_for(
    temporary: &TempDir,
    track: ReleaseTrack,
    manifest_id: u64,
    version: &str,
    files: FixtureFiles<'_>,
) -> (Updater, BTreeMap<u64, Vec<u8>>) {
    let mut bundles = Vec::new();
    let mut bundle_bytes = BTreeMap::new();
    let mut chunks = BTreeMap::new();
    let mut manifest_files = Vec::new();
    for (path, pieces) in files {
        let mut chunk_ids = Vec::new();
        for (content, bundle_id) in pieces {
            let (chunk, bundle, bytes) = build_bundle(content, bundle_id);
            chunk_ids.push(chunk.id);
            chunks.insert(chunk.id, chunk);
            bundles.push(bundle);
            bundle_bytes.insert(bundle_id, bytes);
        }
        manifest_files.push(ManifestFile {
            path: path.to_string(),
            chunk_ids,
            flags: BTreeSet::new(),
            link: None,
        });
    }
    manifest_files.sort_by_key(|file| file.path.to_ascii_lowercase());
    bundles.sort_by_key(|bundle| bundle.id);
    let manifest = AuthenticatedManifest {
        version: [2, 1],
        id: manifest_id,
        sha256: format!("{:064x}", manifest_id),
        bundles,
        chunks,
        flags: BTreeMap::from([(1, "en_US".to_string())]),
        files: manifest_files,
    };
    let release = Release {
        manifest_url: "fixture".to_string(),
        manifest_id,
        version: version.to_string(),
    };
    let paths = LauncherPaths::new(
        temporary.path().join("managed"),
        temporary.path().join("cache"),
        temporary.path().join("verification.sqlite3"),
    )
    .unwrap();
    (
        Updater::from_authenticated_for(paths, track, &release, manifest, "en_US", &[]).unwrap(),
        bundle_bytes,
    )
}

struct TrackingSource {
    bundles: BTreeMap<u64, Vec<u8>>,
    calls: Mutex<Vec<(u64, u64, u64)>>,
}

impl ContentSource for TrackingSource {
    fn read_bundle_range(
        &self,
        bundle_id: u64,
        start: u64,
        end: u64,
        sink: &mut dyn Write,
        _cancellation: &CancellationToken,
        _progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<RangeResponse, LauncherError> {
        self.calls.lock().unwrap().push((bundle_id, start, end));
        let bundle = &self.bundles[&bundle_id];
        sink.write_all(&bundle[start as usize..=end as usize])
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        Ok(RangeResponse {
            start,
            end,
            total: bundle.len() as u64,
        })
    }
}

struct ConcurrentSource {
    bundles: BTreeMap<u64, Vec<u8>>,
    active: AtomicUsize,
    maximum: AtomicUsize,
}

impl ContentSource for ConcurrentSource {
    fn read_bundle_range(
        &self,
        bundle_id: u64,
        start: u64,
        end: u64,
        sink: &mut dyn Write,
        _cancellation: &CancellationToken,
        _progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<RangeResponse, LauncherError> {
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.maximum.fetch_max(active, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(30));
        let bundle = &self.bundles[&bundle_id];
        let result = sink
            .write_all(&bundle[start as usize..=end as usize])
            .map_err(|_| LauncherError::of(FailureCode::Filesystem));
        self.active.fetch_sub(1, Ordering::SeqCst);
        result?;
        Ok(RangeResponse {
            start,
            end,
            total: bundle.len() as u64,
        })
    }
}

fn reconcile(
    updater: &Updater,
    source: &dyn ContentSource,
    space: &dyn SpaceProbe,
) -> Result<spatula::updater::HealthReport, LauncherError> {
    updater.reconcile_with_space(
        source,
        space,
        &CancellationToken::new(),
        &mut |_: OperationProgress| {},
        None,
    )
}

#[test]
fn installs_to_sibling_stage_then_noops_and_repairs_without_patching_active_tree() {
    let temporary = TempDir::new().unwrap();
    let (updater, bundle, content) = fixture(&temporary);
    let source = MemorySource {
        bundle,
        calls: AtomicUsize::new(0),
        malformed_range: false,
    };
    let report = reconcile(&updater, &source, &Space(u64::MAX)).unwrap();
    assert_eq!(report.classification, InstallationHealth::Current);
    assert_eq!(
        fs::read(temporary.path().join("managed/TFT/content.bin")).unwrap(),
        content
    );
    assert_eq!(source.calls.load(Ordering::SeqCst), 1);

    let plan = updater.plan(&CancellationToken::new()).unwrap();
    assert!(plan.is_noop());
    assert_eq!(
        reconcile(&updater, &source, &Space(u64::MAX))
            .unwrap()
            .classification,
        InstallationHealth::Current
    );
    assert_eq!(source.calls.load(Ordering::SeqCst), 1);

    fs::create_dir_all(temporary.path().join("managed/TFT/Saved")).unwrap();
    fs::write(
        temporary.path().join("managed/TFT/Saved/settings.ini"),
        b"user",
    )
    .unwrap();
    fs::write(temporary.path().join("managed/TFT/content.bin"), b"damaged").unwrap();
    assert_eq!(
        updater
            .plan(&CancellationToken::new())
            .unwrap()
            .replacements,
        ["TFT/content.bin"]
    );
    fs::write(
        temporary.path().join("cache/0000000000000007.bundle"),
        vec![0; source.bundle.len()],
    )
    .unwrap();
    assert_eq!(
        reconcile(&updater, &source, &Space(u64::MAX))
            .unwrap()
            .classification,
        InstallationHealth::Current
    );
    assert_eq!(
        fs::read(temporary.path().join("managed/TFT/Saved/settings.ini")).unwrap(),
        b"user"
    );
    assert_eq!(source.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn download_sink_accepts_incremental_writes() {
    let temporary = TempDir::new().unwrap();
    let (updater, bundle, content) = fixture(&temporary);
    let source = ChunkingSource {
        bundle,
        write_calls: AtomicUsize::new(0),
    };
    let report = reconcile(&updater, &source, &Space(u64::MAX)).unwrap();
    assert_eq!(report.classification, InstallationHealth::Current);
    assert_eq!(
        fs::read(temporary.path().join("managed/TFT/content.bin")).unwrap(),
        content
    );
    assert!(
        source.write_calls.load(Ordering::SeqCst) > 1,
        "the sink did not receive the range in incremental writes"
    );
}

#[test]
fn optimized_update_reuses_verified_chunks_and_matches_a_clean_install() {
    let updated = TempDir::new().unwrap();
    let (old, old_bundles) = release_fixture(
        &updated,
        0x10,
        "rls-1.0.0.0",
        vec![(
            "TFT/content.bin",
            vec![(b"unchanged chunk", 7), (b"old chunk", 8)],
        )],
    );
    let old_source = TrackingSource {
        bundles: old_bundles,
        calls: Mutex::new(Vec::new()),
    };
    reconcile(&old, &old_source, &Space(u64::MAX)).unwrap();

    let (target, target_bundles) = release_fixture(
        &updated,
        0x11,
        "rls-2.0.0.0",
        vec![(
            "TFT/content.bin",
            vec![(b"unchanged chunk", 7), (b"new chunk", 9)],
        )],
    );
    let target_source = TrackingSource {
        bundles: target_bundles.clone(),
        calls: Mutex::new(Vec::new()),
    };
    let plan = target.plan(&CancellationToken::new()).unwrap();
    assert_eq!(plan.replacements, ["TFT/content.bin"]);
    assert!(plan.reusable.is_empty());
    assert_eq!(plan.download_bytes, (target_bundles[&9].len() - 36) as u64);
    let report = reconcile(&target, &target_source, &Space(u64::MAX)).unwrap();
    assert_eq!(report.classification, InstallationHealth::Current);
    assert_eq!(
        target_source
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|call| call.0)
            .collect::<Vec<_>>(),
        vec![9],
        "the unchanged chunk must come from the verified installed generation"
    );
    assert_eq!(
        target
            .verify(&CancellationToken::new(), &mut |_| {})
            .unwrap()
            .classification,
        InstallationHealth::Current
    );

    let clean = TempDir::new().unwrap();
    let (clean_target, clean_bundles) = release_fixture(
        &clean,
        0x11,
        "rls-2.0.0.0",
        vec![(
            "TFT/content.bin",
            vec![(b"unchanged chunk", 7), (b"new chunk", 9)],
        )],
    );
    let clean_source = TrackingSource {
        bundles: clean_bundles,
        calls: Mutex::new(Vec::new()),
    };
    reconcile(&clean_target, &clean_source, &Space(u64::MAX)).unwrap();
    assert_eq!(
        fs::read(updated.path().join("managed/TFT/content.bin")).unwrap(),
        fs::read(clean.path().join("managed/TFT/content.bin")).unwrap()
    );
}

#[test]
fn local_chunk_mutated_during_acquisition_fails_without_promotion() {
    let temporary = TempDir::new().unwrap();
    let (old, old_bundles) = release_fixture(
        &temporary,
        0x10,
        "rls-1.0.0.0",
        vec![(
            "TFT/content.bin",
            vec![(b"unchanged chunk", 7), (b"old chunk", 8)],
        )],
    );
    reconcile(
        &old,
        &MultiSource {
            bundles: old_bundles,
        },
        &Space(u64::MAX),
    )
    .unwrap();
    let root = temporary.path().join("managed");
    let state_path = root.join(".tft-launcher-state.json");
    let old_state = fs::read(&state_path).unwrap();
    let content_path = root.join("TFT/content.bin");
    let mut damaged = fs::read(&content_path).unwrap();
    damaged[0] ^= 1;

    let (target, bundles) = release_fixture(
        &temporary,
        0x11,
        "rls-2.0.0.0",
        vec![(
            "TFT/content.bin",
            vec![(b"unchanged chunk", 7), (b"new chunk", 9)],
        )],
    );
    let source = TrackingSource {
        bundles,
        calls: Mutex::new(Vec::new()),
    };
    let mut mutated = false;
    let mut committed = false;
    let result = target.reconcile_with_space(
        &source,
        &Space(u64::MAX),
        &CancellationToken::new(),
        &mut |event| {
            // Acquisition starts after the locked plan, before local chunks are copied.
            if event.stage == ProgressStage::Download && !mutated {
                fs::write(&content_path, &damaged).unwrap();
                mutated = true;
            }
            committed |= event.stage == ProgressStage::Commit;
        },
        None,
    );
    assert!(mutated);
    assert!(!committed);
    assert_eq!(
        result,
        Err(LauncherError::of(FailureCode::UntrustedRelease))
    );
    assert_eq!(fs::read(&state_path).unwrap(), old_state);
    assert_eq!(fs::read(&content_path).unwrap(), damaged);
    assert_eq!(
        source
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|call| call.0)
            .collect::<Vec<_>>(),
        [9]
    );
    assert!(fs::read_dir(temporary.path()).unwrap().all(|entry| {
        let name = entry.unwrap().file_name();
        let name = name.to_string_lossy();
        !name.starts_with(".managed.staging-")
            && !name.starts_with(".managed.backup-")
            && name != ".managed.tft-launcher-transaction.json"
    }));
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "offline synthetic planning read-volume benchmark; run alone with --nocapture"]
fn planning_reads_local_content_once_per_reconcile() {
    fn read_chars() -> u64 {
        fs::read_to_string("/proc/self/io")
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("rchar: "))
            .unwrap()
            .parse()
            .unwrap()
    }

    let temporary = TempDir::new().unwrap();
    let content = vec![42; 32 * 1024 * 1024];
    let (old, old_bundles) = release_fixture(
        &temporary,
        0x10,
        "rls-1.0.0.0",
        vec![("TFT/content.bin", vec![(&content, 7), (b"old", 8)])],
    );
    reconcile(
        &old,
        &MultiSource {
            bundles: old_bundles,
        },
        &Space(u64::MAX),
    )
    .unwrap();
    let (target, bundles) = release_fixture(
        &temporary,
        0x11,
        "rls-2.0.0.0",
        vec![("TFT/content.bin", vec![(&content, 7), (b"new", 9)])],
    );
    let source = TrackingSource {
        bundles,
        calls: Mutex::new(Vec::new()),
    };
    let started = std::time::Instant::now();
    let before = read_chars();
    let plan = target.plan(&CancellationToken::new()).unwrap();
    let plan_reads = read_chars() - before;
    let plan_time = started.elapsed();
    let started = std::time::Instant::now();
    let before = read_chars();
    // Stop at preflight to measure planning only, not the required copy/deep gates.
    assert_eq!(
        reconcile(&target, &source, &Space(0)),
        Err(LauncherError::of(FailureCode::InsufficientSpace))
    );
    let reconcile_reads = read_chars() - before;
    eprintln!(
        "public plan: {plan_reads} bytes in {plan_time:?}; locked reconcile planning: {reconcile_reads} bytes in {:?}",
        started.elapsed()
    );
    assert_eq!(plan.replacements, ["TFT/content.bin"]);
    assert!(source.calls.lock().unwrap().is_empty());
    assert!(plan_reads >= content.len() as u64);
    assert!(
        reconcile_reads <= plan_reads,
        "reconcile must not read more local content than public plan during planning"
    );
}

#[test]
fn corrupt_installed_chunk_is_downloaded_instead_of_reused() {
    let temporary = TempDir::new().unwrap();
    let (old, old_bundles) = release_fixture(
        &temporary,
        0x10,
        "rls-1.0.0.0",
        vec![(
            "TFT/content.bin",
            vec![(b"unchanged chunk", 7), (b"old chunk", 8)],
        )],
    );
    reconcile(
        &old,
        &TrackingSource {
            bundles: old_bundles,
            calls: Mutex::new(Vec::new()),
        },
        &Space(u64::MAX),
    )
    .unwrap();
    let path = temporary.path().join("managed/TFT/content.bin");
    let mut damaged = fs::read(&path).unwrap();
    damaged[0] ^= 1;
    fs::write(&path, damaged).unwrap();

    let (target, bundles) = release_fixture(
        &temporary,
        0x11,
        "rls-2.0.0.0",
        vec![(
            "TFT/content.bin",
            vec![(b"unchanged chunk", 7), (b"new chunk", 9)],
        )],
    );
    let source = TrackingSource {
        bundles,
        calls: Mutex::new(Vec::new()),
    };
    reconcile(&target, &source, &Space(u64::MAX)).unwrap();
    let downloaded = source
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|call| call.0)
        .collect::<BTreeSet<_>>();
    assert_eq!(downloaded, BTreeSet::from([7, 9]));
}

#[test]
fn bad_first_local_occurrence_does_not_hide_a_good_later_copy() {
    let temporary = TempDir::new().unwrap();
    let shared = b"reused chunk";
    let (old, old_bundles) = release_fixture(
        &temporary,
        0x10,
        "rls-1.0.0.0",
        vec![
            ("TFT/a.bin", vec![(shared, 7)]),
            ("TFT/b.bin", vec![(shared, 7)]),
        ],
    );
    reconcile(
        &old,
        &TrackingSource {
            bundles: old_bundles,
            calls: Mutex::new(Vec::new()),
        },
        &Space(u64::MAX),
    )
    .unwrap();
    fs::write(temporary.path().join("managed/TFT/a.bin"), [0; 12]).unwrap();
    let new = b"new!";
    let (target, bundles) = release_fixture(
        &temporary,
        0x11,
        "rls-2.0.0.0",
        vec![("TFT/result.bin", vec![(shared, 7), (new, 9)])],
    );
    let source = TrackingSource {
        bundles,
        calls: Mutex::new(Vec::new()),
    };
    reconcile(&target, &source, &Space(u64::MAX)).unwrap();
    assert_eq!(
        source
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|call| call.0)
            .collect::<Vec<_>>(),
        [9]
    );
    assert_eq!(
        fs::read(temporary.path().join("managed/TFT/result.bin")).unwrap(),
        [shared.as_slice(), new].concat()
    );
}

#[test]
fn damaged_deferred_clone_falls_back_to_verified_reconstruction() {
    let temporary = TempDir::new().unwrap();
    let stable = vec![0xA1; 16 * 1024 * 1024];
    let relative = "TFT/content.bin";
    let (old, bundles) = release_fixture(
        &temporary,
        0x10,
        "rls-1.0.0.0",
        vec![(relative, vec![(&stable, 7), (b"old", 8)])],
    );
    reconcile(
        &old,
        &TrackingSource {
            bundles,
            calls: Mutex::new(Vec::new()),
        },
        &Space(u64::MAX),
    )
    .unwrap();
    let active = temporary.path().join("managed").join(relative);
    fs::OpenOptions::new()
        .write(true)
        .open(&active)
        .unwrap()
        .write_all(&[0xB2])
        .unwrap();

    let (target, bundles) = release_fixture(
        &temporary,
        0x11,
        "rls-2.0.0.0",
        vec![(relative, vec![(&stable, 7), (b"new", 9)])],
    );
    let preview = target.plan(&CancellationToken::new()).unwrap();
    assert_eq!(
        preview.download_bytes,
        (bundles[&7].len() + bundles[&9].len() - 2 * 36) as u64
    );
    let source = TrackingSource {
        bundles,
        calls: Mutex::new(Vec::new()),
    };
    let failed = CorruptFallback {
        source: &source,
        active: &active,
    };
    assert_eq!(
        reconcile(&target, &failed, &Space(u64::MAX))
            .unwrap_err()
            .classification(),
        FailureCode::RetryableNetwork
    );
    let old_after_failure = fs::read(&active).unwrap();
    assert_eq!(old_after_failure[0], 0xB2);
    assert!(old_after_failure.ends_with(b"old"));
    assert!(
        !temporary
            .path()
            .join(".managed.tft-launcher-transaction.json")
            .exists()
    );

    reconcile(&target, &source, &Space(u64::MAX)).unwrap();
    assert_eq!(
        fs::read(active).unwrap(),
        [stable.as_slice(), b"new"].concat()
    );
    assert!(source.calls.lock().unwrap().iter().any(|call| call.0 == 7));
}

struct CorruptFallback<'a> {
    source: &'a TrackingSource,
    active: &'a Path,
}

impl ContentSource for CorruptFallback<'_> {
    fn read_bundle_range(
        &self,
        bundle_id: u64,
        start: u64,
        end: u64,
        sink: &mut dyn Write,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<RangeResponse, LauncherError> {
        if bundle_id == 7 {
            let bytes = fs::read(self.active).unwrap();
            assert_eq!(bytes[0], 0xB2);
            assert!(bytes.ends_with(b"old"));
            return Err(LauncherError::of(FailureCode::RetryableNetwork));
        }
        self.source
            .read_bundle_range(bundle_id, start, end, sink, cancellation, progress)
    }
}

#[test]
fn generated_zero_chunks_avoid_bundle_and_repair_a_damaged_file() {
    let temporary = TempDir::new().unwrap();
    let zeros = [0u8; 1024];
    let content = b"nonzero middle";
    let (target, bundles) = release_fixture(
        &temporary,
        0x10,
        "rls-1.0.0.0",
        vec![(
            "TFT/content.bin",
            vec![(&zeros, 7), (content, 9), (&zeros, 7)],
        )],
    );
    let source = TrackingSource {
        bundles,
        calls: Mutex::new(Vec::new()),
    };
    let expected = [zeros.as_slice(), content, &zeros].concat();
    let path = temporary.path().join("managed/TFT/content.bin");
    reconcile(&target, &source, &Space(u64::MAX)).unwrap();
    assert_eq!(
        source
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|call| call.0)
            .collect::<Vec<_>>(),
        [9]
    );
    assert_eq!(fs::read(&path).unwrap(), expected);
    source.calls.lock().unwrap().clear();
    let mut damaged = expected.clone();
    damaged[0] = 1;
    damaged[expected.len() - 1] = 1;
    fs::write(&path, damaged).unwrap();
    reconcile(&target, &source, &Space(u64::MAX)).unwrap();
    assert!(source.calls.lock().unwrap().is_empty());
    assert_eq!(fs::read(path).unwrap(), expected);
}

#[test]
fn range_downloads_use_more_than_one_and_at_most_four_workers() {
    let temporary = TempDir::new().unwrap();
    let contents = (0..6)
        .map(|index| vec![index as u8; 1024])
        .collect::<Vec<_>>();
    let files = contents
        .iter()
        .enumerate()
        .map(|(index, content)| {
            (
                format!("TFT/file{index}.bin"),
                vec![(content.as_slice(), 100 + index as u64)],
            )
        })
        .collect::<Vec<_>>();
    let (updater, bundles) = release_fixture(
        &temporary,
        0x20,
        "rls-3.0.0.0",
        files
            .iter()
            .map(|(path, pieces)| (path.as_str(), pieces.clone()))
            .collect(),
    );
    let source = ConcurrentSource {
        bundles,
        active: AtomicUsize::new(0),
        maximum: AtomicUsize::new(0),
    };
    reconcile(&updater, &source, &Space(u64::MAX)).unwrap();
    let maximum = source.maximum.load(Ordering::SeqCst);
    assert!(maximum > 1, "independent ranges should overlap");
    assert!(maximum <= 4, "worker bound exceeded: {maximum}");
}

#[test]
fn disk_and_exact_range_fail_before_promotion() {
    let temporary = TempDir::new().unwrap();
    let (updater, bundle, _) = fixture(&temporary);
    let source = MemorySource {
        bundle: bundle.clone(),
        calls: AtomicUsize::new(0),
        malformed_range: false,
    };
    assert_eq!(
        reconcile(&updater, &source, &Space(0)),
        Err(LauncherError::of(FailureCode::InsufficientSpace))
    );
    assert_eq!(source.calls.load(Ordering::SeqCst), 0);
    assert!(!temporary.path().join("managed").exists());

    let malformed = MemorySource {
        bundle,
        calls: AtomicUsize::new(0),
        malformed_range: true,
    };
    assert_eq!(
        reconcile(&updater, &malformed, &Space(u64::MAX)),
        Err(LauncherError::of(FailureCode::RetryableNetwork))
    );
    assert!(!temporary.path().join("managed").exists());
}

#[test]
fn corrupt_complete_range_fails_before_promotion_and_is_removed_for_retry() {
    let temporary = TempDir::new().unwrap();
    let (updater, bundle, content) = fixture(&temporary);
    let mut corrupt = bundle.clone();
    corrupt[0] ^= 1;
    let source = MemorySource {
        bundle: corrupt,
        calls: AtomicUsize::new(0),
        malformed_range: false,
    };
    assert_eq!(
        reconcile(&updater, &source, &Space(u64::MAX)),
        Err(LauncherError::of(FailureCode::UntrustedRelease))
    );
    assert!(!temporary.path().join("managed").exists());
    assert_eq!(
        fs::read_dir(temporary.path().join("cache"))
            .unwrap()
            .count(),
        0,
        "materialization must delete the corrupt complete range"
    );

    let good = MemorySource {
        bundle,
        calls: AtomicUsize::new(0),
        malformed_range: false,
    };
    reconcile(&updater, &good, &Space(u64::MAX)).unwrap();
    assert_eq!(
        fs::read(temporary.path().join("managed/TFT/content.bin")).unwrap(),
        content
    );
}

#[test]
fn schema_one_reuses_only_verified_same_path_positional_chunks() {
    let temporary = TempDir::new().unwrap();
    let (old, old_bundles) = release_fixture(
        &temporary,
        0x10,
        "rls-1.0.0.0",
        vec![(
            "TFT/content.bin",
            vec![(b"legacy unchanged", 7), (b"legacy old", 8)],
        )],
    );
    reconcile(
        &old,
        &TrackingSource {
            bundles: old_bundles,
            calls: Mutex::new(Vec::new()),
        },
        &Space(u64::MAX),
    )
    .unwrap();
    let state_path = temporary.path().join("managed/.tft-launcher-state.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    state["schema"] = serde_json::json!(1);
    state.as_object_mut().unwrap().remove("version_set");
    for file in state["managed_files"].as_array_mut().unwrap() {
        file.as_object_mut().unwrap().remove("chunk_sizes");
    }
    fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();

    let (target, bundles) = release_fixture(
        &temporary,
        0x11,
        "rls-2.0.0.0",
        vec![(
            "TFT/content.bin",
            vec![(b"legacy unchanged", 7), (b"legacy new", 9)],
        )],
    );
    let source = TrackingSource {
        bundles,
        calls: Mutex::new(Vec::new()),
    };
    reconcile(&target, &source, &Space(u64::MAX)).unwrap();
    assert_eq!(
        source
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|call| call.0)
            .collect::<Vec<_>>(),
        vec![9]
    );
}

#[test]
fn cancellation_is_observed_before_writes() {
    let temporary = TempDir::new().unwrap();
    let (updater, bundle, _) = fixture(&temporary);
    let source = MemorySource {
        bundle,
        calls: AtomicUsize::new(0),
        malformed_range: false,
    };
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    assert_eq!(
        updater.reconcile_with_space(&source, &Space(u64::MAX), &cancellation, &mut |_| {}, None),
        Err(LauncherError::of(FailureCode::Cancelled))
    );
    assert_eq!(source.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn validate_phase_recovery_restores_last_known_good() {
    let temporary = TempDir::new().unwrap();
    let (updater, bundle, content) = fixture(&temporary);
    let source = MemorySource {
        bundle,
        calls: AtomicUsize::new(0),
        malformed_range: false,
    };
    reconcile(&updater, &source, &Space(u64::MAX)).unwrap();

    let root = temporary.path().join("managed");
    let backup = temporary
        .path()
        .join(".managed.backup-11111111111111111111111111111111");
    let staging = temporary
        .path()
        .join(".managed.staging-22222222222222222222222222222222");
    fs::rename(&root, &backup).unwrap();
    fs::create_dir_all(root.join("TFT")).unwrap();
    fs::write(root.join("TFT/content.bin"), b"partial").unwrap();
    fs::write(
        temporary
            .path()
            .join(".managed.tft-launcher-transaction.json"),
        serde_json::to_vec(&serde_json::json!({
            "schema": 1,
            "phase": "validate",
            "staging": staging,
            "backup": backup,
            "generation": "22222222222222222222222222222222"
        }))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        reconcile(&updater, &source, &Space(u64::MAX))
            .unwrap()
            .classification,
        InstallationHealth::Current
    );
    assert_eq!(fs::read(root.join("TFT/content.bin")).unwrap(), content);
}

#[test]
fn promoted_stamp_drift_rolls_back_even_if_size_and_mtime_are_restored() {
    let temporary = TempDir::new().unwrap();
    let path = "TFT/content.bin";
    let (old, old_bundles) = release_fixture(
        &temporary,
        0x10,
        "rls-1.0.0.0",
        vec![(path, vec![(b"old", 7)])],
    );
    reconcile(
        &old,
        &TrackingSource {
            bundles: old_bundles,
            calls: Mutex::new(Vec::new()),
        },
        &Space(u64::MAX),
    )
    .unwrap();
    let (target, bundles) = release_fixture(
        &temporary,
        0x11,
        "rls-2.0.0.0",
        vec![(path, vec![(b"new", 9)])],
    );
    let source = TrackingSource {
        bundles,
        calls: Mutex::new(Vec::new()),
    };
    let active = temporary.path().join("managed").join(path);
    let mut modified = false;
    let result = target.reconcile_with_space(
        &source,
        &Space(u64::MAX),
        &CancellationToken::new(),
        &mut |event| {
            if event.stage == ProgressStage::Commit
                && event.completed == 3
                && event.total == Some(5)
            {
                assert_eq!(fs::read(&active).unwrap(), b"new");
                let file = fs::OpenOptions::new().write(true).open(&active).unwrap();
                let mtime = file.metadata().unwrap().modified().unwrap();
                (&file).write_all(b"bad").unwrap();
                // Unix ctime cannot be restored along with mtime.
                file.set_times(fs::FileTimes::new().set_modified(mtime))
                    .unwrap();
                assert_eq!(file.metadata().unwrap().modified().unwrap(), mtime);
                modified = true;
            }
        },
        None,
    );
    assert!(modified);
    assert_eq!(
        result,
        Err(LauncherError::of(FailureCode::UnresolvedTransaction))
    );
    assert_eq!(fs::read(active).unwrap(), b"old");
    assert!(
        !temporary
            .path()
            .join(".managed.tft-launcher-transaction.json")
            .exists()
    );
}

#[test]
fn committed_recovery_preserves_excluded_data_across_release_drift() {
    let temporary = TempDir::new().unwrap();
    let (old, old_bundles) = release_fixture(
        &temporary,
        0x10,
        "rls-1.0.0.0",
        vec![("TFT/content.bin", vec![(b"old", 7)])],
    );
    let old_source = TrackingSource {
        bundles: old_bundles,
        calls: Mutex::new(Vec::new()),
    };
    reconcile(&old, &old_source, &Space(u64::MAX)).unwrap();

    let root = temporary.path().join("managed");
    fs::create_dir_all(root.join("TFT/Saved")).unwrap();
    fs::write(root.join("TFT/Saved/settings.ini"), b"user").unwrap();
    let state: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join(".tft-launcher-state.json")).unwrap()).unwrap();
    fs::write(
        temporary
            .path()
            .join(".managed.tft-launcher-transaction.json"),
        serde_json::to_vec(&serde_json::json!({
            "schema": 2,
            "phase": "cleanup",
            "staging": temporary.path().join(".managed.staging-unused"),
            "backup": temporary.path().join(".managed.backup-unused"),
            "generation": state["generation"],
            "channel": "pbe",
            "version_set": "pbe-global"
        }))
        .unwrap(),
    )
    .unwrap();

    let (new, new_bundles) = release_fixture(
        &temporary,
        0x11,
        "rls-2.0.0.0",
        vec![("TFT/content.bin", vec![(b"new", 8)])],
    );
    let new_source = TrackingSource {
        bundles: new_bundles,
        calls: Mutex::new(Vec::new()),
    };
    assert_eq!(
        reconcile(&new, &new_source, &Space(u64::MAX))
            .unwrap()
            .classification,
        InstallationHealth::Current
    );
    assert_eq!(
        fs::read(root.join("TFT/Saved/settings.ini")).unwrap(),
        b"user"
    );
}

#[test]
fn reconcile_refuses_to_repurpose_another_live_region() {
    let temporary = TempDir::new().unwrap();
    let (br, br_bundles) = release_fixture_for(
        &temporary,
        ReleaseTrack::live(LiveRegion::Br1),
        0x10,
        "rls-1.0.0.0",
        vec![("TFT/content.bin", vec![(b"br", 7)])],
    );
    let br_source = TrackingSource {
        bundles: br_bundles,
        calls: Mutex::new(Vec::new()),
    };
    reconcile(&br, &br_source, &Space(u64::MAX)).unwrap();

    let root = temporary.path().join("managed");
    fs::create_dir_all(root.join("TFT/Saved")).unwrap();
    fs::write(root.join("TFT/Saved/settings.ini"), b"br-user").unwrap();
    let before = fs::read(root.join(".tft-launcher-state.json")).unwrap();

    let (na, na_bundles) = release_fixture_for(
        &temporary,
        ReleaseTrack::live(LiveRegion::Na1),
        0x11,
        "rls-2.0.0.0",
        vec![("TFT/content.bin", vec![(b"na", 8)])],
    );
    let na_source = TrackingSource {
        bundles: na_bundles,
        calls: Mutex::new(Vec::new()),
    };
    assert_eq!(
        na.plan(&CancellationToken::new()),
        Err(LauncherError::of(FailureCode::ForeignInstall))
    );
    assert_eq!(
        reconcile(&na, &na_source, &Space(u64::MAX)),
        Err(LauncherError::of(FailureCode::ForeignInstall))
    );
    assert_eq!(
        fs::read(root.join(".tft-launcher-state.json")).unwrap(),
        before
    );
    assert_eq!(
        fs::read(root.join("TFT/Saved/settings.ini")).unwrap(),
        b"br-user"
    );
}

#[test]
fn unknown_journal_fields_fail_closed() {
    let temporary = TempDir::new().unwrap();
    let (updater, bundle, _) = fixture(&temporary);
    let source = MemorySource {
        bundle,
        calls: AtomicUsize::new(0),
        malformed_range: false,
    };
    fs::write(
        temporary.path().join(".managed.tft-launcher-transaction.json"),
        br#"{"schema":1,"phase":"prepare","staging":"bad","backup":"bad","generation":"11111111111111111111111111111111","extra":true}"#,
    ).unwrap();
    assert_eq!(
        reconcile(&updater, &source, &Space(u64::MAX)),
        Err(LauncherError::of(FailureCode::UnresolvedTransaction))
    );
}

#[test]
fn ambiguous_or_older_release_transition_fails_closed() {
    let temporary = TempDir::new().unwrap();
    let (updater, bundle, _) = fixture(&temporary);
    let source = MemorySource {
        bundle,
        calls: AtomicUsize::new(0),
        malformed_range: false,
    };
    reconcile(&updater, &source, &Space(u64::MAX)).unwrap();
    let state_path = temporary.path().join("managed/.tft-launcher-state.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&fs::read(&state_path).unwrap()).unwrap();
    state["release_id"] = serde_json::json!("0000000000000020");
    state["release_version"] = serde_json::json!("rls-2.0.0.0");
    fs::write(state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    assert_eq!(
        reconcile(&updater, &source, &Space(u64::MAX)),
        Err(LauncherError::of(FailureCode::UntrustedRelease))
    );
}

#[test]
fn resumes_only_an_exact_partial_range() {
    let temporary = TempDir::new().unwrap();
    let (updater, bundle, _) = fixture(&temporary);
    fs::create_dir(temporary.path().join("cache")).unwrap();
    let range_len = bundle.len() - 36;
    let retained = range_len / 2;
    let range_name = format!("0000000000000007.{:016X}-{:016X}.range", 0, range_len - 1);
    fs::write(
        temporary
            .path()
            .join("cache")
            .join(format!("{range_name}.part")),
        &bundle[..retained],
    )
    .unwrap();
    assert_eq!(
        updater
            .plan(&CancellationToken::new())
            .unwrap()
            .download_bytes,
        (range_len - retained) as u64
    );
    let source = ResumeSource {
        bundle,
        observed_start: Mutex::new(None),
    };
    reconcile(&updater, &source, &Space(u64::MAX)).unwrap();
    assert_eq!(
        *source.observed_start.lock().unwrap(),
        Some(retained as u64)
    );
    assert_eq!(
        fs::read_dir(temporary.path().join("cache"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn stale_work_set_is_purged_by_the_next_mutating_reconcile() {
    let temporary = TempDir::new().unwrap();
    let (updater, bundle, _) = fixture(&temporary);
    fs::create_dir(temporary.path().join("cache")).unwrap();
    fs::write(
        temporary.path().join("cache/0000000000000099.bundle"),
        vec![0; 16],
    )
    .unwrap();
    fs::write(
        temporary
            .path()
            .join("cache/0000000000000099.0000000000000010-000000000000001F.range.part"),
        vec![0; 8],
    )
    .unwrap();
    fs::write(
        temporary
            .path()
            .join("cache/0000000000000007.0000000000000010-000000000000001F.range"),
        vec![0; 16],
    )
    .unwrap();
    let source = MemorySource {
        bundle,
        calls: AtomicUsize::new(0),
        malformed_range: false,
    };
    reconcile(&updater, &source, &Space(u64::MAX)).unwrap();
    assert_eq!(
        fs::read_dir(temporary.path().join("cache"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn a_noop_reconcile_leaves_the_work_set_untouched() {
    let temporary = TempDir::new().unwrap();
    let (updater, bundle, _) = fixture(&temporary);
    let source = MemorySource {
        bundle,
        calls: AtomicUsize::new(0),
        malformed_range: false,
    };
    reconcile(&updater, &source, &Space(u64::MAX)).unwrap();
    fs::write(
        temporary.path().join("cache/0000000000000099.bundle"),
        vec![0; 16],
    )
    .unwrap();
    let mut timings = spatula::updater::ReconcileTimings {
        acquisition: Duration::from_secs(99),
        ..Default::default()
    };
    assert_eq!(
        updater
            .reconcile_with_space(
                &source,
                &Space(u64::MAX),
                &CancellationToken::new(),
                &mut |_| {},
                Some(&mut timings),
            )
            .unwrap()
            .classification,
        InstallationHealth::Current
    );
    assert!(timings.plan > Duration::ZERO);
    assert_eq!(timings.acquisition, Duration::ZERO);
    assert_eq!(timings.total(), timings.plan);
    assert_eq!(
        fs::read_dir(temporary.path().join("cache"))
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn operating_system_root_lock_rejects_a_concurrent_reconcile() {
    let temporary = TempDir::new().unwrap();
    let (updater, bundle, _) = fixture(&temporary);
    let updater = Arc::new(updater);
    let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
    let blocking = Arc::new(BlockingSource {
        bundle: bundle.clone(),
        gate: gate.clone(),
    });
    let worker_updater = updater.clone();
    let worker = thread::spawn(move || reconcile(&worker_updater, &*blocking, &Space(u64::MAX)));
    let (lock, changed) = &*gate;
    let mut state = lock.lock().unwrap();
    while !state.0 {
        state = changed.wait(state).unwrap();
    }
    drop(state);
    let other = MemorySource {
        bundle,
        calls: AtomicUsize::new(0),
        malformed_range: false,
    };
    assert_eq!(
        reconcile(&updater, &other, &Space(u64::MAX)),
        Err(LauncherError::of(FailureCode::ProcessConflict))
    );
    let mut state = lock.lock().unwrap();
    state.1 = true;
    changed.notify_all();
    drop(state);
    assert_eq!(
        worker.join().unwrap().unwrap().classification,
        InstallationHealth::Current
    );
}

#[test]
fn aggregate_download_progress_is_monotonic_across_bundles() {
    let temporary = TempDir::new().unwrap();
    let (updater, bundles) = multi_fixture(&temporary);
    let source = MultiSource { bundles };
    let mut seen = Vec::new();
    updater
        .reconcile_with_space(
            &source,
            &Space(u64::MAX),
            &CancellationToken::new(),
            &mut |event| seen.push(event),
            None,
        )
        .unwrap();
    let downloads: Vec<OperationProgress> = seen
        .iter()
        .filter(|event| event.stage == ProgressStage::Download)
        .cloned()
        .collect();
    assert!(
        downloads.len() >= 3,
        "expected aggregate transfer events for both bundles, got {}",
        downloads.len()
    );
    let total = downloads[0].total.unwrap();
    let mut previous = 0;
    for event in &downloads {
        assert_eq!(event.total, Some(total));
        assert!(
            event.completed >= previous,
            "download progress regressed: {previous} -> {}",
            event.completed
        );
        previous = event.completed;
    }
    assert_eq!(
        previous, total,
        "aggregate download progress must end at the full band"
    );
}

#[test]
fn cancelled_during_transfer_preserves_resumable_partial() {
    let temporary = TempDir::new().unwrap();
    let content: Vec<u8> = (0..200 * 1024)
        .scan(0x1234_5678_u32, |state, _| {
            *state ^= *state << 13;
            *state ^= *state >> 17;
            *state ^= *state << 5;
            Some(*state as u8)
        })
        .collect();
    let (updater, bundle, _) = fixture_with_content(&temporary, &content);
    let source = SlowChunkingSource {
        bundle: bundle.clone(),
    };
    let token = CancellationToken::new();
    let token_for_callback = token.clone();
    let result = updater.reconcile_with_space(
        &source,
        &Space(u64::MAX),
        &token,
        &mut |event| {
            if event.stage == ProgressStage::Download && event.completed > 0 {
                token_for_callback.cancel();
            }
        },
        None,
    );
    assert_eq!(result, Err(LauncherError::of(FailureCode::Cancelled)));
    let range_len = bundle.len() - 36;
    let partial = temporary.path().join(format!(
        "cache/0000000000000007.{:016X}-{:016X}.range.part",
        0,
        range_len - 1
    ));
    let retained = fs::metadata(&partial).unwrap().len();
    assert!(retained > 0 && retained < range_len as u64);
    assert!(
        !temporary
            .path()
            .join(format!(
                "cache/0000000000000007.{:016X}-{:016X}.range",
                0,
                range_len - 1
            ))
            .exists(),
        "the partial must not have been promoted after cancellation"
    );
    let report = reconcile(&updater, &source, &Space(u64::MAX)).unwrap();
    assert_eq!(report.classification, InstallationHealth::Current);
}

#[test]
fn cancelled_plan_preserves_cached_bundle() {
    let temporary = TempDir::new().unwrap();
    let (updater, rbun, _) = fixture(&temporary);
    let source = MemorySource {
        bundle: rbun.clone(),
        calls: AtomicUsize::new(0),
        malformed_range: false,
    };
    reconcile(&updater, &source, &Space(u64::MAX)).unwrap();
    fs::remove_file(temporary.path().join("managed/TFT/content.bin")).unwrap();
    let cached = temporary.path().join("cache/0000000000000007.bundle");
    fs::write(&cached, rbun).unwrap();
    let token = CancellationToken::new();
    token.cancel();
    assert_eq!(
        updater.plan(&token),
        Err(LauncherError::of(FailureCode::Cancelled))
    );
    assert!(
        cached.is_file(),
        "a cancelled cache validation must not delete the finished bundle"
    );
    assert!(
        !temporary
            .path()
            .join("cache/0000000000000007.bundle.part")
            .exists(),
        "no partial must be left behind"
    );
}

#[test]
fn streaming_giant_file_window_preserves_order_and_monotonic_stages() {
    let temporary = TempDir::new().unwrap();
    let chunk_size = 128 * 1024usize;
    let giant_chunks = 130usize; // 16.25 MiB (> 16 MiB) and > 128 chunks -> triggers GiantFileState
    let mut bundles_map: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
    let mut bundle_defs = Vec::new();
    let mut chunks_map = BTreeMap::new();
    let mut giant_chunk_ids = Vec::with_capacity(giant_chunks);
    let mut expected_giant = Vec::with_capacity(giant_chunks * chunk_size);

    // Spread giant-file chunks across 3 separate bundles so the sliding window unlocks
    // across multiple concurrent range downloads.
    let per_bundle = giant_chunks.div_ceil(3);
    for b_idx in 0..3usize {
        let bundle_id = 0x101 + b_idx as u64;
        let start_chunk = b_idx * per_bundle;
        let end_chunk = ((b_idx + 1) * per_bundle).min(giant_chunks);
        let mut rbun = Vec::new();
        let mut b_chunks = Vec::new();
        let mut toc = Vec::new();
        for c_idx in start_chunk..end_chunk {
            let mut raw = vec![(c_idx & 0xFF) as u8; chunk_size];
            raw[..8].copy_from_slice(&(c_idx as u64).to_le_bytes());
            expected_giant.extend_from_slice(&raw);
            let id = u64::from_le_bytes(blake3::hash(&raw).as_bytes()[..8].try_into().unwrap());
            let compressed = zstd::bulk::compress(&raw, 1).unwrap();
            let offset = rbun.len() as u64;
            rbun.extend_from_slice(&compressed);
            let record = RmanChunk {
                id,
                bundle_id,
                offset,
                compressed_size: compressed.len() as u32,
                uncompressed_size: chunk_size as u32,
            };
            toc.extend(record.id.to_le_bytes());
            toc.extend(record.uncompressed_size.to_le_bytes());
            toc.extend(record.compressed_size.to_le_bytes());
            chunks_map.insert(id, record);
            b_chunks.push(record);
            giant_chunk_ids.push(id);
        }
        let count = b_chunks.len() as u32;
        rbun.extend_from_slice(&toc);
        rbun.extend(bundle_id.to_le_bytes());
        rbun.extend(count.to_le_bytes());
        rbun.extend(1u32.to_le_bytes());
        rbun.extend(b"RBUN");
        bundles_map.insert(bundle_id, rbun);
        bundle_defs.push(Bundle {
            id: bundle_id,
            chunks: b_chunks,
        });
    }

    let small_content = b"small-companion-file-for-streaming-pipeline".to_vec();
    let (small_chunk, small_bundle, small_rbun) = build_bundle(&small_content, 0x104);
    bundles_map.insert(0x104, small_rbun);
    bundle_defs.push(small_bundle);
    chunks_map.insert(small_chunk.id, small_chunk);

    let manifest = AuthenticatedManifest {
        version: [2, 1],
        id: 0x99,
        sha256: "9".repeat(64),
        bundles: bundle_defs,
        chunks: chunks_map,
        flags: BTreeMap::from([(1, "en_US".to_string())]),
        files: vec![
            ManifestFile {
                path: "TFT/giant.ucas".to_string(),
                chunk_ids: giant_chunk_ids,
                flags: BTreeSet::new(),
                link: None,
            },
            ManifestFile {
                path: "TFT/small.bin".to_string(),
                chunk_ids: vec![small_chunk.id],
                flags: BTreeSet::new(),
                link: None,
            },
        ],
    };
    let release = Release {
        manifest_url: "fixture-giant".to_string(),
        manifest_id: 0x99,
        version: "rls-19.2.0.1".to_string(),
    };
    let paths = LauncherPaths::new(
        temporary.path().join("managed"),
        temporary.path().join("cache"),
        temporary.path().join("verification.sqlite3"),
    )
    .unwrap();
    let updater = Updater::from_authenticated(paths, &release, manifest, "en_US", &[]).unwrap();
    let source = MultiSource {
        bundles: bundles_map,
    };

    let stage_rank = |stage: ProgressStage| -> u8 {
        match stage {
            ProgressStage::Inspect => 0,
            ProgressStage::Download => 1,
            ProgressStage::Materialize => 2,
            ProgressStage::Verify => 3,
            ProgressStage::Commit => 4,
            _ => 5,
        }
    };
    let mut prev_rank = 0u8;
    let mut saw_download = false;
    let mut saw_materialize = false;
    let report = updater
        .reconcile_with_space(
            &source,
            &Space(u64::MAX),
            &CancellationToken::new(),
            &mut |event| {
                let rank = stage_rank(event.stage);
                assert!(
                    rank >= prev_rank,
                    "progress stage regressed: rank {prev_rank} -> {rank} ({:?})",
                    event.stage
                );
                prev_rank = rank;
                if event.stage == ProgressStage::Download {
                    saw_download = true;
                }
                if event.stage == ProgressStage::Materialize {
                    saw_materialize = true;
                }
            },
            None,
        )
        .unwrap();
    assert_eq!(report.classification, InstallationHealth::Current);
    assert!(saw_download);
    assert!(saw_materialize);
    assert_eq!(
        fs::read(temporary.path().join("managed/TFT/giant.ucas")).unwrap(),
        expected_giant
    );
    assert_eq!(
        fs::read(temporary.path().join("managed/TFT/small.bin")).unwrap(),
        small_content
    );
    assert!(
        !temporary
            .path()
            .join("managed/TFT/giant.ucas.spatula-part")
            .exists()
    );
}
