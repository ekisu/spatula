use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::json;
use spatula::channel::{LiveRegion, ReleaseTrack};
use spatula::error::{FailureCode, LauncherError};
use spatula::operation::CancellationToken;
use spatula::updater::{
    Bundle, ManifestAuthenticator, MetadataResponse, PinnedRmanKey, PublicMetadataSource, Release,
    ReleaseInspector, RmanChunk, decode_chunk, parse_rman, resolve_artifact, resolve_artifact_for,
    resolve_release, select_target, sieve_url, sieve_url_for,
};

struct Accept;

impl ManifestAuthenticator for Accept {
    fn authenticate(&self, _signed: &[u8], signature: &[u8]) -> Result<(), LauncherError> {
        if signature == [0x5a; 256] {
            Ok(())
        } else {
            Err(LauncherError::of(FailureCode::UntrustedRelease))
        }
    }
}

struct Responses(Mutex<VecDeque<MetadataResponse>>);

impl PublicMetadataSource for Responses {
    fn get(&self, _url: &str, maximum_bytes: usize) -> Result<MetadataResponse, LauncherError> {
        let response = self.0.lock().unwrap().pop_front().unwrap();
        assert!(response.bytes.len() <= maximum_bytes);
        Ok(response)
    }
}

struct FlatFixture {
    data: Vec<u8>,
    roots: [usize; 6],
}

impl FlatFixture {
    fn new() -> Self {
        Self {
            data: vec![0; 28],
            roots: [4, 8, 12, 16, 20, 24],
        }
    }

    fn align(&mut self, alignment: usize) {
        self.data
            .resize(self.data.len().div_ceil(alignment) * alignment, 0);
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

    fn table(&mut self, count: usize) -> (usize, Vec<usize>) {
        self.align(4);
        let at = self.data.len();
        self.data.extend((count as i32).to_le_bytes());
        self.data.resize(self.data.len() + count * 4, 0);
        (at, (0..count).map(|index| at + 4 + index * 4).collect())
    }

    fn object(&mut self, fields: &[u16], size: usize) -> usize {
        self.align(4);
        let vtable = self.data.len();
        self.data
            .extend(((4 + fields.len() * 2) as u16).to_le_bytes());
        self.data.extend((size as u16).to_le_bytes());
        for field in fields {
            self.data.extend(field.to_le_bytes());
        }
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

fn synthetic_rman(version: [u8; 2]) -> (Vec<u8>, Vec<u8>, u64) {
    let content = b"fixture data";
    let chunk_id = u64::from_le_bytes(blake3::hash(content).as_bytes()[..8].try_into().unwrap());
    let compressed_chunk = zstd::encode_all(&content[..], 1).unwrap();
    let mut fixture = FlatFixture::new();
    let (bundles, bundle_slots) = fixture.table(1);
    fixture.root(0, bundles);
    let bundle = fixture.object(&[4, 12], 16);
    fixture.point(bundle_slots[0], bundle);
    fixture.u64(bundle + 4, 0xb0);
    let (chunks, chunk_slots) = fixture.table(1);
    fixture.point(bundle + 12, chunks);
    let chunk = fixture.object(&[4, 12, 16], 20);
    fixture.point(chunk_slots[0], chunk);
    fixture.u64(chunk + 4, chunk_id);
    fixture.u32(chunk + 12, compressed_chunk.len() as u32);
    fixture.u32(chunk + 16, content.len() as u32);
    let (flags, _) = fixture.table(0);
    fixture.root(1, flags);
    let (files, file_slots) = fixture.table(1);
    fixture.root(2, files);
    let file = fixture.object(&[4, 0, 20, 24, 28, 0, 0, 36, 0, 0, 0, 0, 0], 40);
    fixture.point(file_slots[0], file);
    fixture.u64(file + 4, 1);
    fixture.u32(file + 20, content.len() as u32);
    let name = fixture.string("tiny/file.bin");
    fixture.point(file + 24, name);
    let chunk_ids = fixture.vector_u64(&[chunk_id]);
    fixture.point(file + 36, chunk_ids);
    for index in 3..6 {
        let (table, _) = fixture.table(0);
        fixture.root(index, table);
    }
    let encoded = zstd::encode_all(&fixture.data[..], 1).unwrap();
    let mut raw = Vec::new();
    raw.extend(b"RMAN");
    raw.extend(version);
    raw.extend((1u16 << 9).to_le_bytes());
    raw.extend(28u32.to_le_bytes());
    raw.extend((encoded.len() as u32).to_le_bytes());
    raw.extend(0x123456789abcdef0_u64.to_le_bytes());
    raw.extend((fixture.data.len() as u32).to_le_bytes());
    raw.extend(encoded);
    raw.extend([0x5a; 256]);
    (raw, compressed_chunk, chunk_id)
}

#[test]
fn parses_authenticated_rman_20_and_21_and_rejects_unknown_bytes() {
    PinnedRmanKey::load().unwrap();
    for version in [[2, 0], [2, 1]] {
        let (raw, _, chunk_id) = synthetic_rman(version);
        let manifest = parse_rman(&raw, &Accept).unwrap();
        assert_eq!(manifest.version, [version[0] as u16, version[1] as u16]);
        assert_eq!(manifest.files[0].path, "tiny/file.bin");
        assert_eq!(manifest.files[0].chunk_ids, [chunk_id]);
    }
    let (mut raw, _, _) = synthetic_rman([2, 1]);
    raw[5] = 2;
    assert!(matches!(
        parse_rman(&raw, &Accept),
        Err(failure) if failure.classification() == FailureCode::UntrustedRelease
    ));
    let (mut raw, _, _) = synthetic_rman([2, 1]);
    *raw.last_mut().unwrap() ^= 1;
    assert!(matches!(
        parse_rman(&raw, &Accept),
        Err(failure) if failure.classification() == FailureCode::UntrustedRelease
    ));
}

#[test]
fn public_policy_and_release_are_strictly_allowlisted() {
    let config = json!({
        "keystone.products.teamfighttactics.patchlines.pbe": {
            "locale_data": {"available_locales": ["en_US", "pt_BR"], "default_locale": "en_US"},
            "platforms": {"win": {"configurations": [{
                "id": "global",
                "required_artifacts": [{"type": "patchsieve", "product": "teamfighttactics", "version_set": "pbe-global", "parameters": {"platform": "windows"}}],
                "patch_artifacts": [{"id": "teamfighttactics", "tags": ["finisher_videos_1080"]}],
                "excluded_paths": ["TFT/Saved", "Engine/Saved", "TFT/.sentry-native"],
                "dependencies": [{"id": "vanguard"}]
            }]}}
        }
    });
    let (artifact, policy) = resolve_artifact(&config).unwrap();
    assert_eq!(policy.default_locale, "en_US");
    assert!(
        sieve_url(&artifact)
            .unwrap()
            .starts_with("https://sieve.services.riotcdn.net/")
    );
    let url = "https://teamfighttactics.secure.dyn.riotcdn.net/channels/public/releases/1234567890ABCDEF.manifest";
    assert_eq!(resolve_release(&json!({"releases": [{"id": "1234567890ABCDEF", "version": "rls-1.2.3.4", "download": {"url": url}}]})).unwrap().manifest_id, 0x1234567890abcdef);
    assert!(
        resolve_release(
            &json!({"releases": [{"id": "1", "version": "x", "download": {"url": url}}]})
        )
        .is_err()
    );
    assert!(resolve_release(&json!({"releases": [{"id": "1234567890ABCDEF", "version": "x", "download": {"url": "https://example.com/channels/public/releases/1234567890ABCDEF.manifest"}}]})).is_err());
}

#[test]
fn live_discovery_requires_the_explicit_account_region_track() {
    let config = json!({
        "keystone.products.teamfighttactics.patchlines.live": {
            "locale_data": {"available_locales": ["en_US", "pt_BR"], "default_locale": "en_US"},
            "platforms": {"win": {"configurations": [
                {
                    "id": "BR1",
                    "patch_artifacts": [{
                        "id": "teamfighttactics",
                        "type": "patchsieve",
                        "patchsieve": {
                            "product": "teamfighttactics",
                            "version_set": "live-BR1",
                            "parameters": {"artifact_type_id": "client", "platform": "windows"}
                        },
                        "tags": ["videos_pc"]
                    }],
                    "excluded_paths": ["TFT/Saved", "Engine/Saved", "TFT/.sentry-native"],
                    "dependencies": [{"id": "vanguard"}]
                },
                {
                    "id": "NA1",
                    "patch_artifacts": [{
                        "id": "teamfighttactics",
                        "type": "patchsieve",
                        "patchsieve": {
                            "product": "teamfighttactics",
                            "version_set": "live-NA1",
                            "parameters": {"artifact_type_id": "client", "platform": "windows"}
                        },
                        "tags": ["videos_pc"]
                    }],
                    "excluded_paths": ["TFT/Saved", "Engine/Saved", "TFT/.sentry-native"],
                    "dependencies": [{"id": "vanguard"}]
                }
            ]}}
        }
    });
    let br1 = ReleaseTrack::live(LiveRegion::Br1);
    let (artifact, policy) = resolve_artifact_for(&config, br1).unwrap();

    assert_eq!(artifact.version_set, "live-BR1");
    assert_eq!(policy.components, ["videos_pc"]);
    assert_eq!(
        sieve_url_for(&artifact, br1).unwrap(),
        "https://sieve.services.riotcdn.net/api/v1/products/teamfighttactics/version-sets/live-BR1?q%5Bartifact_type_id%5D=client&q%5Bplatform%5D=windows&q%5Bpublished%5D=true"
    );
    assert!(resolve_artifact_for(&config, ReleaseTrack::live(LiveRegion::Euw1)).is_err());
    assert!(resolve_artifact(&config).is_err());
}

#[test]
fn injected_discovery_authenticates_manifest_and_checks_final_hosts() {
    let config = json!({
        "keystone.products.teamfighttactics.patchlines.pbe": {
            "locale_data": {"available_locales": ["en_US"], "default_locale": "en_US"},
            "platforms": {"win": {"configurations": [{
                "id": "global",
                "required_artifacts": [{"type": "patchsieve", "product": "teamfighttactics", "version_set": "pbe-global", "parameters": {}}],
                "patch_artifacts": [{"id": "teamfighttactics", "tags": []}],
                "excluded_paths": ["Engine/Saved", "TFT/.sentry-native", "TFT/Saved"],
                "dependencies": []
            }]}}
        }
    });
    let (manifest, _, _) = synthetic_rman([2, 1]);
    let manifest_url = "https://teamfighttactics.secure.dyn.riotcdn.net/channels/public/releases/123456789ABCDEF0.manifest";
    let releases = json!({"releases": [{"id": "123456789ABCDEF0", "version": "test", "download": {"url": manifest_url}}]});
    let source = Responses(Mutex::new(VecDeque::from([
        MetadataResponse { final_url: "https://clientconfig.rpg.riotgames.com/api/v1/config/public?namespace=keystone.products.teamfighttactics.patchlines".to_string(), bytes: serde_json::to_vec(&config).unwrap() },
        MetadataResponse { final_url: "https://sieve.services.riotcdn.net/api/v1/products/teamfighttactics/version-sets/pbe-global?q%5Bpublished%5D=true".to_string(), bytes: serde_json::to_vec(&releases).unwrap() },
        MetadataResponse { final_url: manifest_url.to_string(), bytes: manifest },
    ])));
    let (release, policy, parsed) = ReleaseInspector::new(&source, &Accept)
        .inspect(&CancellationToken::new(), &mut |_| {})
        .unwrap();
    assert_eq!(release.manifest_id, parsed.id);
    assert_eq!(policy.default_locale, "en_US");
}

#[test]
fn rbun_decode_rejects_content_corruption_and_selection_rejects_links() {
    let content = b"verified chunk";
    let compressed = zstd::encode_all(&content[..], 1).unwrap();
    let id = u64::from_le_bytes(blake3::hash(content).as_bytes()[..8].try_into().unwrap());
    let chunk = RmanChunk {
        id,
        bundle_id: 7,
        offset: 0,
        compressed_size: compressed.len() as u32,
        uncompressed_size: content.len() as u32,
    };
    let mut bytes = compressed;
    bytes.extend(id.to_le_bytes());
    bytes.extend((content.len() as u32).to_le_bytes());
    bytes.extend(chunk.compressed_size.to_le_bytes());
    bytes.extend(7u64.to_le_bytes());
    bytes.extend(1u32.to_le_bytes());
    bytes.extend(1u32.to_le_bytes());
    bytes.extend(b"RBUN");
    let bundle = Bundle {
        id: 7,
        chunks: vec![chunk],
    };
    assert_eq!(decode_chunk(&bytes, &chunk).unwrap(), content);
    spatula::updater::validate_bundle(&bytes, &bundle).unwrap();
    bytes[0] ^= 1;
    assert!(spatula::updater::validate_bundle(&bytes, &bundle).is_err());

    let (raw, _, _) = synthetic_rman([2, 1]);
    let mut manifest = parse_rman(&raw, &Accept).unwrap();
    manifest.flags = BTreeMap::from([(1, "en_US".to_string())]);
    manifest.files[0].link = Some("other".to_string());
    let release = Release {
        manifest_url: "fixture".to_string(),
        manifest_id: manifest.id,
        version: "test".to_string(),
    };
    assert!(select_target(&release, &manifest, "en_US", &[]).is_err());
}

fn rbun_bytes(content: &[u8], uncompressed_size: u32) -> Vec<u8> {
    let compressed = zstd::encode_all(content, 1).unwrap();
    let compressed_len = compressed.len() as u32;
    let id = u64::from_le_bytes(blake3::hash(content).as_bytes()[..8].try_into().unwrap());
    let mut bytes = compressed;
    bytes.extend(id.to_le_bytes());
    bytes.extend(uncompressed_size.to_le_bytes());
    bytes.extend(compressed_len.to_le_bytes());
    bytes.extend(7u64.to_le_bytes());
    bytes.extend(1u32.to_le_bytes());
    bytes.extend(1u32.to_le_bytes());
    bytes.extend(b"RBUN");
    bytes
}

fn file_bundle(content: &[u8], uncompressed_size: u32) -> (RmanChunk, Bundle, Vec<u8>) {
    let compressed = zstd::encode_all(content, 1).unwrap();
    let id = u64::from_le_bytes(blake3::hash(content).as_bytes()[..8].try_into().unwrap());
    let chunk = RmanChunk {
        id,
        bundle_id: 7,
        offset: 0,
        compressed_size: compressed.len() as u32,
        uncompressed_size,
    };
    (
        chunk,
        Bundle {
            id: 7,
            chunks: vec![chunk],
        },
        rbun_bytes(content, uncompressed_size),
    )
}

fn write_bundle(temporary: &tempfile::TempDir, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let path = temporary.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

fn validate(path: &std::path::Path, bundle: &Bundle) -> Result<(), LauncherError> {
    spatula::updater::validate_bundle_file(path, bundle, &CancellationToken::new(), &mut |_| {})
}

#[test]
fn validate_bundle_file_accepts_valid_bundle() {
    let temporary = tempfile::TempDir::new().unwrap();
    let content = b"validated chunk";
    let (chunk, bundle, bytes) = file_bundle(content, content.len() as u32);
    let path = write_bundle(&temporary, "valid.bundle", &bytes);
    validate(&path, &bundle).unwrap();
    assert_eq!(bundle.chunks[0], chunk);
}

#[test]
fn validate_bundle_file_accepts_a_chunk_at_a_nonzero_offset() {
    let temporary = tempfile::TempDir::new().unwrap();
    let contents: [&[u8]; 2] = [b"first compressed chunk", b"second compressed chunk"];
    let mut payload = Vec::new();
    let mut chunks = Vec::new();
    for content in contents {
        let compressed = zstd::encode_all(content, 1).unwrap();
        let id = u64::from_le_bytes(blake3::hash(content).as_bytes()[..8].try_into().unwrap());
        chunks.push(RmanChunk {
            id,
            bundle_id: 9,
            offset: payload.len() as u64,
            compressed_size: compressed.len() as u32,
            uncompressed_size: content.len() as u32,
        });
        payload.extend(compressed);
    }
    let bundle = Bundle {
        id: 9,
        chunks: chunks.clone(),
    };
    let mut bytes = payload;
    for chunk in &chunks {
        bytes.extend(chunk.id.to_le_bytes());
        bytes.extend(chunk.uncompressed_size.to_le_bytes());
        bytes.extend(chunk.compressed_size.to_le_bytes());
    }
    bytes.extend(9u64.to_le_bytes());
    bytes.extend(2u32.to_le_bytes());
    bytes.extend(1u32.to_le_bytes());
    bytes.extend(b"RBUN");
    let path = write_bundle(&temporary, "multi.bundle", &bytes);

    validate(&path, &bundle).unwrap();
}

#[test]
fn validate_bundle_file_rejects_truncated_file() {
    let temporary = tempfile::TempDir::new().unwrap();
    let content = b"validated chunk";
    let (_, bundle, bytes) = file_bundle(content, content.len() as u32);
    let path = write_bundle(&temporary, "truncated.bundle", &bytes[..bytes.len() - 4]);
    assert!(validate(&path, &bundle).is_err());
}

#[test]
fn validate_bundle_file_rejects_over_decompression() {
    let temporary = tempfile::TempDir::new().unwrap();
    let content = b"validated chunk";
    let (_, bundle, bytes) = file_bundle(content, (content.len() as u32) - 1);
    let path = write_bundle(&temporary, "over.bundle", &bytes);
    assert!(validate(&path, &bundle).is_err());
}

#[test]
fn validate_bundle_file_rejects_under_decompression() {
    let temporary = tempfile::TempDir::new().unwrap();
    let content = b"validated chunk";
    let (_, bundle, bytes) = file_bundle(content, (content.len() as u32) + 1);
    let path = write_bundle(&temporary, "under.bundle", &bytes);
    assert!(validate(&path, &bundle).is_err());
}

#[test]
fn validate_bundle_file_rejects_corrupted_compressed_payload() {
    let temporary = tempfile::TempDir::new().unwrap();
    let content = b"validated chunk";
    let (_, bundle, bytes) = file_bundle(content, content.len() as u32);
    let mut corrupted = bytes.clone();
    corrupted[0] ^= 0x01;
    let path = write_bundle(&temporary, "corrupt-payload.bundle", &corrupted);
    assert!(validate(&path, &bundle).is_err());
}

#[test]
fn validate_bundle_file_rejects_corrupted_entry_and_footer() {
    let temporary = tempfile::TempDir::new().unwrap();
    let content = b"validated chunk";
    let (_, bundle, bytes) = file_bundle(content, content.len() as u32);
    let mut entry = bytes.clone();
    let payload = zstd::encode_all(&content[..], 1).unwrap().len();
    entry[payload + 3] ^= 0x01;
    let path = write_bundle(&temporary, "entry.bundle", &entry);
    assert!(validate(&path, &bundle).is_err());

    let mut footer = bytes.clone();
    let last = footer.len() - 1;
    footer[last] = b'x';
    let path = write_bundle(&temporary, "footer.bundle", &footer);
    assert!(validate(&path, &bundle).is_err());
}

#[test]
fn validate_bundle_file_rejects_trailing_invalid_compressed_bytes() {
    let temporary = tempfile::TempDir::new().unwrap();
    let content = b"validated chunk";
    let trailing = b"garbage";
    let compressed = zstd::encode_all(&content[..], 1).unwrap();
    let id = u64::from_le_bytes(blake3::hash(content).as_bytes()[..8].try_into().unwrap());
    let chunk = RmanChunk {
        id,
        bundle_id: 7,
        offset: 0,
        compressed_size: (compressed.len() + trailing.len()) as u32,
        uncompressed_size: content.len() as u32,
    };
    let bundle = Bundle {
        id: 7,
        chunks: vec![chunk],
    };
    let mut bytes = compressed.clone();
    bytes.extend_from_slice(trailing);
    bytes.extend(id.to_le_bytes());
    bytes.extend((content.len() as u32).to_le_bytes());
    bytes.extend(((compressed.len() + trailing.len()) as u32).to_le_bytes());
    bytes.extend(7u64.to_le_bytes());
    bytes.extend(1u32.to_le_bytes());
    bytes.extend(1u32.to_le_bytes());
    bytes.extend(b"RBUN");
    assert_eq!(bytes.len() as u64, bundle.size());
    let path = write_bundle(&temporary, "trailing.bundle", &bytes);
    assert!(validate(&path, &bundle).is_err());
}

#[test]
fn manifest_cache_reuses_authenticated_blob_recovers_from_tampering_and_prunes_stale() {
    let temporary = tempfile::TempDir::new().unwrap();
    let cache_dir = temporary.path().join("cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let stale_path = cache_dir.join("0000000000000001.manifest");
    std::fs::write(&stale_path, b"old manifest").unwrap();

    let config = json!({
        "keystone.products.teamfighttactics.patchlines.pbe": {
            "locale_data": {"available_locales": ["en_US"], "default_locale": "en_US"},
            "platforms": {"win": {"configurations": [{
                "id": "global",
                "required_artifacts": [{"type": "patchsieve", "product": "teamfighttactics", "version_set": "pbe-global", "parameters": {}}],
                "patch_artifacts": [{"id": "teamfighttactics", "tags": []}],
                "excluded_paths": ["Engine/Saved", "TFT/.sentry-native", "TFT/Saved"],
                "dependencies": []
            }]}}
        }
    });
    let (manifest, _, _) = synthetic_rman([2, 1]);
    let manifest_url = "https://teamfighttactics.secure.dyn.riotcdn.net/channels/public/releases/123456789ABCDEF0.manifest";
    let releases = json!({"releases": [{"id": "123456789ABCDEF0", "version": "test", "download": {"url": manifest_url}}]});
    let config_resp = MetadataResponse {
        final_url: "https://clientconfig.rpg.riotgames.com/api/v1/config/public?namespace=keystone.products.teamfighttactics.patchlines".to_string(),
        bytes: serde_json::to_vec(&config).unwrap(),
    };
    let sieve_resp = MetadataResponse {
        final_url: "https://sieve.services.riotcdn.net/api/v1/products/teamfighttactics/version-sets/pbe-global?q%5Bpublished%5D=true".to_string(),
        bytes: serde_json::to_vec(&releases).unwrap(),
    };
    let manifest_resp = MetadataResponse {
        final_url: manifest_url.to_string(),
        bytes: manifest.clone(),
    };

    // 1. Cold miss downloads manifest, caches it, and prunes stale manifest file.
    let cold_source = Responses(Mutex::new(VecDeque::from([
        config_resp.clone(),
        sieve_resp.clone(),
        manifest_resp.clone(),
    ])));
    let (_, _, cold_parsed) = ReleaseInspector::new(&cold_source, &Accept)
        .with_manifest_cache(&cache_dir)
        .inspect(&CancellationToken::new(), &mut |_| {})
        .unwrap();
    let cached_path = cache_dir.join("123456789ABCDEF0.manifest");
    assert!(cached_path.is_file());
    assert!(!stale_path.exists());

    // 2. Warm hit skips manifest HTTP download (only config + sieve queued) while still authenticating.
    let warm_source = Responses(Mutex::new(VecDeque::from([
        config_resp.clone(),
        sieve_resp.clone(),
    ])));
    let (_, _, warm_parsed) = ReleaseInspector::new(&warm_source, &Accept)
        .with_manifest_cache(&cache_dir)
        .inspect(&CancellationToken::new(), &mut |_| {})
        .unwrap();
    assert_eq!(warm_parsed.sha256, cold_parsed.sha256);

    // 3. Tampered signature in cached file fails closed, deletes bad file, and fetches fresh from network.
    let mut tampered = manifest;
    let last = tampered.len() - 1;
    tampered[last] ^= 0xFF;
    std::fs::write(&cached_path, &tampered).unwrap();
    let recover_source = Responses(Mutex::new(VecDeque::from([
        config_resp,
        sieve_resp,
        manifest_resp,
    ])));
    let (_, _, recovered) = ReleaseInspector::new(&recover_source, &Accept)
        .with_manifest_cache(&cache_dir)
        .inspect(&CancellationToken::new(), &mut |_| {})
        .unwrap();
    assert_eq!(recovered.sha256, cold_parsed.sha256);
}

#[cfg(unix)]
#[test]
fn manifest_cache_refuses_symlinked_manifest_file() {
    use std::os::unix::fs::symlink;

    let temporary = tempfile::TempDir::new().unwrap();
    let cache_dir = temporary.path().join("cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let target = temporary.path().join("elsewhere.manifest");
    let (manifest, _, _) = synthetic_rman([2, 1]);
    std::fs::write(&target, &manifest).unwrap();
    symlink(&target, cache_dir.join("123456789ABCDEF0.manifest")).unwrap();

    let config = json!({
        "keystone.products.teamfighttactics.patchlines.pbe": {
            "locale_data": {"available_locales": ["en_US"], "default_locale": "en_US"},
            "platforms": {"win": {"configurations": [{
                "id": "global",
                "required_artifacts": [{"type": "patchsieve", "product": "teamfighttactics", "version_set": "pbe-global", "parameters": {}}],
                "patch_artifacts": [{"id": "teamfighttactics", "tags": []}],
                "excluded_paths": ["Engine/Saved", "TFT/.sentry-native", "TFT/Saved"],
                "dependencies": []
            }]}}
        }
    });
    let manifest_url = "https://teamfighttactics.secure.dyn.riotcdn.net/channels/public/releases/123456789ABCDEF0.manifest";
    let releases = json!({"releases": [{"id": "123456789ABCDEF0", "version": "test", "download": {"url": manifest_url}}]});
    let source = Responses(Mutex::new(VecDeque::from([
        MetadataResponse {
            final_url: "https://clientconfig.rpg.riotgames.com/api/v1/config/public?namespace=keystone.products.teamfighttactics.patchlines".to_string(),
            bytes: serde_json::to_vec(&config).unwrap(),
        },
        MetadataResponse {
            final_url: "https://sieve.services.riotcdn.net/api/v1/products/teamfighttactics/version-sets/pbe-global?q%5Bpublished%5D=true".to_string(),
            bytes: serde_json::to_vec(&releases).unwrap(),
        },
    ])));

    let err = ReleaseInspector::new(&source, &Accept)
        .with_manifest_cache(&cache_dir)
        .inspect(&CancellationToken::new(), &mut |_| {})
        .unwrap_err();
    assert_eq!(err.classification(), FailureCode::UnsafePath);
}

#[test]
fn inspect_target_matches_full_parse_and_rejects_untrusted_inputs() {
    let content_a = b"selected common";
    let content_b = b"selected locale";
    let content_c = b"unselected locale";
    let chunk_a = u64::from_le_bytes(blake3::hash(content_a).as_bytes()[..8].try_into().unwrap());
    let chunk_b = u64::from_le_bytes(blake3::hash(content_b).as_bytes()[..8].try_into().unwrap());
    let chunk_c = u64::from_le_bytes(blake3::hash(content_c).as_bytes()[..8].try_into().unwrap());
    let comp_a = zstd::encode_all(&content_a[..], 1).unwrap();
    let comp_b = zstd::encode_all(&content_b[..], 1).unwrap();
    let comp_c = zstd::encode_all(&content_c[..], 1).unwrap();

    let mut fixture = FlatFixture::new();
    let (bundles, bundle_slots) = fixture.table(1);
    fixture.root(0, bundles);
    let bundle = fixture.object(&[4, 12], 16);
    fixture.point(bundle_slots[0], bundle);
    fixture.u64(bundle + 4, 0xb0);
    let (chunks, chunk_slots) = fixture.table(3);
    fixture.point(bundle + 12, chunks);
    for (idx, (id, comp, raw)) in [
        (chunk_a, comp_a.len(), content_a.len()),
        (chunk_b, comp_b.len(), content_b.len()),
        (chunk_c, comp_c.len(), content_c.len()),
    ]
    .into_iter()
    .enumerate()
    {
        let chunk = fixture.object(&[4, 12, 16], 20);
        fixture.point(chunk_slots[idx], chunk);
        fixture.u64(chunk + 4, id);
        fixture.u32(chunk + 12, comp as u32);
        fixture.u32(chunk + 16, raw as u32);
    }

    // Flags: 1 -> en_US, 2 -> pt_BR, 3 -> shared
    let (flags, flag_slots) = fixture.table(3);
    fixture.root(1, flags);
    for (idx, (flag_id, label)) in [(1u8, "en_US"), (2u8, "pt_BR"), (3u8, "shared")]
        .into_iter()
        .enumerate()
    {
        let flag = fixture.object(&[4, 8], 12);
        fixture.point(flag_slots[idx], flag);
        fixture.data[flag + 7] = flag_id;
        let s = fixture.string(label);
        fixture.point(flag + 8, s);
    }

    // Directories: id 10 = "TFT", id 20 = "Paks" (parent 10)
    let (dirs, dir_slots) = fixture.table(2);
    fixture.root(3, dirs);
    let dir1 = fixture.object(&[4, 0, 12], 16);
    fixture.point(dir_slots[0], dir1);
    fixture.u64(dir1 + 4, 10);
    let d1_name = fixture.string("TFT");
    fixture.point(dir1 + 12, d1_name);
    let dir2 = fixture.object(&[4, 12, 20], 24);
    fixture.point(dir_slots[1], dir2);
    fixture.u64(dir2 + 4, 20);
    fixture.u64(dir2 + 12, 10);
    let d2_name = fixture.string("Paks");
    fixture.point(dir2 + 20, d2_name);

    // Files: 0 = TFT/Paks/common.pak (mask 0), 1 = TFT/Paks/en.pak (mask 1|4), 2 = TFT/Paks/pt.pak (mask 2)
    let (files, file_slots) = fixture.table(3);
    fixture.root(2, files);
    for (idx, (name_str, mask, c_id, len)) in [
        ("common.pak", 0u64, chunk_a, content_a.len()),
        ("en.pak", 1u64 | 4u64, chunk_b, content_b.len()),
        ("pt.pak", 2u64, chunk_c, content_c.len()),
    ]
    .into_iter()
    .enumerate()
    {
        let file = fixture.object(&[4, 12, 20, 24, 28, 0, 0, 36, 0, 0, 0, 0, 0], 40);
        fixture.point(file_slots[idx], file);
        fixture.u64(file + 4, idx as u64 + 1);
        fixture.u64(file + 12, 20);
        fixture.u32(file + 20, len as u32);
        let s = fixture.string(name_str);
        fixture.point(file + 24, s);
        fixture.u64(file + 28, mask);
        let ids = fixture.vector_u64(&[c_id]);
        fixture.point(file + 36, ids);
    }

    for index in 4..6 {
        let (table, _) = fixture.table(0);
        fixture.root(index, table);
    }

    let encoded = zstd::encode_all(&fixture.data[..], 1).unwrap();
    let mut manifest = Vec::new();
    manifest.extend(b"RMAN");
    manifest.extend([2u8, 1u8]);
    manifest.extend((1u16 << 9).to_le_bytes());
    manifest.extend(28u32.to_le_bytes());
    manifest.extend((encoded.len() as u32).to_le_bytes());
    manifest.extend(0x123456789abcdef0_u64.to_le_bytes());
    manifest.extend((fixture.data.len() as u32).to_le_bytes());
    manifest.extend(encoded);
    manifest.extend([0x5a; 256]);

    let temporary = tempfile::TempDir::new().unwrap();
    let cache_dir = temporary.path().join("cache");
    let config = json!({
        "keystone.products.teamfighttactics.patchlines.pbe": {
            "locale_data": {"available_locales": ["en_US", "pt_BR"], "default_locale": "en_US"},
            "platforms": {"win": {"configurations": [{
                "id": "global",
                "required_artifacts": [{"type": "patchsieve", "product": "teamfighttactics", "version_set": "pbe-global", "parameters": {}}],
                "patch_artifacts": [{"id": "teamfighttactics", "tags": ["shared"]}],
                "excluded_paths": ["Engine/Saved", "TFT/.sentry-native", "TFT/Saved"],
                "dependencies": []
            }]}}
        }
    });
    let manifest_url = "https://teamfighttactics.secure.dyn.riotcdn.net/channels/public/releases/123456789ABCDEF0.manifest";
    let releases = json!({"releases": [{"id": "123456789ABCDEF0", "version": "test", "download": {"url": manifest_url}}]});
    let config_resp = MetadataResponse {
        final_url: "https://clientconfig.rpg.riotgames.com/api/v1/config/public?namespace=keystone.products.teamfighttactics.patchlines".to_string(),
        bytes: serde_json::to_vec(&config).unwrap(),
    };
    let sieve_resp = MetadataResponse {
        final_url: "https://sieve.services.riotcdn.net/api/v1/products/teamfighttactics/version-sets/pbe-global?q%5Bpublished%5D=true".to_string(),
        bytes: serde_json::to_vec(&releases).unwrap(),
    };
    let manifest_resp = MetadataResponse {
        final_url: manifest_url.to_string(),
        bytes: manifest.clone(),
    };

    let full_source = Responses(Mutex::new(VecDeque::from([
        config_resp.clone(),
        sieve_resp.clone(),
        manifest_resp.clone(),
    ])));
    let (release_a, policy_a, parsed_manifest) = ReleaseInspector::new(&full_source, &Accept)
        .inspect(&CancellationToken::new(), &mut |_| {})
        .unwrap();
    let expected_target =
        select_target(&release_a, &parsed_manifest, "en_US", &policy_a.components).unwrap();
    assert_eq!(expected_target.files.len(), 2);

    // Cold single-pass inspect_target
    let target_source = Responses(Mutex::new(VecDeque::from([
        config_resp.clone(),
        sieve_resp.clone(),
        manifest_resp.clone(),
    ])));
    let (release_b, policy_b, target_b, raw_b) = ReleaseInspector::new(&target_source, &Accept)
        .with_manifest_cache(&cache_dir)
        .inspect_target("en_US", &CancellationToken::new(), &mut |_| {})
        .unwrap();
    assert_eq!(release_b, release_a);
    assert_eq!(policy_b, policy_a);
    assert_eq!(target_b, expected_target);
    assert_eq!(raw_b, manifest);

    // Warm cached single-pass inspect_target (no manifest HTTP response queued)
    let warm_source = Responses(Mutex::new(VecDeque::from([
        config_resp.clone(),
        sieve_resp.clone(),
    ])));
    let (_, _, target_warm, _) = ReleaseInspector::new(&warm_source, &Accept)
        .with_manifest_cache(&cache_dir)
        .inspect_target("en_US", &CancellationToken::new(), &mut |_| {})
        .unwrap();
    assert_eq!(target_warm, expected_target);

    // Tampered signature rejected fail-closed
    let mut bad_sig = manifest.clone();
    let last = bad_sig.len() - 1;
    bad_sig[last] ^= 0xFF;
    let err = spatula::updater::parse_rman_for_target(
        &bad_sig,
        &Accept,
        spatula::channel::ReleaseTrack::pbe(),
        &release_a,
        "en_US",
        &policy_a.components,
    )
    .unwrap_err();
    assert_eq!(err.classification(), FailureCode::UntrustedRelease);

    // Unlisted locale rejected
    let bad_locale_source = Responses(Mutex::new(VecDeque::from([config_resp, sieve_resp])));
    let err = ReleaseInspector::new(&bad_locale_source, &Accept)
        .with_manifest_cache(&cache_dir)
        .inspect_target("ja_JP", &CancellationToken::new(), &mut |_| {})
        .unwrap_err();
    assert_eq!(err.classification(), FailureCode::UntrustedRelease);
}
