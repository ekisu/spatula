use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tempfile::TempDir;

use spatula::channel::ReleaseTrack;
use spatula::config::LauncherPaths;
use spatula::error::{FailureCode, LauncherError};
use spatula::operation::{CancellationToken, OperationProgress};
use spatula::services::{HttpTimeouts, UreqSource};
use spatula::updater::{
    AuthenticatedManifest, Bundle, ContentSource, InstallationHealth, ManifestFile, PinnedRmanKey,
    RangeResponse, ReconcileTimings, Release, RmanChunk, SpaceProbe, Updater, parse_rman,
    select_target,
};

struct UnlimitedSpace;

impl SpaceProbe for UnlimitedSpace {
    fn available(&self, _path: &Path) -> Result<u64, LauncherError> {
        Ok(u64::MAX / 2)
    }
    fn same_volume(&self, _left: &Path, _right: &Path) -> Result<bool, LauncherError> {
        Ok(true)
    }
}

use std::sync::Mutex;

struct BandwidthPacer {
    bytes_per_sec: f64,
    next_slot: Mutex<Instant>,
}

impl BandwidthPacer {
    fn new(mbps: f64) -> Self {
        Self {
            bytes_per_sec: mbps * 125_000.0,
            next_slot: Mutex::new(Instant::now()),
        }
    }

    fn reset(&self) {
        *self.next_slot.lock().unwrap() = Instant::now();
    }

    fn pace(&self, bytes: usize) {
        let dur = Duration::from_secs_f64(bytes as f64 / self.bytes_per_sec);
        let target = {
            let mut slot = self.next_slot.lock().unwrap();
            let now = Instant::now();
            let t = (*slot).max(now) + dur;
            *slot = t;
            t
        };
        if let Some(wait) = target.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
    }
}

/// Caching ContentSource backed by Riot's real CDN (`UreqSource`).
/// First run fetches authentic RBUN byte ranges from `teamfighttactics.secure.dyn.riotcdn.net`
/// and stores them under `cache_dir`; subsequent runs replay the exact real Riot bytes
/// with zero CDN variance while exercising the full updater pipeline end-to-end.
struct CachingRiotSource {
    cache_dir: PathBuf,
    live: Option<UreqSource>,
    pacer: Option<BandwidthPacer>,
    bytes_served: AtomicU64,
    ranges_served: AtomicU64,
    cache_hits: AtomicU64,
    cache_misses: AtomicU64,
}

impl CachingRiotSource {
    fn new(cache_dir: PathBuf, allow_live: bool, dl_mbps: f64) -> Self {
        fs::create_dir_all(&cache_dir).unwrap();
        let live = allow_live.then(|| UreqSource::new(HttpTimeouts::default()).unwrap());
        let pacer = (dl_mbps > 0.0).then(|| BandwidthPacer::new(dl_mbps));
        Self {
            cache_dir,
            live,
            pacer,
            bytes_served: AtomicU64::new(0),
            ranges_served: AtomicU64::new(0),
            cache_hits: AtomicU64::new(0),
            cache_misses: AtomicU64::new(0),
        }
    }

    fn reset_counters(&self) {
        self.bytes_served.store(0, Ordering::Relaxed);
        self.ranges_served.store(0, Ordering::Relaxed);
        self.cache_hits.store(0, Ordering::Relaxed);
        self.cache_misses.store(0, Ordering::Relaxed);
        if let Some(pacer) = &self.pacer {
            pacer.reset();
        }
    }

    fn stats(&self) -> (u64, u64, u64, u64) {
        (
            self.bytes_served.load(Ordering::Relaxed),
            self.ranges_served.load(Ordering::Relaxed),
            self.cache_hits.load(Ordering::Relaxed),
            self.cache_misses.load(Ordering::Relaxed),
        )
    }

    fn cache_paths(&self, bundle_id: u64, start: u64, end: u64) -> (PathBuf, PathBuf) {
        let base = format!("{bundle_id:016X}.{start:016X}-{end:016X}");
        (
            self.cache_dir.join(format!("{base}.bin")),
            self.cache_dir.join(format!("{base}.total")),
        )
    }
}

impl ContentSource for CachingRiotSource {
    fn read_bundle_range(
        &self,
        bundle_id: u64,
        start: u64,
        end: u64,
        sink: &mut dyn Write,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<RangeResponse, LauncherError> {
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        let expected_len = end - start + 1;
        let (data_path, total_path) = self.cache_paths(bundle_id, start, end);
        if data_path.is_file()
            && total_path.is_file()
            && let (Ok(meta), Ok(total_str)) =
                (fs::metadata(&data_path), fs::read_to_string(&total_path))
            && meta.len() == expected_len
            && let Ok(total) = total_str.trim().parse::<u64>()
        {
            let mut f =
                File::open(&data_path).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                if cancellation.is_cancelled() {
                    return Err(LauncherError::of(FailureCode::Cancelled));
                }
                let n = f
                    .read(&mut buf)
                    .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
                if n == 0 {
                    break;
                }
                if let Some(pacer) = &self.pacer {
                    pacer.pace(n);
                }
                sink.write_all(&buf[..n])
                    .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            }
            self.bytes_served.fetch_add(expected_len, Ordering::Relaxed);
            self.ranges_served.fetch_add(1, Ordering::Relaxed);
            self.cache_hits.fetch_add(1, Ordering::Relaxed);
            return Ok(RangeResponse { start, end, total });
        }
        let live = self
            .live
            .as_ref()
            .ok_or(LauncherError::of(FailureCode::RetryableNetwork))?;
        let mut buf = Vec::with_capacity(usize::try_from(expected_len).unwrap_or(0));
        let resp =
            live.read_bundle_range(bundle_id, start, end, &mut buf, cancellation, progress)?;
        let tmp = data_path.with_extension("bin.tmp");
        fs::write(&tmp, &buf).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        fs::rename(&tmp, &data_path).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        fs::write(&total_path, resp.total.to_string())
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        sink.write_all(&buf)
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        self.bytes_served.fetch_add(expected_len, Ordering::Relaxed);
        self.ranges_served.fetch_add(1, Ordering::Relaxed);
        self.cache_misses.fetch_add(1, Ordering::Relaxed);
        Ok(resp)
    }
}

fn load_real_manifest(dir: &Path, id_hex: &str, version: &str) -> (Release, AuthenticatedManifest) {
    let bytes = fs::read(dir.join(format!("{id_hex}.manifest"))).expect("read manifest");
    let key = PinnedRmanKey::load().expect("pinned Riot RSA key");
    let manifest = parse_rman(&bytes, &key).expect("authenticate & parse real Riot RMAN");
    let release = Release {
        manifest_url: format!(
            "https://teamfighttactics.secure.dyn.riotcdn.net/channels/public/releases/{id_hex}.manifest"
        ),
        manifest_id: manifest.id,
        version: version.to_string(),
    };
    (release, manifest)
}

/// Keep all 166 real Riot PBE files (<= 2 GB) AND take a real contiguous chunk prefix of
/// `pakchunk1-WindowsClient.ucas` (first `ucas_max_chunks` real chunks, ~200-350 MB of authentic
/// Riot small chunks + zero chunks) so trials exercise the full 167-file real Riot tree including
/// the >=16 MiB `.ucas` clone/defer path while fitting fast 5-sample hillclimb runs.
fn slice_real_manifest(
    manifest: &AuthenticatedManifest,
    ucas_max_chunks: Option<usize>,
) -> AuthenticatedManifest {
    let Some(max_chunks) = ucas_max_chunks else {
        return manifest.clone();
    };
    let mut kept_files = Vec::with_capacity(manifest.files.len());
    let mut kept_chunk_ids = BTreeSet::new();
    for f in &manifest.files {
        let mut mf = f.clone();
        if mf.chunk_ids.len() > max_chunks {
            mf.chunk_ids.truncate(max_chunks);
        }
        kept_chunk_ids.extend(mf.chunk_ids.iter().copied());
        kept_files.push(mf);
    }
    let chunks: BTreeMap<u64, RmanChunk> = manifest
        .chunks
        .iter()
        .filter(|(id, _)| kept_chunk_ids.contains(id))
        .map(|(&id, &c)| (id, c))
        .collect();
    let kept_bundles: BTreeSet<u64> = chunks.values().map(|c| c.bundle_id).collect();
    let bundles: Vec<Bundle> = manifest
        .bundles
        .iter()
        .filter(|b| kept_bundles.contains(&b.id))
        .cloned()
        .collect();
    AuthenticatedManifest {
        version: manifest.version,
        id: manifest.id,
        sha256: manifest.sha256.clone(),
        bundles,
        chunks,
        flags: manifest.flags.clone(),
        files: kept_files,
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir_recursive(&from, &to);
        } else {
            fs::copy(&from, &to).unwrap();
        }
    }
}

fn inventory_digest(root: &Path, files: &[ManifestFile]) -> (String, usize, u64) {
    let mut entries = Vec::with_capacity(files.len());
    let mut total_bytes = 0u64;
    let mut buf = vec![0u8; 256 * 1024];
    for mf in files {
        let mut file = File::open(root.join(&mf.path)).unwrap();
        let mut hasher = Sha256::new();
        loop {
            let n = file.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            total_bytes += n as u64;
            hasher.update(&buf[..n]);
        }
        entries.push((mf.path.as_str(), hasher.finalize().to_vec()));
    }
    let agg = Sha256::digest(serde_json::to_vec(&entries).unwrap());
    (format!("{agg:x}"), entries.len(), total_bytes)
}

fn median_ms(values: &[Duration]) -> f64 {
    let mut sorted: Vec<u128> = values.iter().map(Duration::as_micros).collect();
    sorted.sort_unstable();
    let mid = sorted.len() / 2;
    let us = if sorted.len() % 2 == 1 {
        sorted[mid] as f64
    } else {
        (sorted[mid - 1] + sorted[mid]) as f64 / 2.0
    };
    us / 1000.0
}

fn min_max_ms(values: &[Duration]) -> (f64, f64) {
    let min = values.iter().map(Duration::as_micros).min().unwrap_or(0) as f64 / 1000.0;
    let max = values.iter().map(Duration::as_micros).max().unwrap_or(0) as f64 / 1000.0;
    (min, max)
}

#[test]
#[ignore = "real Riot PBE multi-scenario benchmark using authentic signed RMANs and Riot CDN bundles"]
fn real_riot_pbe_benchmark() {
    let manifest_dir =
        PathBuf::from(std::env::var("SPATULA_MANIFEST_DIR").expect("set SPATULA_MANIFEST_DIR"));
    let data_dir =
        PathBuf::from(std::env::var("SPATULA_REAL_BENCH_DIR").expect("set SPATULA_REAL_BENCH_DIR"));
    let samples = std::env::var("SPATULA_BENCH_SAMPLES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(5);
    let filter = std::env::var("SPATULA_BENCH_SCENARIO").unwrap_or_else(|_| "all".to_string());
    let allow_live = std::env::var("SPATULA_ALLOW_LIVE_CDN").as_deref() != Ok("0");
    let dl_mbps = std::env::var("SPATULA_BENCH_DL_MBPS")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(0.0);
    let run_it = |name: &str| filter == "all" || filter.split(',').any(|s| s == name);

    fs::create_dir_all(&data_dir).unwrap();
    let cache_dir = data_dir.join("riot-range-cache");
    let source = CachingRiotSource::new(cache_dir, allow_live, dl_mbps);

    // 25,000 real chunks from `pakchunk1-WindowsClient.ucas` + all 166 other real PBE files.
    let ucas_slice = Some(25_000usize);

    let run_real_scenario = |name: &str,
                             old_spec: Option<(&str, &str)>,
                             new_spec: (&str, &str),
                             corrupt_ucas_and_pak: bool,
                             slice: Option<usize>|
     -> f64 {
        let (new_id, new_ver) = new_spec;
        let (new_rel, new_man_full) = load_real_manifest(&manifest_dir, new_id, new_ver);
        let target_man = slice_real_manifest(&new_man_full, slice);
        let target_t = select_target(&new_rel, &target_man, "en_US", &[]).unwrap();
        let target_files: Vec<ManifestFile> = {
            let set: BTreeSet<String> = target_t.files.iter().map(|f| f.path.clone()).collect();
            target_man
                .files
                .iter()
                .filter(|f| set.contains(&f.path))
                .cloned()
                .collect()
        };

        let template_root = data_dir.join(format!("template-{name}"));
        let template_marker = data_dir.join(format!("template-{name}.ready"));
        if let Some((old_id, old_ver)) = old_spec
            && !template_marker.exists()
        {
            if template_root.exists() {
                fs::remove_dir_all(&template_root).unwrap();
            }
            let (old_rel, old_man_full) = load_real_manifest(&manifest_dir, old_id, old_ver);
            let old_man = slice_real_manifest(&old_man_full, slice);
            let setup_tmp = TempDir::new_in(&data_dir).unwrap();
            let paths = LauncherPaths::new(
                &template_root,
                setup_tmp.path().join("cache"),
                setup_tmp.path().join("verification.sqlite3"),
            )
            .unwrap();
            let updater = Updater::from_authenticated_for(
                paths,
                ReleaseTrack::pbe(),
                &old_rel,
                old_man,
                "en_US",
                &[],
            )
            .unwrap();
            let h = updater
                .reconcile_with_space(
                    &source,
                    &UnlimitedSpace,
                    &CancellationToken::new(),
                    &mut |_| {},
                    None,
                )
                .unwrap();
            assert_eq!(h.classification, InstallationHealth::Current);
            if corrupt_ucas_and_pak {
                // Corrupt 1 byte in the 2nd largest file and 1 byte in .ucas
                let mut by_size: Vec<_> =
                    target_t.files.iter().map(|f| (f.size(), &f.path)).collect();
                by_size.sort_by_key(|a| std::cmp::Reverse(a.0));
                for (_, rel) in by_size.iter().take(2) {
                    let p = template_root.join(rel);
                    let mut f = fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open(&p)
                        .unwrap();
                    f.seek(SeekFrom::Start(4096)).unwrap();
                    let mut b = [0u8; 1];
                    f.read_exact(&mut b).unwrap();
                    b[0] ^= 0xFF;
                    f.seek(SeekFrom::Start(4096)).unwrap();
                    f.write_all(&b).unwrap();
                }
            }
            fs::write(&template_marker, "ok").unwrap();
        }

        let mut totals = Vec::with_capacity(samples);
        let mut t_plan = Vec::with_capacity(samples);
        let mut t_acq = Vec::with_capacity(samples);
        let mut t_mat = Vec::with_capacity(samples);
        let mut t_sver = Vec::with_capacity(samples);
        let mut t_flush = Vec::with_capacity(samples);
        let mut t_prom = Vec::with_capacity(samples);
        let mut t_dver = Vec::with_capacity(samples);
        let mut t_cln = Vec::with_capacity(samples);
        let mut t_other = Vec::with_capacity(samples);
        let mut expected_inv: Option<(String, usize, u64)> = None;
        let mut dl_bytes = 0u64;
        let mut ranges_served = 0u64;
        let mut hits = 0u64;
        let mut misses = 0u64;

        // 1 warmup (populates riot-range-cache if cold) + N timed samples
        for run_idx in 0..=samples {
            let trial = TempDir::new_in(&data_dir).unwrap();
            let trial_root = trial.path().join("managed");
            if old_spec.is_some() {
                copy_dir_recursive(&template_root, &trial_root);
            }
            let paths = LauncherPaths::new(
                &trial_root,
                trial.path().join("cache"),
                trial.path().join("verification.sqlite3"),
            )
            .unwrap();
            let updater = Updater::from_authenticated_for(
                paths,
                ReleaseTrack::pbe(),
                &new_rel,
                target_man.clone(),
                "en_US",
                &[],
            )
            .unwrap();
            source.reset_counters();
            let mut timings = ReconcileTimings::default();
            let started = Instant::now();
            let health = updater
                .reconcile_with_space(
                    &source,
                    &UnlimitedSpace,
                    &CancellationToken::new(),
                    &mut |_| {},
                    Some(&mut timings),
                )
                .expect("reconcile succeeded");
            let elapsed = started.elapsed();
            assert_eq!(health.classification, InstallationHealth::Current);
            if run_idx == 0 || run_idx == samples {
                let deep = updater
                    .verify(&CancellationToken::new(), &mut |_| {})
                    .unwrap();
                assert_eq!(deep.classification, InstallationHealth::Current);
                let inv = inventory_digest(&trial_root, &target_files);
                if let Some(prev) = &expected_inv {
                    assert_eq!(&inv, prev, "inventory drift across runs");
                }
                expected_inv = Some(inv);
            }
            if run_idx > 0 {
                let other = elapsed.saturating_sub(timings.total());
                totals.push(elapsed);
                t_plan.push(timings.plan);
                t_acq.push(timings.acquisition);
                t_mat.push(timings.materialize);
                t_sver.push(timings.staged_verify);
                t_flush.push(timings.flush);
                t_prom.push(timings.promote);
                t_dver.push(timings.deep_verify);
                t_cln.push(timings.cleanup);
                t_other.push(other);
                let s = source.stats();
                dl_bytes = s.0;
                ranges_served = s.1;
                hits = s.2;
                misses = s.3;
            }
        }

        let med = median_ms(&totals);
        let (min, max) = min_max_ms(&totals);
        let (inv_hash, fcount, bytes) = expected_inv.unwrap();
        let chunks: usize = target_files.iter().map(|f| f.chunk_ids.len()).sum();
        println!(
            "REAL_BENCH scenario={:<22} samples={} errors=0 median_ms={:9.2} range=[{:8.2}, {:8.2}] | plan={:7.2} acq={:7.2} mat={:7.2} sver={:7.2} flush={:6.2} prom={:5.2} dver={:6.2} cln={:6.2} other={:6.2} | files={} bytes={} chunks={} dl_bytes={} ranges={} cache={}/{} inv={}",
            name,
            samples,
            med,
            min,
            max,
            median_ms(&t_plan),
            median_ms(&t_acq),
            median_ms(&t_mat),
            median_ms(&t_sver),
            median_ms(&t_flush),
            median_ms(&t_prom),
            median_ms(&t_dver),
            median_ms(&t_cln),
            median_ms(&t_other),
            fcount,
            bytes,
            chunks,
            dl_bytes,
            ranges_served,
            hits,
            hits + misses,
            &inv_hash[..12],
        );
        med
    };

    let mut primary = 0.0;
    let mut sum = 0.0;

    // 1. PRIMARY: Real daily adjacent PBE update (6068043 -> 6071776), 167 real files incl. 25k .ucas chunks
    if run_it("real_pbe_daily") {
        let med = run_real_scenario(
            "real_pbe_daily",
            Some(("6EAB6A050DBC524C", "rls-19.2.0.6068043.Set19.Shipping.pbe")),
            ("1F7D2775A1B93047", "rls-19.2.0.6071776.Set19.Shipping.pbe"),
            false,
            ucas_slice,
        );
        primary = med;
        sum += med;
    }

    // 2. Real heavy PBE update (6078549 -> 6089164), heavy .ucas + binary delta
    if run_it("real_pbe_heavy") {
        sum += run_real_scenario(
            "real_pbe_heavy",
            Some(("DA196BFF5E5DE19F", "rls-19.2.0.6078549.Set19.Shipping.pbe")),
            ("FFCA123B04970C5C", "rls-19.2.0.6089164.Set19.Shipping.pbe"),
            false,
            ucas_slice,
        );
    }

    // 3. Real clean install (empty -> 6089164), 167 real files incl. 25k .ucas chunks
    if run_it("real_pbe_clean") {
        sum += run_real_scenario(
            "real_pbe_clean",
            None,
            ("FFCA123B04970C5C", "rls-19.2.0.6089164.Set19.Shipping.pbe"),
            false,
            ucas_slice,
        );
    }

    // 4. Real repair of damaged real PBE install (6089164 with 2 corrupted files incl. .ucas)
    if run_it("real_pbe_repair") {
        sum += run_real_scenario(
            "real_pbe_repair",
            Some(("FFCA123B04970C5C", "rls-19.2.0.6089164.Set19.Shipping.pbe")),
            ("FFCA123B04970C5C", "rls-19.2.0.6089164.Set19.Shipping.pbe"),
            true,
            ucas_slice,
        );
    }

    // 5. Real Quick & Deep verify on current real PBE install (6089164, 167 real files)
    if run_it("real_pbe_verify") {
        let (rel, man_full) = load_real_manifest(
            &manifest_dir,
            "FFCA123B04970C5C",
            "rls-19.2.0.6089164.Set19.Shipping.pbe",
        );
        let man = slice_real_manifest(&man_full, ucas_slice);
        let target = select_target(&rel, &man, "en_US", &[]).unwrap();
        let template_root = data_dir.join("template-real_pbe_verify");
        let template_marker = data_dir.join("template-real_pbe_verify.ready");
        let paths = LauncherPaths::new(
            &template_root,
            data_dir.join("verify-cache"),
            data_dir.join("verify.sqlite3"),
        )
        .unwrap();
        let updater =
            Updater::from_authenticated_for(paths, ReleaseTrack::pbe(), &rel, man, "en_US", &[])
                .unwrap();
        if !template_marker.exists() {
            let h = updater
                .reconcile_with_space(
                    &source,
                    &UnlimitedSpace,
                    &CancellationToken::new(),
                    &mut |_| {},
                    None,
                )
                .unwrap();
            assert_eq!(h.classification, InstallationHealth::Current);
            fs::write(&template_marker, "ok").unwrap();
        }
        let mut quick = Vec::with_capacity(samples);
        let mut deep = Vec::with_capacity(samples);
        for run_idx in 0..=samples {
            let s = Instant::now();
            assert_eq!(
                updater
                    .inspect(&CancellationToken::new(), &mut |_| {})
                    .unwrap()
                    .classification,
                InstallationHealth::Current
            );
            let qe = s.elapsed();
            let s = Instant::now();
            assert_eq!(
                updater
                    .verify(&CancellationToken::new(), &mut |_| {})
                    .unwrap()
                    .classification,
                InstallationHealth::Current
            );
            let de = s.elapsed();
            if run_idx > 0 {
                quick.push(qe);
                deep.push(de);
            }
        }
        let q_med = median_ms(&quick);
        let (q_min, q_max) = min_max_ms(&quick);
        let d_med = median_ms(&deep);
        let (d_min, d_max) = min_max_ms(&deep);
        let chunks: usize = target.files.iter().map(|f| f.chunks.len()).sum();
        println!(
            "REAL_BENCH scenario={:<22} samples={} errors=0 median_ms={:9.2} range=[{:8.2}, {:8.2}] | files={} bytes={} chunks={}",
            "real_pbe_verify_quick",
            samples,
            q_med,
            q_min,
            q_max,
            target.files.len(),
            target.total_bytes(),
            chunks,
        );
        println!(
            "REAL_BENCH scenario={:<22} samples={} errors=0 median_ms={:9.2} range=[{:8.2}, {:8.2}] | files={} bytes={} chunks={}",
            "real_pbe_verify_deep",
            samples,
            d_med,
            d_min,
            d_max,
            target.files.len(),
            target.total_bytes(),
            chunks,
        );
        sum += q_med + d_med;
    }

    // 6. Real full unsliced RMAN manifest parse + target selection (1,470,290 chunks!)
    if run_it("real_pbe_manifest") {
        let raw = fs::read(manifest_dir.join("DA196BFF5E5DE19F.manifest")).unwrap();
        let key = PinnedRmanKey::load().unwrap();
        let rel = Release {
            manifest_url: "https://teamfighttactics.secure.dyn.riotcdn.net/channels/public/releases/DA196BFF5E5DE19F.manifest".to_string(),
            manifest_id: 0xDA19_6BFF_5E5D_E19F,
            version: "rls-19.2.0.6078549.Set19.Shipping.pbe".to_string(),
        };
        let mut times = Vec::with_capacity(samples);
        let mut total_chunks = 0usize;
        let mut total_files = 0usize;
        for run_idx in 0..=samples {
            let s = Instant::now();
            let man = parse_rman(&raw, &key).unwrap();
            let target = select_target(&rel, &man, "en_US", &[]).unwrap();
            let e = s.elapsed();
            total_files = target.files.len();
            total_chunks = target.files.iter().map(|f| f.chunks.len()).sum();
            if run_idx > 0 {
                times.push(e);
            }
        }
        let med = median_ms(&times);
        let (min, max) = min_max_ms(&times);
        println!(
            "REAL_BENCH scenario={:<22} samples={} errors=0 median_ms={:9.2} range=[{:8.2}, {:8.2}] | files={} chunks={}",
            "real_pbe_manifest", samples, med, min, max, total_files, total_chunks,
        );
        sum += med;
    }

    println!(
        "REAL_BENCH_SUMMARY filter={filter} samples={samples} dl_mbps={dl_mbps:.0} primary_daily_ms={primary:.2} total_suite_ms={sum:.2}"
    );
}
