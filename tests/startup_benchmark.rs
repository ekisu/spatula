use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use rsa::RsaPrivateKey;
use rsa::pkcs1v15::{Signature, SigningKey, VerifyingKey};
use rsa::rand_core::OsRng;
use rsa::signature::{SignatureEncoding, Signer, Verifier};
use serde_json::json;
use sha2::Sha256;
use tempfile::TempDir;

use spatula::app::ClientStatus;
use spatula::app::startup::{
    SilentStartupBackend, StartupReadyTimings, run_silent_startup_to_ready,
};
use spatula::auth::{AccountIdentity, AccountRegionObservation, AuthorizationFailure};
use spatula::channel::ReleaseTrack;
use spatula::client::ClientError;
use spatula::config::{
    CapabilitySources, ConfigurationSource, LauncherPreferences, PreferencesFailure, RuntimeConfig,
};
use spatula::error::{FailureCode, LauncherError};
use spatula::operation::{
    CancellationToken, ClientReadiness, OperationAuthorization, OperationAuthorizer,
    OperationProgress, OperationService, TargetResolver,
};
use spatula::services::{AuthenticatedReleaseResolver, build_operation_service_with_components};
use spatula::updater::{
    ContentSource, HealthReport, InstallationHealth, ManifestAuthenticator, MetadataResponse,
    PublicMetadataSource, RangeResponse, ReleaseInspector, Updater, inspect_local_install_for,
};

const CLIENT_CONFIG_URL: &str = "https://clientconfig.rpg.riotgames.com/api/v1/config/public?namespace=keystone.products.teamfighttactics.patchlines";
const SIEVE_URL: &str = "https://sieve.services.riotcdn.net/api/v1/products/teamfighttactics/version-sets/pbe-global?q%5Bpublished%5D=true";
const MANIFEST_ID: u64 = 0x600B_5643_ED67_B502;
const MANIFEST_URL: &str = "https://teamfighttactics.secure.dyn.riotcdn.net/channels/public/releases/600B5643ED67B502.manifest";
const RELEASE_VERSION: &str = "rls-18.2.0.5450971.Set18.Shipping.pbe";
const GENERATION: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90";
const CHUNK_LEN: usize = 16;

// Real TFT PBE scale from docs/benchmarks/real-pbe-update.md:
// 173 managed files, 1,158,091 chunk occurrences, 212,855 unique chunk IDs.
const REAL_PBE_FILES: usize = 173;
const REAL_PBE_UNIQUE_CHUNKS: usize = 212_855;
const REAL_PBE_TOTAL_OCCURRENCES: usize = 1_158_091;
const REAL_PBE_GIANT_OCCURRENCES: usize = 1_000_000;
const REAL_PBE_BUNDLES: usize = 48;

#[derive(Clone, Copy)]
struct ScaleSpec {
    files: usize,
    unique_chunks: usize,
    total_occurrences: usize,
    giant_occurrences: usize,
    bundles: usize,
}

impl ScaleSpec {
    const SMALL: Self = Self {
        files: 5,
        unique_chunks: 16,
        total_occurrences: 24,
        giant_occurrences: 8,
        bundles: 2,
    };

    const REAL_PBE: Self = Self {
        files: REAL_PBE_FILES,
        unique_chunks: REAL_PBE_UNIQUE_CHUNKS,
        total_occurrences: REAL_PBE_TOTAL_OCCURRENCES,
        giant_occurrences: REAL_PBE_GIANT_OCCURRENCES,
        bundles: REAL_PBE_BUNDLES,
    };
}

#[derive(Clone, Copy)]
struct LatencySpec {
    silent_resume: Duration,
    http_config: Duration,
    http_sieve: Duration,
    http_manifest: Duration,
}

impl LatencySpec {
    const ZERO: Self = Self {
        silent_resume: Duration::ZERO,
        http_config: Duration::ZERO,
        http_sieve: Duration::ZERO,
        http_manifest: Duration::ZERO,
    };

    const REALISTIC_WARM: Self = Self {
        silent_resume: Duration::from_millis(200),
        http_config: Duration::from_millis(30),
        http_sieve: Duration::from_millis(30),
        http_manifest: Duration::from_millis(120),
    };
}

struct RsaTestAuthenticator {
    verifying: VerifyingKey<Sha256>,
}

impl ManifestAuthenticator for RsaTestAuthenticator {
    fn authenticate(&self, signed: &[u8], signature: &[u8]) -> Result<(), LauncherError> {
        let sig = Signature::try_from(signature)
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        self.verifying
            .verify(signed, &sig)
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))
    }
}

struct FlatRmanBuilder {
    data: Vec<u8>,
    roots: [usize; 6],
}

impl FlatRmanBuilder {
    fn new(capacity: usize) -> Self {
        let mut data = Vec::with_capacity(capacity);
        data.resize(28, 0);
        Self {
            data,
            roots: [4, 8, 12, 16, 20, 24],
        }
    }

    fn align(&mut self, alignment: usize) {
        let target = self.data.len().div_ceil(alignment) * alignment;
        self.data.resize(target, 0);
    }

    fn i32(&mut self, at: usize, value: i32) {
        self.data[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn u32(&mut self, at: usize, value: u32) {
        self.data[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn u64(&mut self, at: usize, value: u64) {
        self.data[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn point(&mut self, slot: usize, target: usize) {
        self.i32(slot, target as i32 - slot as i32);
    }

    fn root(&mut self, index: usize, target: usize) {
        self.point(self.roots[index], target);
    }

    fn table(&mut self, count: usize) -> (usize, usize) {
        self.align(4);
        let at = self.data.len();
        self.data.extend((count as i32).to_le_bytes());
        self.data.resize(self.data.len() + count * 4, 0);
        (at, at + 4)
    }

    fn vtable(&mut self, fields: &[u16], size: usize) -> usize {
        self.align(4);
        let vtable = self.data.len();
        self.data
            .extend(((4 + fields.len() * 2) as u16).to_le_bytes());
        self.data.extend((size as u16).to_le_bytes());
        for field in fields {
            self.data.extend(field.to_le_bytes());
        }
        vtable
    }

    fn object_with_vtable(&mut self, vtable: usize, size: usize) -> usize {
        self.align(4);
        let object = self.data.len();
        self.data.resize(object + size, 0);
        self.i32(object, object as i32 - vtable as i32);
        object
    }

    fn string(&mut self, value: &str) -> usize {
        self.align(4);
        let at = self.data.len();
        self.data.extend((value.len() as u32).to_le_bytes());
        self.data.extend(value.as_bytes());
        at
    }

    fn vector_u64(&mut self, values: &[u64]) -> usize {
        self.align(8);
        let at = self.data.len();
        self.data.extend((values.len() as u32).to_le_bytes());
        for value in values {
            self.data.extend(value.to_le_bytes());
        }
        at
    }
}

fn chunk_bytes(index: usize) -> [u8; CHUNK_LEN] {
    let mut bytes = [0u8; CHUNK_LEN];
    let idx = index as u64;
    bytes[..8].copy_from_slice(&idx.to_le_bytes());
    bytes[8..].copy_from_slice(&(idx ^ 0xA5A5_5A5A_1357_9BDF).to_le_bytes());
    bytes
}

fn chunk_id_for(index: usize) -> u64 {
    let digest = blake3::hash(&chunk_bytes(index));
    u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap())
}

fn file_paths_for(count: usize) -> Vec<String> {
    let mut paths = Vec::with_capacity(count);
    paths.push("TFT/TFTClient.exe".to_owned());
    if count >= 2 {
        paths.push("TFT/Content/Paks/pakchunk1-WindowsClient.ucas".to_owned());
    }
    if count >= 3 {
        paths.push("TFT/Content/Paks/pakchunk1-WindowsClient.pak".to_owned());
    }
    for idx in paths.len()..count {
        let dir = match idx % 4 {
            0 => "TFT/Binaries/Win64",
            1 => "TFT/Content/Paks",
            2 => "Engine/Binaries/Win64",
            _ => "Engine/Content/Localization",
        };
        paths.push(format!("{dir}/asset_{idx:03}.bin"));
    }
    paths.sort_by_key(|p| p.to_ascii_lowercase());
    paths
}

struct OfflineMetadataSource {
    config_bytes: Vec<u8>,
    sieve_bytes: Vec<u8>,
    manifest_bytes: Vec<u8>,
    latencies: LatencySpec,
    config_calls: AtomicU64,
    sieve_calls: AtomicU64,
    manifest_calls: AtomicU64,
    manifest_bytes_served: AtomicU64,
}

impl OfflineMetadataSource {
    fn reset_counters(&self) {
        self.config_calls.store(0, Ordering::Relaxed);
        self.sieve_calls.store(0, Ordering::Relaxed);
        self.manifest_calls.store(0, Ordering::Relaxed);
        self.manifest_bytes_served.store(0, Ordering::Relaxed);
    }

    fn counts(&self) -> (u64, u64, u64, u64) {
        (
            self.config_calls.load(Ordering::Relaxed),
            self.sieve_calls.load(Ordering::Relaxed),
            self.manifest_calls.load(Ordering::Relaxed),
            self.manifest_bytes_served.load(Ordering::Relaxed),
        )
    }
}

impl PublicMetadataSource for OfflineMetadataSource {
    fn get(&self, url: &str, maximum_bytes: usize) -> Result<MetadataResponse, LauncherError> {
        let (delay, bytes) = if url == CLIENT_CONFIG_URL {
            self.config_calls.fetch_add(1, Ordering::Relaxed);
            (self.latencies.http_config, &self.config_bytes)
        } else if url == SIEVE_URL {
            self.sieve_calls.fetch_add(1, Ordering::Relaxed);
            (self.latencies.http_sieve, &self.sieve_bytes)
        } else if url == MANIFEST_URL {
            self.manifest_calls.fetch_add(1, Ordering::Relaxed);
            self.manifest_bytes_served
                .fetch_add(self.manifest_bytes.len() as u64, Ordering::Relaxed);
            (self.latencies.http_manifest, &self.manifest_bytes)
        } else {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        };
        if !delay.is_zero() {
            thread::sleep(delay);
        }
        assert!(bytes.len() <= maximum_bytes);
        Ok(MetadataResponse {
            final_url: url.to_owned(),
            bytes: bytes.clone(),
        })
    }
}

struct NoopContentSource;

impl ContentSource for NoopContentSource {
    fn read_bundle_range(
        &self,
        _bundle_id: u64,
        _start: u64,
        _end: u64,
        _sink: &mut dyn Write,
        _cancellation: &CancellationToken,
        _progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<RangeResponse, LauncherError> {
        Err(LauncherError::of(FailureCode::MissingPrerequisite))
    }
}

struct NoopAuthorizer;

impl OperationAuthorizer for NoopAuthorizer {
    fn authorize(
        &self,
        _cancellation: &CancellationToken,
        _on_visible: Option<Box<dyn FnOnce() + Send>>,
    ) -> Result<OperationAuthorization, AuthorizationFailure> {
        Err(AuthorizationFailure::Broker(
            spatula::auth::BrokerFailure::Unavailable,
        ))
    }
}

struct NoopClient;

impl ClientReadiness for NoopClient {
    fn launch_and_supervise(
        &self,
        _authorization: OperationAuthorization,
        _health: &HealthReport,
        _cancellation: &CancellationToken,
        _supervising: &mut dyn FnMut(OperationProgress),
    ) -> Result<(), ClientError> {
        unreachable!("startup benchmark does not launch TFTClient")
    }
}

struct OfflineStartupBackend {
    metadata: Arc<OfflineMetadataSource>,
    content: Arc<dyn ContentSource>,
    authenticator: Arc<dyn ManifestAuthenticator>,
    silent_resume_delay: Duration,
}

impl SilentStartupBackend for OfflineStartupBackend {
    fn probe_account_silent(
        &self,
        _config: &RuntimeConfig,
        cancellation: &CancellationToken,
    ) -> Result<(AccountIdentity, AccountRegionObservation), LauncherError> {
        if !self.silent_resume_delay.is_zero() {
            thread::sleep(self.silent_resume_delay);
        }
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        Ok((
            AccountIdentity {
                account_id: "bench-account-sub".to_owned(),
                game_name: "BenchPlayer".to_owned(),
                tag_line: "PBE".to_owned(),
            },
            AccountRegionObservation {
                id_token_platform: Some("PBE1".to_owned()),
                userinfo_platform: Some("PBE1".to_owned()),
            },
        ))
    }

    fn build_operation_service(
        &self,
        config: &RuntimeConfig,
        track: ReleaseTrack,
        confirmed_account: Option<AccountIdentity>,
    ) -> Result<OperationService, LauncherError> {
        let paths = config.launcher_paths_for(track.channel());
        let resolver: Arc<dyn TargetResolver> =
            Arc::new(AuthenticatedReleaseResolver::with_sources(
                paths,
                Arc::clone(&self.metadata) as Arc<dyn PublicMetadataSource>,
                Arc::clone(&self.content),
                Arc::clone(&self.authenticator),
                config.preferences.locale(),
                track,
            ));
        build_operation_service_with_components(
            config,
            track,
            confirmed_account,
            resolver,
            Arc::new(NoopAuthorizer),
            Arc::new(NoopClient),
        )
    }

    fn save_preferences(&self, _config: &RuntimeConfig) -> Result<(), PreferencesFailure> {
        Ok(())
    }
}

struct WarmFixture {
    _temp: TempDir,
    config: RuntimeConfig,
    metadata: Arc<OfflineMetadataSource>,
    content: Arc<dyn ContentSource>,
    authenticator: Arc<dyn ManifestAuthenticator>,
    rman_bytes_len: usize,
    state_json_len: usize,
}

fn build_warm_fixture(scale: ScaleSpec, latencies: LatencySpec) -> WarmFixture {
    // Generate the offline fixture key before timing any startup runs.
    let private_key = RsaPrivateKey::new(&mut OsRng, 2048).unwrap();
    let signing_key = SigningKey::<Sha256>::new(private_key.clone());
    let verifying_key = VerifyingKey::<Sha256>::new(private_key.to_public_key());
    let authenticator: Arc<dyn ManifestAuthenticator> = Arc::new(RsaTestAuthenticator {
        verifying: verifying_key,
    });

    // 1. Precompute unique chunk IDs with authentic BLAKE3 prefixes.
    let mut unique_ids = Vec::with_capacity(scale.unique_chunks);
    for idx in 0..scale.unique_chunks {
        unique_ids.push(chunk_id_for(idx));
    }

    // 2. Assign chunk occurrences across files (1 giant .ucas + remaining files).
    let file_paths = file_paths_for(scale.files);
    let giant_idx = file_paths
        .iter()
        .position(|p| p.ends_with(".ucas"))
        .unwrap_or(0);
    let remaining_occ = scale.total_occurrences - scale.giant_occurrences;
    let normal_files = scale.files - 1;
    let base_per_normal = remaining_occ / normal_files;
    let extra_normal = remaining_occ % normal_files;

    let mut file_chunk_indices: Vec<Vec<usize>> = Vec::with_capacity(scale.files);
    let mut cursor = 0usize;
    let mut normal_seen = 0usize;
    for file_idx in 0..scale.files {
        let count = if file_idx == giant_idx {
            scale.giant_occurrences
        } else {
            let extra = usize::from(normal_seen < extra_normal);
            normal_seen += 1;
            base_per_normal + extra
        };
        let mut indices = Vec::with_capacity(count);
        for _ in 0..count {
            indices.push(cursor % scale.unique_chunks);
            cursor += 1;
        }
        file_chunk_indices.push(indices);
    }

    // 3. Build FlatBuffer RMAN v2.1 body with shared vtables (mirrors real Riot RMAN layout).
    let mut fb =
        FlatRmanBuilder::new(scale.unique_chunks * 28 + scale.total_occurrences * 8 + 64 * 1024);
    let bundle_vtable = fb.vtable(&[4, 12], 16);
    let chunk_vtable = fb.vtable(&[4, 12, 16], 20);
    let file_vtable = fb.vtable(&[4, 0, 20, 24, 28, 0, 0, 36, 0, 0, 0, 0, 0], 40);

    let (bundles_table, bundle_slots) = fb.table(scale.bundles);
    fb.root(0, bundles_table);
    let chunks_per_bundle = scale.unique_chunks.div_ceil(scale.bundles);
    for b in 0..scale.bundles {
        let start = b * chunks_per_bundle;
        let end = ((b + 1) * chunks_per_bundle).min(scale.unique_chunks);
        let bundle_obj = fb.object_with_vtable(bundle_vtable, 16);
        fb.point(bundle_slots + b * 4, bundle_obj);
        fb.u64(bundle_obj + 4, 0xB000_0000_0000_0000 + b as u64);
        let count = end.saturating_sub(start);
        let (chunks_table, chunk_slots) = fb.table(count);
        fb.point(bundle_obj + 12, chunks_table);
        for (local_i, &cid) in unique_ids[start..end].iter().enumerate() {
            let chunk_obj = fb.object_with_vtable(chunk_vtable, 20);
            fb.point(chunk_slots + local_i * 4, chunk_obj);
            fb.u64(chunk_obj + 4, cid);
            fb.u32(chunk_obj + 12, (CHUNK_LEN + 9) as u32);
            fb.u32(chunk_obj + 16, CHUNK_LEN as u32);
        }
    }

    // Flags table: id=1 -> "en_US", id=2 -> "game"
    let (flags_table, flag_slots) = fb.table(2);
    fb.root(1, flags_table);
    for (slot_idx, (flag_id, flag_name)) in [(1u8, "en_US"), (2u8, "game")].into_iter().enumerate()
    {
        fb.align(4);
        let pos = fb.data.len();
        fb.data.resize(pos + 12, 0);
        fb.data[pos + 7] = flag_id;
        let name_at = fb.string(flag_name);
        fb.point(pos + 8, name_at);
        fb.point(flag_slots + slot_idx * 4, pos);
    }

    // Files table
    let (files_table, file_slots) = fb.table(scale.files);
    fb.root(2, files_table);
    for (file_idx, (path, chunk_indices)) in file_paths.iter().zip(&file_chunk_indices).enumerate()
    {
        let file_obj = fb.object_with_vtable(file_vtable, 40);
        fb.point(file_slots + file_idx * 4, file_obj);
        fb.u64(file_obj + 4, (file_idx + 1) as u64);
        fb.u32(file_obj + 20, (chunk_indices.len() * CHUNK_LEN) as u32);
        let name_at = fb.string(path);
        fb.point(file_obj + 24, name_at);
        fb.u64(file_obj + 28, 0b10); // flag id=2 ("game")
        let ids: Vec<u64> = chunk_indices.iter().map(|&idx| unique_ids[idx]).collect();
        let vec_at = fb.vector_u64(&ids);
        fb.point(file_obj + 36, vec_at);
    }

    // Directories / remaining tables (empty)
    for table_idx in 3..6 {
        let (empty_table, _) = fb.table(0);
        fb.root(table_idx, empty_table);
    }

    let encoded = zstd::encode_all(&fb.data[..], 1).unwrap();
    let mut rman = Vec::with_capacity(28 + encoded.len() + 256);
    rman.extend_from_slice(b"RMAN");
    rman.extend_from_slice(&[2u8, 1u8]);
    rman.extend_from_slice(&(1u16 << 9).to_le_bytes());
    rman.extend_from_slice(&28u32.to_le_bytes());
    rman.extend_from_slice(&(encoded.len() as u32).to_le_bytes());
    rman.extend_from_slice(&MANIFEST_ID.to_le_bytes());
    rman.extend_from_slice(&(fb.data.len() as u32).to_le_bytes());
    rman.extend_from_slice(&encoded);
    let signature = signing_key.sign(&rman);
    rman.extend_from_slice(&signature.to_bytes());
    let rman_bytes_len = rman.len();

    let config_json = json!({
        "keystone.products.teamfighttactics.patchlines.pbe": {
            "locale_data": {
                "available_locales": ["en_US"],
                "default_locale": "en_US"
            },
            "platforms": {
                "win": {
                    "configurations": [{
                        "id": "global",
                        "required_artifacts": [{
                            "type": "patchsieve",
                            "product": "teamfighttactics",
                            "version_set": "pbe-global",
                            "parameters": {}
                        }],
                        "patch_artifacts": [{
                            "id": "teamfighttactics",
                            "tags": ["game"]
                        }],
                        "excluded_paths": ["Engine/Saved", "TFT/.sentry-native", "TFT/Saved"],
                        "dependencies": []
                    }]
                }
            }
        }
    });
    let sieve_json = json!({
        "releases": [{
            "id": format!("{MANIFEST_ID:016X}"),
            "version": RELEASE_VERSION,
            "download": { "url": MANIFEST_URL }
        }]
    });

    let metadata = Arc::new(OfflineMetadataSource {
        config_bytes: serde_json::to_vec(&config_json).unwrap(),
        sieve_bytes: serde_json::to_vec(&sieve_json).unwrap(),
        manifest_bytes: rman,
        latencies: LatencySpec::ZERO,
        config_calls: AtomicU64::new(0),
        sieve_calls: AtomicU64::new(0),
        manifest_calls: AtomicU64::new(0),
        manifest_bytes_served: AtomicU64::new(0),
    });

    // 4. Materialize the managed installation tree + schema-3 .tft-launcher-state.json.
    let temp = TempDir::new().unwrap();
    let data_root = temp.path().join("spatula-data");
    fs::create_dir_all(&data_root).unwrap();
    let prefs = LauncherPreferences::new(&data_root, "en_US").unwrap();
    let config = RuntimeConfig::new(
        ConfigurationSource::Environment,
        prefs,
        CapabilitySources::default(),
    )
    .unwrap();
    config.storage.prepare_sensitive_directories().unwrap();
    let paths = config.launcher_paths_for(ReleaseTrack::pbe().channel());
    fs::create_dir_all(&paths.managed_root).unwrap();

    for (path, chunk_indices) in file_paths.iter().zip(&file_chunk_indices) {
        let full = paths.managed_root.join(path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut writer = BufWriter::with_capacity(256 * 1024, File::create(&full).unwrap());
        for &idx in chunk_indices {
            writer.write_all(&chunk_bytes(idx)).unwrap();
        }
        writer.flush().unwrap();
    }

    // Parse our own signed RMAN to obtain the exact manifest_sha256 and target.
    let inspector = ReleaseInspector::for_track(
        metadata.as_ref(),
        authenticator.as_ref(),
        ReleaseTrack::pbe(),
    );
    let (release, policy, manifest) = inspector
        .inspect(&CancellationToken::new(), &mut |_| {})
        .unwrap();

    let state_json = build_schema_three_state_json(
        &manifest.sha256,
        &file_paths,
        &file_chunk_indices,
        &unique_ids,
    );
    let state_json_len = state_json.len();
    fs::write(
        paths.managed_root.join(".tft-launcher-state.json"),
        &state_json,
    )
    .unwrap();

    // 5. Populate warm SQLite VerificationCache via authentic Updater::verify().
    let updater = Updater::from_authenticated_for(
        paths,
        ReleaseTrack::pbe(),
        &release,
        manifest,
        "en_US",
        &policy.components,
    )
    .unwrap();
    let report = updater
        .verify(&CancellationToken::new(), &mut |_| {})
        .unwrap();
    assert_eq!(report.classification, InstallationHealth::Current);

    // Re-wrap metadata with requested test latencies and zeroed counters.
    let timed_metadata = Arc::new(OfflineMetadataSource {
        config_bytes: metadata.config_bytes.clone(),
        sieve_bytes: metadata.sieve_bytes.clone(),
        manifest_bytes: metadata.manifest_bytes.clone(),
        latencies,
        config_calls: AtomicU64::new(0),
        sieve_calls: AtomicU64::new(0),
        manifest_calls: AtomicU64::new(0),
        manifest_bytes_served: AtomicU64::new(0),
    });

    WarmFixture {
        _temp: temp,
        config,
        metadata: timed_metadata,
        content: Arc::new(NoopContentSource),
        authenticator,
        rman_bytes_len,
        state_json_len,
    }
}

fn build_schema_three_state_json(
    manifest_sha256: &str,
    file_paths: &[String],
    file_chunk_indices: &[Vec<usize>],
    unique_ids: &[u64],
) -> Vec<u8> {
    let hex_ids: Vec<String> = unique_ids.iter().map(|id| format!("{id:016X}")).collect();
    let mut out =
        String::with_capacity(file_chunk_indices.iter().map(Vec::len).sum::<usize>() * 23 + 4096);
    out.push_str("{\"schema\":3,\"product\":\"teamfighttactics\",\"patchline\":\"pbe\",\"version_set\":\"pbe-global\",\"release_id\":\"");
    out.push_str(&format!("{MANIFEST_ID:016X}"));
    out.push_str("\",\"release_version\":\"");
    out.push_str(RELEASE_VERSION);
    out.push_str("\",\"manifest_sha256\":\"");
    out.push_str(manifest_sha256);
    out.push_str("\",\"rman_version\":[2,1],\"selectors\":{\"locale\":\"en_US\",\"components\":[\"game\"]},\"excluded_paths\":[\"Engine/Saved\",\"TFT/.sentry-native\",\"TFT/Saved\"],\"generation\":\"");
    out.push_str(GENERATION);
    out.push_str("\",\"managed_files\":[");
    for (file_idx, (path, chunk_indices)) in file_paths.iter().zip(file_chunk_indices).enumerate() {
        if file_idx > 0 {
            out.push(',');
        }
        out.push_str("{\"path\":\"");
        out.push_str(path);
        out.push_str("\",\"chunks\":[");
        for (i, &cidx) in chunk_indices.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push('"');
            out.push_str(&hex_ids[cidx]);
            out.push('"');
        }
        out.push_str("],\"chunk_sizes\":[");
        for i in 0..chunk_indices.len() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("16");
        }
        out.push_str("],\"flags\":[\"game\"],\"link\":null}");
    }
    out.push_str("]}");
    out.into_bytes()
}

fn run_once(
    fixture: &WarmFixture,
    silent_resume_delay: Duration,
) -> (StartupReadyTimings, (u64, u64, u64, u64)) {
    fixture.metadata.reset_counters();
    let backend = OfflineStartupBackend {
        metadata: Arc::clone(&fixture.metadata),
        content: Arc::clone(&fixture.content),
        authenticator: Arc::clone(&fixture.authenticator),
        silent_resume_delay,
    };
    let timings =
        run_silent_startup_to_ready(fixture.config.clone(), &backend, &CancellationToken::new())
            .expect("warm startup should reach Ready");
    assert_eq!(timings.client_status, ClientStatus::Ready);
    assert_eq!(
        timings
            .final_snapshot
            .health
            .as_ref()
            .map(|h| h.classification),
        Some(InstallationHealth::Current)
    );
    (timings, fixture.metadata.counts())
}

fn median_ms(samples: &[Duration]) -> f64 {
    let mut ms: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
    ms.sort_by(|a, b| a.total_cmp(b));
    let mid = ms.len() / 2;
    if ms.len() % 2 == 1 {
        ms[mid]
    } else {
        (ms[mid - 1] + ms[mid]) / 2.0
    }
}

fn run_cpu_micro_breakdown(fixture: &WarmFixture, samples: usize) {
    let paths = fixture
        .config
        .launcher_paths_for(ReleaseTrack::pbe().channel());
    let mut local_samples = Vec::with_capacity(samples);
    let mut resolve_samples = Vec::with_capacity(samples);
    let mut inspect_samples = Vec::with_capacity(samples);
    let mut drop_samples = Vec::with_capacity(samples);

    let zero_meta = Arc::new(OfflineMetadataSource {
        config_bytes: fixture.metadata.config_bytes.clone(),
        sieve_bytes: fixture.metadata.sieve_bytes.clone(),
        manifest_bytes: fixture.metadata.manifest_bytes.clone(),
        latencies: LatencySpec::ZERO,
        config_calls: AtomicU64::new(0),
        sieve_calls: AtomicU64::new(0),
        manifest_calls: AtomicU64::new(0),
        manifest_bytes_served: AtomicU64::new(0),
    });

    for _ in 0..samples {
        let t0 = Instant::now();
        let _local = inspect_local_install_for(&paths.managed_root, ReleaseTrack::pbe()).unwrap();
        local_samples.push(t0.elapsed());

        let resolver = AuthenticatedReleaseResolver::with_sources(
            paths.clone(),
            Arc::clone(&zero_meta) as Arc<dyn PublicMetadataSource>,
            Arc::clone(&fixture.content),
            Arc::clone(&fixture.authenticator),
            "en_US",
            ReleaseTrack::pbe(),
        );
        let t1 = Instant::now();
        let target = resolver
            .resolve(&CancellationToken::new(), &mut |_| {})
            .unwrap();
        resolve_samples.push(t1.elapsed());

        let t2 = Instant::now();
        let report = target
            .inspect(&CancellationToken::new(), &mut |_| {})
            .unwrap();
        inspect_samples.push(t2.elapsed());
        assert_eq!(report.classification, InstallationHealth::Current);

        let t3 = Instant::now();
        drop(target);
        drop_samples.push(t3.elapsed());
    }

    println!(
        "MICRO_BREAKDOWN (median of {samples}): inspect_local={:.2}ms resolve={:.2}ms health_inspect={:.2}ms drop_target={:.2}ms",
        median_ms(&local_samples),
        median_ms(&resolve_samples),
        median_ms(&inspect_samples),
        median_ms(&drop_samples),
    );
}

#[test]
#[ignore = "offline sensitivity validation for the startup hillclimb ruler"]
fn startup_sensitivity_check() {
    let cases = [
        ("small_cpu", ScaleSpec::SMALL, LatencySpec::ZERO),
        ("real_pbe_cpu", ScaleSpec::REAL_PBE, LatencySpec::ZERO),
        (
            "real_pbe_no_manifest_net",
            ScaleSpec::REAL_PBE,
            LatencySpec {
                silent_resume: Duration::from_millis(200),
                http_config: Duration::from_millis(30),
                http_sieve: Duration::from_millis(30),
                http_manifest: Duration::ZERO,
            },
        ),
        (
            "real_pbe_full",
            ScaleSpec::REAL_PBE,
            LatencySpec::REALISTIC_WARM,
        ),
    ];

    for (name, scale, latencies) in cases {
        let fixture = build_warm_fixture(scale, latencies);
        let mut totals = Vec::new();
        let mut setup = Vec::new();
        let mut inspect = Vec::new();
        let mut last_counts = (0, 0, 0, 0);
        for _ in 0..3 {
            let (t, counts) = run_once(&fixture, latencies.silent_resume);
            totals.push(t.total);
            setup.push(t.account_setup);
            inspect.push(t.inspect_wait);
            last_counts = counts;
        }
        println!(
            "SENSITIVITY[{name}]: total_median={:.2}ms account_setup={:.2}ms inspect_wait={:.2}ms rman={}B state={}B http=(cfg={},sieve={},man={})",
            median_ms(&totals),
            median_ms(&setup),
            median_ms(&inspect),
            fixture.rman_bytes_len,
            fixture.state_json_len,
            last_counts.0,
            last_counts.1,
            last_counts.2,
        );
    }
}

#[test]
#[ignore = "frozen offline startup hillclimb ruler (run in --release -- --ignored --nocapture)"]
fn startup_hillclimb_ruler() {
    const N: usize = 7;

    let setup_t0 = Instant::now();
    let fixture = build_warm_fixture(ScaleSpec::REAL_PBE, LatencySpec::REALISTIC_WARM);
    println!(
        "FIXTURE_READY: files={} unique_chunks={} occurrences={} rman_bytes={} state_json_bytes={} setup={:.1}ms",
        REAL_PBE_FILES,
        REAL_PBE_UNIQUE_CHUNKS,
        REAL_PBE_TOTAL_OCCURRENCES,
        fixture.rman_bytes_len,
        fixture.state_json_len,
        setup_t0.elapsed().as_secs_f64() * 1000.0,
    );

    // Run 1: cold cache first startup on fresh data root.
    let (cold, cold_counts) = run_once(&fixture, LatencySpec::REALISTIC_WARM.silent_resume);
    println!(
        "COLD_FIRST: total={:.2}ms account_setup={:.2}ms inspect_wait={:.2}ms resolving={:.2}ms verifying={:.2}ms http=(cfg={},sieve={},man={},man_bytes={})",
        cold.total.as_secs_f64() * 1000.0,
        cold.account_setup.as_secs_f64() * 1000.0,
        cold.inspect_wait.as_secs_f64() * 1000.0,
        cold.resolving_elapsed.unwrap_or_default().as_secs_f64() * 1000.0,
        cold.verifying_elapsed.unwrap_or_default().as_secs_f64() * 1000.0,
        cold_counts.0,
        cold_counts.1,
        cold_counts.2,
        cold_counts.3,
    );

    // Runs 2..=N+1: steady-state warm startups (PRIMARY METRIC = median total).
    let mut totals = Vec::with_capacity(N);
    let mut account_setups = Vec::with_capacity(N);
    let mut inspect_waits = Vec::with_capacity(N);
    let mut resolvings = Vec::with_capacity(N);
    let mut verifyings = Vec::with_capacity(N);
    let mut warm_counts = (0, 0, 0, 0);
    for _ in 0..N {
        let (t, counts) = run_once(&fixture, LatencySpec::REALISTIC_WARM.silent_resume);
        totals.push(t.total);
        account_setups.push(t.account_setup);
        inspect_waits.push(t.inspect_wait);
        resolvings.push(t.resolving_elapsed.unwrap_or_default());
        verifyings.push(t.verifying_elapsed.unwrap_or_default());
        warm_counts = counts;
    }

    // Pure CPU+Disk co-metric (0ms auth, 0ms HTTP) on the same warm fixture.
    let cpu_fixture = WarmFixture {
        _temp: fixture._temp,
        config: fixture.config,
        metadata: Arc::new(OfflineMetadataSource {
            config_bytes: fixture.metadata.config_bytes.clone(),
            sieve_bytes: fixture.metadata.sieve_bytes.clone(),
            manifest_bytes: fixture.metadata.manifest_bytes.clone(),
            latencies: LatencySpec::ZERO,
            config_calls: AtomicU64::new(0),
            sieve_calls: AtomicU64::new(0),
            manifest_calls: AtomicU64::new(0),
            manifest_bytes_served: AtomicU64::new(0),
        }),
        content: fixture.content,
        authenticator: fixture.authenticator,
        rman_bytes_len: fixture.rman_bytes_len,
        state_json_len: fixture.state_json_len,
    };
    let mut cpu_totals = Vec::with_capacity(N);
    for _ in 0..N {
        let (t, _) = run_once(&cpu_fixture, Duration::ZERO);
        cpu_totals.push(t.total);
    }

    run_cpu_micro_breakdown(&cpu_fixture, 5);

    println!(
        "RULER_PRIMARY (median of {N}): startup_ready_ms={:.2} account_setup_ms={:.2} inspect_wait_ms={:.2} resolving_ms={:.2} verifying_ms={:.2} cpu_inspect_ms={:.2} warm_http=(cfg={},sieve={},man={},man_bytes={})",
        median_ms(&totals),
        median_ms(&account_setups),
        median_ms(&inspect_waits),
        median_ms(&resolvings),
        median_ms(&verifyings),
        median_ms(&cpu_totals),
        warm_counts.0,
        warm_counts.1,
        warm_counts.2,
        warm_counts.3,
    );
}
