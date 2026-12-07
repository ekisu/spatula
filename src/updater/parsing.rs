use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use zstd::stream::raw::Operation as _;

use rsa::RsaPublicKey;
use rsa::pkcs1v15::{Signature, VerifyingKey};
use rsa::pkcs8::{DecodePublicKey, EncodePublicKey};
use rsa::signature::Verifier;
use rsa::traits::PublicKeyParts;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use url::Url;

use crate::channel::ReleaseTrack;
use crate::error::{FailureCode, LauncherError};
use crate::operation::{CancellationToken, OperationProgress, ProgressStage};

use super::model::{Chunk, EXCLUDED_PATHS, ManagedFile, TrustedTarget};
use super::paths::validate_managed_paths;

const SIGNATURE_SIZE: usize = 256;
const MAX_MANIFEST_COMPRESSED: usize = 128 * 1024 * 1024;
const MAX_MANIFEST_BODY: usize = 512 * 1024 * 1024;
const MAX_TABLE_ENTRIES: usize = 10_000_000;
const BUNDLE_HOST: &str = "teamfighttactics.secure.dyn.riotcdn.net";
const SIEVE_HOST: &str = "sieve.services.riotcdn.net";
const CLIENT_CONFIG_URL: &str = "https://clientconfig.rpg.riotgames.com/api/v1/config/public?namespace=keystone.products.teamfighttactics.patchlines";
const CONFIG_HOST: &str = "clientconfig.rpg.riotgames.com";
const PINNED_KEY_FINGERPRINT: &str =
    "7fe998a6f2c4c5d4a4036ad196a362648f3a6cdae8d3742302cbeaa773e5fd13";
const PINNED_KEY: &str = "-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAy8RV9PzZGEJY/+bCwXXB\nk1S7gHHugS3FF0b2i7/y0iy1jY/Jyl37hakJrjRxvPZ6Gf43yXS9xDIjfjlhHXp9\nSuCX+FL0h2f67vJsLB9j22NMStpsNyY6aB5XKj0mYGDzO7+csj6avh6DCJkTXJUX\neLuH8F07MfUYhOT9NYsS3AW1RYyf3T5Xd0TYc6p5O+3R1P0Np1PA0yfRcLj77oZf\n+LeyCHM4J1mqSH5kYKemvntcYuerZaQgO5ZrcgoYcpgiss3GKnJXhrH/h3IA3eY5\ngt4DQAbwrwImNhiyJp6ldF5LfzCsVP0xr3GwWDBt6SH+YSJCTKmgju/b7uukNh0X\nzwIDAQAB\n-----END PUBLIC KEY-----\n";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PublicPolicy {
    pub default_locale: String,
    pub available_locales: Vec<String>,
    pub components: Vec<String>,
    pub dependencies: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Release {
    pub manifest_url: String,
    pub manifest_id: u64,
    pub version: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Artifact {
    pub product: String,
    pub version_set: String,
    pub parameters: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RmanChunk {
    pub id: u64,
    pub bundle_id: u64,
    pub offset: u64,
    pub compressed_size: u32,
    pub uncompressed_size: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Bundle {
    pub id: u64,
    pub chunks: Vec<RmanChunk>,
}

impl Bundle {
    pub fn payload_size(&self) -> u64 {
        self.chunks
            .iter()
            .map(|chunk| u64::from(chunk.compressed_size))
            .sum()
    }

    pub fn size(&self) -> u64 {
        self.payload_size() + self.chunks.len() as u64 * 16 + 20
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManifestFile {
    pub path: String,
    pub chunk_ids: Vec<u64>,
    pub flags: BTreeSet<String>,
    pub link: Option<String>,
}

#[derive(Clone, Debug)]
pub struct AuthenticatedManifest {
    pub version: [u16; 2],
    pub id: u64,
    pub sha256: String,
    pub bundles: Vec<Bundle>,
    pub chunks: BTreeMap<u64, RmanChunk>,
    pub flags: BTreeMap<u8, String>,
    pub files: Vec<ManifestFile>,
}

pub trait ManifestAuthenticator: Send + Sync {
    fn authenticate(&self, signed: &[u8], signature: &[u8]) -> Result<(), LauncherError>;
}

pub struct PinnedRmanKey(RsaPublicKey);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MetadataResponse {
    pub final_url: String,
    pub bytes: Vec<u8>,
}

pub trait PublicMetadataSource: Send + Sync {
    fn get(&self, url: &str, maximum_bytes: usize) -> Result<MetadataResponse, LauncherError>;
}

pub struct ReleaseInspector<'a> {
    source: &'a dyn PublicMetadataSource,
    authenticator: &'a dyn ManifestAuthenticator,
    track: ReleaseTrack,
    manifest_cache_dir: Option<&'a Path>,
}

impl<'a> ReleaseInspector<'a> {
    pub fn new(
        source: &'a dyn PublicMetadataSource,
        authenticator: &'a dyn ManifestAuthenticator,
    ) -> Self {
        Self {
            source,
            authenticator,
            track: ReleaseTrack::pbe(),
            manifest_cache_dir: None,
        }
    }

    pub fn for_track(
        source: &'a dyn PublicMetadataSource,
        authenticator: &'a dyn ManifestAuthenticator,
        track: ReleaseTrack,
    ) -> Self {
        Self {
            source,
            authenticator,
            track,
            manifest_cache_dir: None,
        }
    }

    pub fn with_manifest_cache(mut self, cache_dir: &'a Path) -> Self {
        self.manifest_cache_dir = Some(cache_dir);
        self
    }

    fn discover_release(
        &self,
        cancellation: &CancellationToken,
        step: &mut dyn FnMut(u64),
    ) -> Result<(Release, PublicPolicy), LauncherError> {
        cancellation_point(cancellation)?;
        let config = self.source.get(CLIENT_CONFIG_URL, 16 * 1024 * 1024)?;
        cancellation_point(cancellation)?;
        checked_https(&config.final_url, CONFIG_HOST)?;
        if config.final_url != CLIENT_CONFIG_URL {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        if config.bytes.len() > 16 * 1024 * 1024 {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let config: Value = serde_json::from_slice(&config.bytes)
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        let (artifact, policy) = resolve_artifact_for(&config, self.track)?;
        let release_url = sieve_url_for(&artifact, self.track)?;
        step(1);
        let releases = self.source.get(&release_url, 16 * 1024 * 1024)?;
        cancellation_point(cancellation)?;
        checked_https(&releases.final_url, SIEVE_HOST)?;
        if releases.final_url != release_url {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        if releases.bytes.len() > 16 * 1024 * 1024 {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let releases: Value = serde_json::from_slice(&releases.bytes)
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        let release = resolve_release(&releases)?;
        step(2);
        Ok((release, policy))
    }

    pub fn inspect(
        &self,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<(Release, PublicPolicy, AuthenticatedManifest), LauncherError> {
        let mut step = |completed| {
            progress(OperationProgress {
                stage: ProgressStage::Inspect,
                completed,
                total: Some(3),
            })
        };
        let (release, policy) = self.discover_release(cancellation, &mut step)?;
        if let Some(cache_dir) = self.manifest_cache_dir
            && let Some(cached_bytes) =
                try_read_cached_manifest_bytes(cache_dir, release.manifest_id)?
        {
            match parse_rman(&cached_bytes, self.authenticator) {
                Ok(manifest) if manifest.id == release.manifest_id => {
                    step(3);
                    return Ok((release, policy, manifest));
                }
                _ => {
                    let _ = std::fs::remove_file(
                        cache_dir.join(manifest_cache_filename(release.manifest_id)),
                    );
                }
            }
        }
        let raw = self.source.get(
            &release.manifest_url,
            MAX_MANIFEST_COMPRESSED + SIGNATURE_SIZE + 28,
        )?;
        cancellation_point(cancellation)?;
        if raw.final_url != release.manifest_url
            || raw.bytes.len() > MAX_MANIFEST_COMPRESSED + SIGNATURE_SIZE + 28
        {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let manifest = parse_rman(&raw.bytes, self.authenticator)?;
        if manifest.id != release.manifest_id {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        if let Some(cache_dir) = self.manifest_cache_dir
            && let Err(error) = store_cached_manifest(cache_dir, release.manifest_id, &raw.bytes)
        {
            log::warn!("manifest cache write failed: {}", error.code());
        }
        step(3);
        Ok((release, policy, manifest))
    }

    pub fn inspect_target(
        &self,
        locale: &str,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(OperationProgress),
    ) -> Result<(Release, PublicPolicy, TrustedTarget, Vec<u8>), LauncherError> {
        let mut step = |completed| {
            progress(OperationProgress {
                stage: ProgressStage::Inspect,
                completed,
                total: Some(3),
            })
        };
        let (release, policy) = self.discover_release(cancellation, &mut step)?;
        if !policy
            .available_locales
            .iter()
            .any(|candidate| candidate == locale)
        {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        if let Some(cache_dir) = self.manifest_cache_dir
            && let Some(cached_bytes) =
                try_read_cached_manifest_bytes(cache_dir, release.manifest_id)?
        {
            match parse_rman_for_target(
                &cached_bytes,
                self.authenticator,
                self.track,
                &release,
                locale,
                &policy.components,
            ) {
                Ok(target) => {
                    step(3);
                    return Ok((release, policy, target, cached_bytes));
                }
                Err(_) => {
                    let _ = std::fs::remove_file(
                        cache_dir.join(manifest_cache_filename(release.manifest_id)),
                    );
                }
            }
        }
        let raw = self.source.get(
            &release.manifest_url,
            MAX_MANIFEST_COMPRESSED + SIGNATURE_SIZE + 28,
        )?;
        cancellation_point(cancellation)?;
        if raw.final_url != release.manifest_url
            || raw.bytes.len() > MAX_MANIFEST_COMPRESSED + SIGNATURE_SIZE + 28
        {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let target = parse_rman_for_target(
            &raw.bytes,
            self.authenticator,
            self.track,
            &release,
            locale,
            &policy.components,
        )?;
        if let Some(cache_dir) = self.manifest_cache_dir
            && let Err(error) = store_cached_manifest(cache_dir, release.manifest_id, &raw.bytes)
        {
            log::warn!("manifest cache write failed: {}", error.code());
        }
        step(3);
        Ok((release, policy, target, raw.bytes))
    }
}

const MAX_MANIFEST_RAW_BYTES: usize = MAX_MANIFEST_COMPRESSED + SIGNATURE_SIZE + 28;
static MANIFEST_CACHE_TMP_COUNTER: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn manifest_cache_filename(manifest_id: u64) -> String {
    format!("{manifest_id:016X}.manifest")
}

fn check_manifest_cache_dir(cache_dir: &Path) -> Result<bool, LauncherError> {
    match std::fs::symlink_metadata(cache_dir) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            Err(LauncherError::of(FailureCode::UnsafePath))
        }
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Ok(false),
    }
}

fn try_read_cached_manifest_bytes(
    cache_dir: &Path,
    manifest_id: u64,
) -> Result<Option<Vec<u8>>, LauncherError> {
    if !check_manifest_cache_dir(cache_dir)? {
        return Ok(None);
    }
    let path = cache_dir.join(manifest_cache_filename(manifest_id));
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Ok(None),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(LauncherError::of(FailureCode::UnsafePath));
    }
    if metadata.len() as usize > MAX_MANIFEST_RAW_BYTES {
        let _ = std::fs::remove_file(&path);
        return Ok(None);
    }
    let Ok(bytes) = std::fs::read(&path) else {
        return Ok(None);
    };
    if bytes.len() > MAX_MANIFEST_RAW_BYTES {
        let _ = std::fs::remove_file(&path);
        return Ok(None);
    }
    Ok(Some(bytes))
}

fn store_cached_manifest(
    cache_dir: &Path,
    manifest_id: u64,
    raw_bytes: &[u8],
) -> Result<(), LauncherError> {
    if !check_manifest_cache_dir(cache_dir)? {
        std::fs::create_dir_all(cache_dir)
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        if !check_manifest_cache_dir(cache_dir)? {
            return Err(LauncherError::of(FailureCode::UnsafePath));
        }
    }
    let target_name = manifest_cache_filename(manifest_id);
    let target_path = cache_dir.join(&target_name);
    if let Ok(meta) = std::fs::symlink_metadata(&target_path)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        return Err(LauncherError::of(FailureCode::UnsafePath));
    }
    let counter = MANIFEST_CACHE_TMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_path = cache_dir.join(format!(
        ".{target_name}.{}.{counter}.tmp",
        std::process::id()
    ));
    let write_result = (|| -> Result<(), LauncherError> {
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        file.write_all(raw_bytes)
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        file.flush()
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        drop(file);
        if std::fs::rename(&tmp_path, &target_path).is_err() {
            let _ = std::fs::remove_file(&target_path);
            std::fs::rename(&tmp_path, &target_path)
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        }
        Ok(())
    })();
    if write_result.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
        return write_result;
    }
    if let Ok(entries) = std::fs::read_dir(cache_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if name_str != target_name
                && name_str.ends_with(".manifest")
                && name_str.len() == 16 + ".manifest".len()
                && name_str[..16].bytes().all(|byte| byte.is_ascii_hexdigit())
                && entry
                    .file_type()
                    .is_ok_and(|ft| ft.is_file() && !ft.is_symlink())
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    Ok(())
}

impl PinnedRmanKey {
    pub fn load() -> Result<Self, LauncherError> {
        let key = RsaPublicKey::from_public_key_pem(PINNED_KEY)
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        let der = key
            .to_public_key_der()
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        if key.size() != SIGNATURE_SIZE
            || format!("{:x}", Sha256::digest(der.as_ref())) != PINNED_KEY_FINGERPRINT
        {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        Ok(Self(key))
    }
}

impl ManifestAuthenticator for PinnedRmanKey {
    fn authenticate(&self, signed: &[u8], signature: &[u8]) -> Result<(), LauncherError> {
        let signature = Signature::try_from(signature)
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        VerifyingKey::<Sha256>::new(self.0.clone())
            .verify(signed, &signature)
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))
    }
}

struct RmanHeader<'a> {
    version: [u16; 2],
    id: u64,
    signed: &'a [u8],
    signature: &'a [u8],
    compressed: &'a [u8],
    body_size: usize,
}

fn parse_rman_header(data: &[u8]) -> Result<RmanHeader<'_>, LauncherError> {
    if data.len() < 28 + SIGNATURE_SIZE || &data[..4] != b"RMAN" {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let major = data[4];
    let minor = data[5];
    if !matches!((major, minor), (2, 0) | (2, 1)) {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let flags = le_u16(data, 6)?;
    let offset = le_u32(data, 8)? as usize;
    let compressed_size = le_u32(data, 12)? as usize;
    let id = le_u64(data, 16)?;
    let body_size = le_u32(data, 24)? as usize;
    let end = offset
        .checked_add(compressed_size)
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
    if flags & (1 << 9) == 0
        || offset < 28
        || compressed_size > MAX_MANIFEST_COMPRESSED
        || body_size > MAX_MANIFEST_BODY
        || end.checked_add(SIGNATURE_SIZE) != Some(data.len())
    {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    Ok(RmanHeader {
        version: [major.into(), minor.into()],
        id,
        signed: &data[..end],
        signature: &data[end..],
        compressed: &data[offset..end],
        body_size,
    })
}

pub fn parse_rman(
    data: &[u8],
    authenticator: &dyn ManifestAuthenticator,
) -> Result<AuthenticatedManifest, LauncherError> {
    let header = parse_rman_header(data)?;
    authenticator.authenticate(header.signed, header.signature)?;
    let body = decompress_manifest(header.compressed, header.body_size)?;
    let mut manifest = parse_body(&body, header.version, header.id)?;
    manifest.sha256 = format!("{:x}", Sha256::digest(data));
    Ok(manifest)
}

pub fn parse_rman_for_target(
    data: &[u8],
    authenticator: &dyn ManifestAuthenticator,
    track: ReleaseTrack,
    release: &Release,
    locale: &str,
    components: &[String],
) -> Result<TrustedTarget, LauncherError> {
    if components.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let header = parse_rman_header(data)?;
    if header.id != release.manifest_id {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    authenticator.authenticate(header.signed, header.signature)?;
    let body = decompress_manifest(header.compressed, header.body_size)?;
    let manifest_sha256 = format!("{:x}", Sha256::digest(data));
    parse_body_for_target(
        &body,
        header.version,
        track,
        release,
        locale,
        components,
        manifest_sha256,
    )
}

fn decompress_manifest(encoded: &[u8], expected: usize) -> Result<Vec<u8>, LauncherError> {
    const SEEK_MAGIC: [u8; 4] = 0x8f92eab1_u32.to_le_bytes();
    if !encoded.ends_with(&SEEK_MAGIC) {
        return decode_zstd(encoded, expected);
    }
    if encoded.len() < 17 {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let frame_count = le_u32(encoded, encoded.len() - 9)? as usize;
    let descriptor = encoded[encoded.len() - 5];
    if frame_count == 0 || descriptor & 0x7f != 0 {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let entry_size = if descriptor & 0x80 != 0 { 12 } else { 8 };
    let table_size = frame_count
        .checked_mul(entry_size)
        .and_then(|value| value.checked_add(17))
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
    if table_size > encoded.len() {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let table = encoded.len() - table_size;
    if le_u32(encoded, table)? != 0x184d2a5e
        || le_u32(encoded, table + 4)? as usize != table_size - 8
    {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let mut compressed_total = 0usize;
    let mut output_total = 0usize;
    let mut entries = Vec::with_capacity(frame_count);
    for index in 0..frame_count {
        let at = table + 8 + index * entry_size;
        let compressed = le_u32(encoded, at)? as usize;
        let output = le_u32(encoded, at + 4)? as usize;
        if compressed == 0 {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        compressed_total = compressed_total
            .checked_add(compressed)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        output_total = output_total
            .checked_add(output)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        entries.push((compressed, output));
    }
    if compressed_total != table || output_total != expected {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let mut cursor = 0;
    let mut result = Vec::with_capacity(expected);
    let mut raw = zstd::stream::raw::Decoder::new()
        .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    for (compressed, output) in entries {
        decode_zstd_into(
            &mut raw,
            &encoded[cursor..cursor + compressed],
            output,
            &mut result,
        )?;
        cursor += compressed;
    }
    Ok(result)
}

fn decode_zstd_into(
    raw: &mut zstd::stream::raw::Decoder<'_>,
    encoded: &[u8],
    expected: usize,
    dest: &mut Vec<u8>,
) -> Result<(), LauncherError> {
    raw.reinit()
        .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    let base = dest.len();
    dest.resize(base + expected, 0);
    let mut in_pos = 0usize;
    let mut out_pos = 0usize;
    loop {
        let status = raw
            .run_on_buffers(
                &encoded[in_pos..],
                &mut dest[base + out_pos..base + expected],
            )
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        in_pos += status.bytes_read;
        out_pos += status.bytes_written;
        if status.remaining == 0 {
            if in_pos != encoded.len() || out_pos != expected {
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
            return Ok(());
        }
        if status.bytes_read == 0 && status.bytes_written == 0 {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        if out_pos == expected && status.remaining > 0 {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
    }
}

#[derive(Default)]
struct FastU64Hasher(u64);

impl std::hash::Hasher for FastU64Hasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = self.0.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(byte);
        }
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.0 = value.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

#[derive(Default)]
struct FastU64BuildHasher;

impl std::hash::BuildHasher for FastU64BuildHasher {
    type Hasher = FastU64Hasher;

    #[inline]
    fn build_hasher(&self) -> Self::Hasher {
        FastU64Hasher(0)
    }
}

fn decode_zstd(encoded: &[u8], expected: usize) -> Result<Vec<u8>, LauncherError> {
    if expected > MAX_MANIFEST_BODY {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let mut raw = zstd::stream::raw::Decoder::new()
        .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    let mut result = Vec::with_capacity(expected);
    decode_zstd_into(&mut raw, encoded, expected, &mut result)?;
    Ok(result)
}

fn parse_body(
    body: &[u8],
    version: [u16; 2],
    id: u64,
) -> Result<AuthenticatedManifest, LauncherError> {
    let mut reader = Reader::new(body);
    let header = reader.i32()?;
    if header < 0 {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    reader.skip(header as usize)?;
    let base = reader.position();
    let mut offsets = [0usize; 6];
    for (index, target) in offsets.iter_mut().enumerate() {
        let slot = base + index * 4;
        let relative = reader.i32_at(slot)?;
        *target = relative_position(slot, relative, body.len())?;
    }

    let bundle_count = reader.table_len(offsets[0])?;
    let mut bundles = Vec::with_capacity(bundle_count);
    let mut total_chunks = 0usize;
    for index in 0..bundle_count {
        let position = reader.table_entry(offsets[0], index)?;
        let fields = reader.fields::<2>(position)?;
        let bundle_id = reader.required_u64(position, &fields, 0)?;
        let chunks_position = reader.required_relative(position, &fields, 1)?;
        let chunk_count = reader.table_len(chunks_position)?;
        let mut chunks = Vec::with_capacity(chunk_count);
        let mut offset = 0u64;
        for chunk_index in 0..chunk_count {
            let chunk_position = reader.table_entry(chunks_position, chunk_index)?;
            let fields = reader.fields::<3>(chunk_position)?;
            let chunk = RmanChunk {
                id: reader.required_u64(chunk_position, &fields, 0)?,
                bundle_id,
                offset,
                compressed_size: reader.required_u32(chunk_position, &fields, 1)?,
                uncompressed_size: reader.required_u32(chunk_position, &fields, 2)?,
            };
            offset = offset
                .checked_add(u64::from(chunk.compressed_size))
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
            chunks.push(chunk);
        }
        total_chunks += chunks.len();
        bundles.push(Bundle {
            id: bundle_id,
            chunks,
        });
    }
    let mut chunk_index: HashMap<u64, RmanChunk, FastU64BuildHasher> =
        HashMap::with_capacity_and_hasher(total_chunks, FastU64BuildHasher);
    for chunk in bundles.iter().flat_map(|bundle| &bundle.chunks) {
        if let Some(old) = chunk_index.insert(chunk.id, *chunk)
            && (old.compressed_size != chunk.compressed_size
                || old.uncompressed_size != chunk.uncompressed_size)
        {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
    }

    let mut flags = BTreeMap::new();
    let flag_count = reader.table_len(offsets[1])?;
    for index in 0..flag_count {
        let position = reader.table_entry(offsets[1], index)?;
        let id = *body
            .get(position + 7)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        let relative = reader.i32_at(position + 8)?;
        let string_at = relative_position(position + 8, relative, body.len())?;
        flags.insert(id, reader.string_at(string_at)?);
    }

    let file_count = reader.table_len(offsets[2])?;
    let mut raw_files = Vec::with_capacity(file_count);
    for index in 0..file_count {
        let position = reader.table_entry(offsets[2], index)?;
        let fields = reader.fields::<13>(position)?;
        let directory = reader.optional_u64(position, &fields, 1)?;
        let name = reader.required_string(position, &fields, 3)?;
        let mask = reader.optional_u64(position, &fields, 4)?.unwrap_or(0);
        let chunks_at = reader.required_relative(position, &fields, 7)?;
        let count = reader.u32_at(chunks_at)? as usize;
        if count > MAX_TABLE_ENTRIES || count > body.len().saturating_sub(chunks_at + 4) / 8 {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let ids_start = chunks_at + 4;
        let ids_slice = &body[ids_start..ids_start + count * 8];
        let ids: Vec<u64> = ids_slice
            .as_chunks::<8>()
            .0
            .iter()
            .map(|&bytes| u64::from_le_bytes(bytes))
            .collect();
        let link = reader.optional_string(position, &fields, 9)?;
        raw_files.push((name, directory, mask, ids, link));
    }

    let dir_count = reader.table_len(offsets[3])?;
    let mut directories: HashMap<u64, (String, Option<u64>), FastU64BuildHasher> =
        HashMap::with_capacity_and_hasher(dir_count, FastU64BuildHasher);
    for index in 0..dir_count {
        let position = reader.table_entry(offsets[3], index)?;
        let fields = reader.fields::<3>(position)?;
        let directory_id = reader.optional_u64(position, &fields, 0)?.unwrap_or(0);
        let parent = reader.optional_u64(position, &fields, 1)?;
        let name = reader.required_string(position, &fields, 2)?;
        directories.insert(directory_id, (name, parent));
    }

    let mut files = Vec::with_capacity(raw_files.len());
    for (name, mut directory, mask, chunk_ids, link) in raw_files {
        let mut parts = vec![name];
        let mut visited = BTreeSet::new();
        while let Some(directory_id) = directory {
            if !visited.insert(directory_id) {
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
            let (name, parent) = directories
                .get(&directory_id)
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
            parts.push(name.clone());
            directory = *parent;
        }
        if chunk_ids
            .iter()
            .any(|chunk| !chunk_index.contains_key(chunk))
        {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let mut file_flags = BTreeSet::new();
        for bit in 0..64 {
            if mask & (1_u64 << bit) != 0 {
                file_flags.insert(
                    flags
                        .get(&((bit + 1) as u8))
                        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?
                        .clone(),
                );
            }
        }
        parts.reverse();
        files.push(ManifestFile {
            path: parts.join("/"),
            chunk_ids,
            flags: file_flags,
            link,
        });
    }
    validate_managed_paths(files.iter().map(|file| file.path.as_str()))
        .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    // Bulk-load BTreeMap from sorted vector (O(N) leaf construction vs O(N log N) random inserts).
    let mut sorted_chunks: Vec<(u64, RmanChunk)> = chunk_index.into_iter().collect();
    sorted_chunks.sort_unstable_by_key(|(id, _)| *id);
    let chunks: BTreeMap<u64, RmanChunk> = sorted_chunks.into_iter().collect();
    Ok(AuthenticatedManifest {
        version,
        id,
        sha256: String::new(),
        bundles,
        chunks,
        flags,
        files,
    })
}

fn parse_body_for_target(
    body: &[u8],
    version: [u16; 2],
    track: ReleaseTrack,
    release: &Release,
    locale: &str,
    components: &[String],
    manifest_sha256: String,
) -> Result<TrustedTarget, LauncherError> {
    let mut reader = Reader::new(body);
    let header = reader.i32()?;
    if header < 0 {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    reader.skip(header as usize)?;
    let base = reader.position();
    let mut offsets = [0usize; 6];
    for (index, target) in offsets.iter_mut().enumerate() {
        let slot = base + index * 4;
        let relative = reader.i32_at(slot)?;
        *target = relative_position(slot, relative, body.len())?;
    }

    let bundle_count = reader.table_len(offsets[0])?;
    let mut bundle_chunks = Vec::with_capacity(bundle_count);
    let mut total_chunks = 0usize;
    for index in 0..bundle_count {
        let position = reader.table_entry(offsets[0], index)?;
        let fields = reader.fields::<2>(position)?;
        let _bundle_id = reader.required_u64(position, &fields, 0)?;
        let chunks_position = reader.required_relative(position, &fields, 1)?;
        let chunk_count = reader.table_len(chunks_position)?;
        total_chunks = total_chunks
            .checked_add(chunk_count)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        bundle_chunks.push((chunks_position, chunk_count));
    }
    let mut chunk_sizes: HashMap<u64, (u32, u32), FastU64BuildHasher> =
        HashMap::with_capacity_and_hasher(total_chunks, FastU64BuildHasher);
    for (chunks_position, chunk_count) in bundle_chunks {
        let mut offset = 0u64;
        for chunk_index in 0..chunk_count {
            let chunk_position = reader.table_entry(chunks_position, chunk_index)?;
            let fields = reader.fields::<3>(chunk_position)?;
            let chunk_id = reader.required_u64(chunk_position, &fields, 0)?;
            let compressed_size = reader.required_u32(chunk_position, &fields, 1)?;
            let uncompressed_size = reader.required_u32(chunk_position, &fields, 2)?;
            offset = offset
                .checked_add(u64::from(compressed_size))
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
            if let Some(old) = chunk_sizes.insert(chunk_id, (compressed_size, uncompressed_size))
                && old != (compressed_size, uncompressed_size)
            {
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
        }
    }

    let mut flags = BTreeMap::new();
    let flag_count = reader.table_len(offsets[1])?;
    for index in 0..flag_count {
        let position = reader.table_entry(offsets[1], index)?;
        let flag_id = *body
            .get(position + 7)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        let relative = reader.i32_at(position + 8)?;
        let string_at = relative_position(position + 8, relative, body.len())?;
        flags.insert(flag_id, reader.str_at(string_at)?);
    }
    let selectors = std::iter::once(locale)
        .chain(components.iter().map(String::as_str))
        .collect::<BTreeSet<_>>();
    let available = flags.values().copied().collect::<BTreeSet<_>>();
    if !selectors.is_subset(&available) {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let mut valid_flag_mask = 0u64;
    let mut selector_mask = 0u64;
    for bit in 0..64u8 {
        if let Some(&name) = flags.get(&(bit + 1)) {
            valid_flag_mask |= 1_u64 << bit;
            if selectors.contains(name) {
                selector_mask |= 1_u64 << bit;
            }
        }
    }

    let dir_count = reader.table_len(offsets[3])?;
    let mut directories: HashMap<u64, (&str, Option<u64>), FastU64BuildHasher> =
        HashMap::with_capacity_and_hasher(dir_count, FastU64BuildHasher);
    for index in 0..dir_count {
        let position = reader.table_entry(offsets[3], index)?;
        let fields = reader.fields::<3>(position)?;
        let directory_id = reader.optional_u64(position, &fields, 0)?.unwrap_or(0);
        let parent = reader.optional_u64(position, &fields, 1)?;
        let name = reader.required_str(position, &fields, 2)?;
        directories.insert(directory_id, (name, parent));
    }

    let file_count = reader.table_len(offsets[2])?;
    let mut selected_files = Vec::with_capacity(file_count);
    let mut unselected_paths = Vec::new();
    let mut parts: Vec<&str> = Vec::with_capacity(16);
    let mut visited: HashSet<u64, FastU64BuildHasher> =
        HashSet::with_capacity_and_hasher(16, FastU64BuildHasher);
    for index in 0..file_count {
        let position = reader.table_entry(offsets[2], index)?;
        let fields = reader.fields::<13>(position)?;
        let mut directory = reader.optional_u64(position, &fields, 1)?;
        let name = reader.required_str(position, &fields, 3)?;
        let mask = reader.optional_u64(position, &fields, 4)?.unwrap_or(0);
        let chunks_at = reader.required_relative(position, &fields, 7)?;
        let count = reader.u32_at(chunks_at)? as usize;
        if count > MAX_TABLE_ENTRIES || count > body.len().saturating_sub(chunks_at + 4) / 8 {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let ids_start = chunks_at + 4;
        let ids_slice = &body[ids_start..ids_start + count * 8];
        let link = reader.optional_str(position, &fields, 9)?;

        if mask & !valid_flag_mask != 0 {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }

        parts.clear();
        parts.push(name);
        visited.clear();
        while let Some(directory_id) = directory {
            if !visited.insert(directory_id) {
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
            let &(dir_name, parent) = directories
                .get(&directory_id)
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
            parts.push(dir_name);
            directory = parent;
        }
        parts.reverse();
        let path = parts.join("/");

        let is_selected = mask == 0 || (mask & selector_mask) != 0;
        if is_selected {
            if link.is_some() {
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
            let mut chunks = Vec::with_capacity(count);
            for &bytes in ids_slice.as_chunks::<8>().0 {
                let chunk_id = u64::from_le_bytes(bytes);
                let &(_, uncompressed_size) = chunk_sizes
                    .get(&chunk_id)
                    .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
                chunks.push(Chunk {
                    id: chunk_id,
                    size: u64::from(uncompressed_size),
                });
            }
            let mut file_flags = BTreeSet::new();
            let mut rem = mask;
            while rem != 0 {
                let bit = rem.trailing_zeros() as u8;
                rem &= rem - 1;
                let &flag_name = flags
                    .get(&(bit + 1))
                    .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
                file_flags.insert(flag_name.to_owned());
            }
            selected_files.push(ManagedFile {
                path,
                chunks,
                flags: file_flags,
            });
        } else {
            for &bytes in ids_slice.as_chunks::<8>().0 {
                let chunk_id = u64::from_le_bytes(bytes);
                if !chunk_sizes.contains_key(&chunk_id) {
                    return Err(LauncherError::of(FailureCode::UntrustedRelease));
                }
            }
            unselected_paths.push(path);
        }
    }
    validate_managed_paths(
        selected_files
            .iter()
            .map(|file| file.path.as_str())
            .chain(unselected_paths.iter().map(String::as_str)),
    )
    .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    selected_files.sort_by_key(|file| file.path.to_ascii_lowercase());
    let target = TrustedTarget {
        channel: track.channel(),
        version_set: track.version_set(),
        release_id: release.manifest_id,
        release_version: release.version.clone(),
        manifest_sha256,
        rman_version: version,
        locale: locale.to_string(),
        components: components.to_vec(),
        files: selected_files,
    };
    target.validate()?;
    Ok(target)
}

pub fn select_target(
    release: &Release,
    manifest: &AuthenticatedManifest,
    locale: &str,
    components: &[String],
) -> Result<TrustedTarget, LauncherError> {
    select_target_for(ReleaseTrack::pbe(), release, manifest, locale, components)
}

pub fn select_target_for(
    track: ReleaseTrack,
    release: &Release,
    manifest: &AuthenticatedManifest,
    locale: &str,
    components: &[String],
) -> Result<TrustedTarget, LauncherError> {
    if release.manifest_id != manifest.id || components.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let selectors = std::iter::once(locale)
        .chain(components.iter().map(String::as_str))
        .collect::<BTreeSet<_>>();
    let available = manifest
        .flags
        .values()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    if !selectors.is_subset(&available) {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let selected: Vec<&ManifestFile> = manifest
        .files
        .iter()
        .filter(|file| {
            file.flags.is_empty()
                || file
                    .flags
                    .iter()
                    .any(|flag| selectors.contains(flag.as_str()))
        })
        .collect();
    let total_refs: usize = selected.iter().map(|file| file.chunk_ids.len()).sum();
    let fast_sizes = (total_refs > 4096 && manifest.chunks.len() > 256).then(|| {
        let mut sizes: HashMap<u64, u32, FastU64BuildHasher> =
            HashMap::with_capacity_and_hasher(manifest.chunks.len(), FastU64BuildHasher);
        for (&id, chunk) in &manifest.chunks {
            sizes.insert(id, chunk.uncompressed_size);
        }
        sizes
    });
    let mut files = Vec::with_capacity(selected.len());
    for file in selected {
        if file.link.is_some() {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let mut chunks = Vec::with_capacity(file.chunk_ids.len());
        if let Some(sizes) = &fast_sizes {
            for &id in &file.chunk_ids {
                let &size = sizes
                    .get(&id)
                    .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
                chunks.push(Chunk {
                    id,
                    size: u64::from(size),
                });
            }
        } else {
            for &id in &file.chunk_ids {
                let chunk = manifest
                    .chunks
                    .get(&id)
                    .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
                chunks.push(Chunk {
                    id,
                    size: u64::from(chunk.uncompressed_size),
                });
            }
        }
        files.push(ManagedFile {
            path: file.path.clone(),
            chunks,
            flags: file.flags.clone(),
        });
    }
    files.sort_by_key(|file| file.path.to_ascii_lowercase());
    let target = TrustedTarget {
        channel: track.channel(),
        version_set: track.version_set(),
        release_id: release.manifest_id,
        release_version: release.version.clone(),
        manifest_sha256: manifest.sha256.clone(),
        rman_version: manifest.version,
        locale: locale.to_string(),
        components: components.to_vec(),
        files,
    };
    target.validate()?;
    Ok(target)
}

pub fn resolve_artifact(config: &Value) -> Result<(Artifact, PublicPolicy), LauncherError> {
    resolve_artifact_for(config, ReleaseTrack::pbe())
}

pub fn resolve_artifact_for(
    config: &Value,
    track: ReleaseTrack,
) -> Result<(Artifact, PublicPolicy), LauncherError> {
    let patchline = config
        .get(track.channel().namespace())
        .and_then(Value::as_object)
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
    let globals = configurations_by_id(patchline, track.configuration_id())?;
    if globals.len() != 1 {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let global = &globals[0];
    let mut candidates = Vec::new();
    walk_objects(&Value::Object(global.clone()), &mut |object| {
        let nested = object.get("patchsieve").and_then(Value::as_object);
        let kind = object
            .get("type")
            .or_else(|| object.get("artifact_type"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        if kind.eq_ignore_ascii_case("patchsieve") || nested.is_some() {
            let mut merged = object.clone();
            if let Some(nested) = nested {
                merged.extend(nested.clone());
            }
            if merged
                .get("product")
                .or_else(|| merged.get("product_id"))
                .is_some()
                && merged
                    .get("version_set")
                    .or_else(|| merged.get("versionSet"))
                    .or_else(|| merged.get("version_set_id"))
                    .is_some()
            {
                candidates.push(merged);
            }
        }
    });
    if candidates.len() != 1 {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let candidate = &candidates[0];
    let product = string_alias(candidate, &["product", "product_id"])?;
    let version_set = string_alias(candidate, &["version_set", "versionSet", "version_set_id"])?;
    if product != "teamfighttactics" || version_set != track.version_set() {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let parameters = candidate
        .get("parameters")
        .or_else(|| candidate.get("params"))
        .and_then(Value::as_object)
        .map(string_map)
        .transpose()?
        .unwrap_or_default();

    let locale_data = patchline
        .get("locale_data")
        .and_then(Value::as_object)
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
    let available_locales = string_array(locale_data.get("available_locales"))?;
    let default_locale = locale_data
        .get("default_locale")
        .and_then(Value::as_str)
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?
        .to_string();
    if available_locales.is_empty() || !available_locales.contains(&default_locale) {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let artifacts = global
        .get("patch_artifacts")
        .and_then(Value::as_array)
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
    let matching = artifacts
        .iter()
        .filter_map(Value::as_object)
        .filter(|item| item.get("id").and_then(Value::as_str) == Some("teamfighttactics"))
        .collect::<Vec<_>>();
    if matching.len() != 1 {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let mut components = string_array(matching[0].get("tags"))?;
    components.sort();
    components.dedup();
    let mut excluded = string_array(global.get("excluded_paths"))?;
    excluded.sort();
    if excluded != EXCLUDED_PATHS {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let dependencies = match global.get("dependencies") {
        None => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.get("id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .ok_or(LauncherError::of(FailureCode::UntrustedRelease))
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(LauncherError::of(FailureCode::UntrustedRelease)),
    };
    Ok((
        Artifact {
            product,
            version_set,
            parameters,
        },
        PublicPolicy {
            default_locale,
            available_locales,
            components,
            dependencies,
        },
    ))
}

pub fn sieve_url(artifact: &Artifact) -> Result<String, LauncherError> {
    sieve_url_for(artifact, ReleaseTrack::pbe())
}

pub fn sieve_url_for(artifact: &Artifact, track: ReleaseTrack) -> Result<String, LauncherError> {
    if artifact.product != "teamfighttactics" || artifact.version_set != track.version_set() {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let mut url = Url::parse(&format!(
        "https://{SIEVE_HOST}/api/v1/products/{}/version-sets/{}",
        artifact.product, artifact.version_set
    ))
    .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    let mut parameters = artifact.parameters.clone();
    parameters.insert("published".to_string(), "true".to_string());
    url.query_pairs_mut().extend_pairs(
        parameters
            .iter()
            .map(|(key, value)| (format!("q[{key}]"), value)),
    );
    Ok(url.into())
}

pub fn resolve_release(payload: &Value) -> Result<Release, LauncherError> {
    let releases = payload
        .get("releases")
        .and_then(Value::as_array)
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
    if releases.len() != 1 {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let item = releases[0]
        .as_object()
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
    let raw_url = item
        .get("download")
        .and_then(Value::as_object)
        .and_then(|value| value.get("url"))
        .and_then(Value::as_str)
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
    let url = checked_https(raw_url, BUNDLE_HOST)?;
    let segments = url
        .path_segments()
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?
        .collect::<Vec<_>>();
    if segments.len() != 4
        || segments[..3] != ["channels", "public", "releases"]
        || !segments[3].ends_with(".manifest")
    {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let stem = segments[3]
        .strip_suffix(".manifest")
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
    if stem.len() != 16 || !stem.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let manifest_id = u64::from_str_radix(stem, 16)
        .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    let raw_id = item
        .get("release")
        .and_then(Value::as_object)
        .and_then(|release| release.get("id"))
        .or_else(|| item.get("id"))
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
    let published_id = if let Some(value) = raw_id.as_str() {
        u64::from_str_radix(value, 16)
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?
    } else {
        raw_id
            .as_u64()
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?
    };
    if published_id != manifest_id {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let version = item
        .get("compat_version")
        .and_then(Value::as_object)
        .and_then(|value| value.get("id"))
        .and_then(Value::as_str)
        .or_else(|| item.get("version").and_then(Value::as_str))
        .or_else(|| item.get("name").and_then(Value::as_str))
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
    if version.is_empty() || version == "unknown" {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    Ok(Release {
        manifest_url: raw_url.to_string(),
        manifest_id,
        version: version.to_string(),
    })
}

pub fn validate_bundle(bytes: &[u8], bundle: &Bundle) -> Result<(), LauncherError> {
    if bytes.len() as u64 != bundle.size() {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let payload = bundle.payload_size() as usize;
    for (index, chunk) in bundle.chunks.iter().enumerate() {
        let at = payload + index * 16;
        let observed = (
            le_u64(bytes, at)?,
            le_u32(bytes, at + 8)?,
            le_u32(bytes, at + 12)?,
        );
        let expected = (chunk.id, chunk.uncompressed_size, chunk.compressed_size);
        if observed != expected {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
    }
    let footer = payload + bundle.chunks.len() * 16;
    if le_u64(bytes, footer)? != bundle.id
        || le_u32(bytes, footer + 8)? as usize != bundle.chunks.len()
        || le_u32(bytes, footer + 12)? != 1
        || bytes.get(footer + 16..footer + 20) != Some(b"RBUN")
    {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    for chunk in &bundle.chunks {
        decode_chunk(bytes, chunk)?;
    }
    Ok(())
}

pub fn decode_chunk(bundle: &[u8], chunk: &RmanChunk) -> Result<Vec<u8>, LauncherError> {
    let start = usize::try_from(chunk.offset)
        .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    let end = start
        .checked_add(chunk.compressed_size as usize)
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
    let bytes = bundle
        .get(start..end)
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
    let decoded = decode_zstd(bytes, chunk.uncompressed_size as usize)?;
    let digest = blake3::hash(&decoded);
    if u64::from_le_bytes(digest.as_bytes()[..8].try_into().expect("eight bytes")) != chunk.id {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    Ok(decoded)
}

const MAX_OPEN_RANGE_FILES: usize = 32;
const RANGE_READ_BUFFER: usize = 256 * 1024;
const DECODE_SCRATCH_BUFFER: usize = 1024 * 1024;

struct OpenRangeFile {
    reader: BufReader<File>,
    len: u64,
    pos: u64,
    last_used: u64,
}

impl OpenRangeFile {
    fn seek_to(&mut self, offset: u64) -> io::Result<()> {
        if self.pos == offset {
            return Ok(());
        }
        if offset > self.pos {
            let skip = offset - self.pos;
            let buffered = self.reader.buffer().len() as u64;
            if skip <= buffered {
                self.reader.consume(skip as usize);
                self.pos = offset;
                return Ok(());
            }
        }
        self.reader.seek(SeekFrom::Start(offset))?;
        self.pos = offset;
        Ok(())
    }
}

/// Reusable range-file handle cache and zstd decompression context for chunk materialization.
/// Preserves exact compressed frame boundary, decoded size, and BLAKE3 chunk-ID validation
/// without per-chunk file opens or zstd context allocations.
pub(crate) struct ChunkDecoder {
    raw: zstd::stream::raw::Decoder<'static>,
    compressed: Vec<u8>,
    decoded: Vec<u8>,
    open_files: HashMap<PathBuf, OpenRangeFile>,
    clock: u64,
}

impl ChunkDecoder {
    pub(crate) fn new() -> Result<Self, LauncherError> {
        let raw = zstd::stream::raw::Decoder::new()
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        Ok(Self {
            raw,
            compressed: Vec::with_capacity(64 * 1024),
            decoded: vec![0u8; DECODE_SCRATCH_BUFFER],
            open_files: HashMap::new(),
            clock: 0,
        })
    }

    pub(crate) fn evict(&mut self, path: &Path) {
        self.open_files.remove(path);
    }

    fn open_range(
        &mut self,
        path: &Path,
        chunk_id: u64,
    ) -> Result<&mut OpenRangeFile, LauncherError> {
        self.clock += 1;
        let tick = self.clock;
        if self.open_files.contains_key(path) {
            let entry = self.open_files.get_mut(path).unwrap();
            entry.last_used = tick;
            return Ok(entry);
        }
        if self.open_files.len() >= MAX_OPEN_RANGE_FILES
            && let Some(oldest) = self
                .open_files
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
        {
            self.open_files.remove(&oldest);
        }
        let file = File::open(path).map_err(|error| {
            log::debug!(
                "chunk range open failed: path={} os_error={error} chunk={:016X}",
                path.display(),
                chunk_id
            );
            LauncherError::of(FailureCode::Filesystem)
        })?;
        let len = file
            .metadata()
            .map_err(|_| LauncherError::of(FailureCode::Filesystem))?
            .len();
        let key = path.to_path_buf();
        self.open_files.insert(
            key.clone(),
            OpenRangeFile {
                reader: BufReader::with_capacity(RANGE_READ_BUFFER, file),
                len,
                pos: 0,
                last_used: tick,
            },
        );
        Ok(self.open_files.get_mut(&key).unwrap())
    }

    pub(crate) fn decode_chunk_to_at<W: Write>(
        &mut self,
        path: &Path,
        base_offset: u64,
        chunk: &RmanChunk,
        sink: &mut W,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), LauncherError> {
        let compressed_len = chunk.compressed_size as usize;
        let expected_out = chunk.uncompressed_size as usize;
        let relative = chunk
            .offset
            .checked_sub(base_offset)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        let required = relative
            .checked_add(u64::from(chunk.compressed_size))
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        let mut compressed = std::mem::take(&mut self.compressed);
        let read_result = (|| -> Result<(), LauncherError> {
            let entry = self.open_range(path, chunk.id)?;
            if entry.len < required {
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
            entry
                .seek_to(relative)
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            compressed.resize(compressed_len, 0);
            entry
                .reader
                .read_exact(&mut compressed)
                .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
            entry.pos += compressed_len as u64;
            Ok(())
        })();
        if let Err(error) = read_result {
            self.compressed = compressed;
            return Err(error);
        }

        let decode_result = self.decode_buffer(
            &compressed,
            chunk,
            expected_out,
            sink,
            cancellation,
            progress,
        );
        self.compressed = compressed;
        decode_result
    }

    pub(crate) fn decode_chunk_from_slice<W: Write>(
        &mut self,
        range_bytes: &[u8],
        base_offset: u64,
        chunk: &RmanChunk,
        sink: &mut W,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), LauncherError> {
        let relative = chunk
            .offset
            .checked_sub(base_offset)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        let required = relative
            .checked_add(u64::from(chunk.compressed_size))
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        let start = usize::try_from(relative)
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        let end = usize::try_from(required)
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        let compressed = range_bytes
            .get(start..end)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        self.decode_buffer(
            compressed,
            chunk,
            chunk.uncompressed_size as usize,
            sink,
            cancellation,
            progress,
        )
    }

    fn decode_buffer<W: Write>(
        &mut self,
        compressed: &[u8],
        chunk: &RmanChunk,
        expected_out: usize,
        sink: &mut W,
        cancellation: &CancellationToken,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), LauncherError> {
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        self.raw.reinit().map_err(|_| {
            log::debug!("chunk decode rejected zstd frame: chunk={:016X}", chunk.id);
            LauncherError::of(FailureCode::UntrustedRelease)
        })?;
        // Single-shot fast path for chunks fitting in the reusable 256 KiB scratch buffer.
        let first = self
            .raw
            .run_on_buffers(compressed, &mut self.decoded)
            .map_err(|_| {
                log::debug!("chunk decode failed while reading: chunk={:016X}", chunk.id);
                LauncherError::of(FailureCode::UntrustedRelease)
            })?;
        if first.remaining == 0 && first.bytes_read == compressed.len() {
            if first.bytes_written != expected_out {
                log::debug!(
                    "chunk decoded size mismatch: chunk={:016X} expected={} actual={}",
                    chunk.id,
                    expected_out,
                    first.bytes_written
                );
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
            let out = &self.decoded[..first.bytes_written];
            let digest = blake3::hash(out);
            if u64::from_le_bytes(digest.as_bytes()[..8].try_into().expect("eight bytes"))
                != chunk.id
            {
                log::debug!("chunk digest mismatch: chunk={:016X}", chunk.id);
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
            sink.write_all(out).map_err(|error| {
                log::debug!(
                    "chunk sink write failed: os_error={error} chunk={:016X}",
                    chunk.id
                );
                LauncherError::of(FailureCode::Filesystem)
            })?;
            progress(expected_out as u64);
            return Ok(());
        }

        // Streaming fallback for chunks larger than 256 KiB or multi-frame payloads.
        let mut hasher = blake3::Hasher::new();
        let mut in_pos = first.bytes_read;
        let mut decoded_total = 0u64;
        let mut last_remaining = first.remaining;
        if first.bytes_written > 0 {
            if first.bytes_written as u64 > expected_out as u64 {
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
            let out = &self.decoded[..first.bytes_written];
            hasher.update(out);
            sink.write_all(out).map_err(|error| {
                log::debug!(
                    "chunk sink write failed: os_error={error} chunk={:016X}",
                    chunk.id
                );
                LauncherError::of(FailureCode::Filesystem)
            })?;
            decoded_total += first.bytes_written as u64;
            progress(decoded_total);
        }
        loop {
            if cancellation.is_cancelled() {
                return Err(LauncherError::of(FailureCode::Cancelled));
            }
            if last_remaining == 0 && in_pos == compressed.len() {
                break;
            }
            let status = self
                .raw
                .run_on_buffers(&compressed[in_pos..], &mut self.decoded)
                .map_err(|_| {
                    log::debug!("chunk decode failed while reading: chunk={:016X}", chunk.id);
                    LauncherError::of(FailureCode::UntrustedRelease)
                })?;
            in_pos += status.bytes_read;
            last_remaining = status.remaining;
            if status.bytes_written > 0 {
                if decoded_total + status.bytes_written as u64 > expected_out as u64 {
                    return Err(LauncherError::of(FailureCode::UntrustedRelease));
                }
                let out = &self.decoded[..status.bytes_written];
                hasher.update(out);
                sink.write_all(out).map_err(|error| {
                    log::debug!(
                        "chunk sink write failed: os_error={error} chunk={:016X}",
                        chunk.id
                    );
                    LauncherError::of(FailureCode::Filesystem)
                })?;
                decoded_total += status.bytes_written as u64;
                progress(decoded_total);
            } else if status.bytes_read == 0 {
                // No progress possible: truncated or malformed frame.
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
        }
        if decoded_total != expected_out as u64 {
            log::debug!(
                "chunk decoded size mismatch: chunk={:016X} expected={} actual={}",
                chunk.id,
                expected_out,
                decoded_total
            );
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let digest = hasher.finalize();
        if u64::from_le_bytes(digest.as_bytes()[..8].try_into().expect("eight bytes")) != chunk.id {
            log::debug!("chunk digest mismatch: chunk={:016X}", chunk.id);
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        Ok(())
    }
}

pub fn validate_bundle_file(
    path: &Path,
    bundle: &Bundle,
    cancellation: &CancellationToken,
    progress: &mut dyn FnMut(u64),
) -> Result<(), LauncherError> {
    let mut file = File::open(path).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    let len = file
        .metadata()
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))?
        .len();
    if len != bundle.size() {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let payload = bundle.payload_size();
    let entries = bundle.chunks.len() as u64;
    file.seek(SeekFrom::Start(payload))
        .map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
    let mut row = [0u8; 16];
    for chunk in &bundle.chunks {
        if cancellation.is_cancelled() {
            return Err(LauncherError::of(FailureCode::Cancelled));
        }
        file.read_exact(&mut row)
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        let observed = (le_u64(&row, 0)?, le_u32(&row, 8)?, le_u32(&row, 12)?);
        let expected = (chunk.id, chunk.uncompressed_size, chunk.compressed_size);
        if observed != expected {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
    }
    let mut footer = [0u8; 20];
    file.read_exact(&mut footer)
        .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    if le_u64(&footer, 0)? != bundle.id
        || le_u32(&footer, 8)? as u64 != entries
        || le_u32(&footer, 12)? != 1
        || &footer[16..20] != b"RBUN"
    {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    let mut validated = 0u64;
    let mut discard = io::sink();
    let mut decoder = ChunkDecoder::new()?;
    for chunk in &bundle.chunks {
        decoder.decode_chunk_to_at(path, 0, chunk, &mut discard, cancellation, &mut |bytes| {
            progress(validated + bytes);
        })?;
        validated += chunk.uncompressed_size as u64;
    }
    Ok(())
}

fn checked_https(raw: &str, host: &str) -> Result<Url, LauncherError> {
    let url = Url::parse(raw).map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
    if url.scheme() != "https"
        || url.host_str() != Some(host)
        || url.username() != ""
        || url.password().is_some()
        || !matches!(url.port(), None | Some(443))
    {
        return Err(LauncherError::of(FailureCode::UntrustedRelease));
    }
    Ok(url)
}

fn configurations_by_id(
    patchline: &Map<String, Value>,
    expected_id: &str,
) -> Result<Vec<Map<String, Value>>, LauncherError> {
    let configurations = patchline
        .get("platforms")
        .and_then(Value::as_object)
        .and_then(|value| value.get("win"))
        .and_then(Value::as_object)
        .and_then(|value| value.get("configurations"))
        .and_then(Value::as_array)
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
    Ok(configurations
        .iter()
        .filter_map(Value::as_object)
        .filter(|item| {
            item.get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| id.eq_ignore_ascii_case(expected_id))
        })
        .cloned()
        .collect())
}

fn walk_objects(value: &Value, visitor: &mut impl FnMut(&Map<String, Value>)) {
    match value {
        Value::Object(object) => {
            visitor(object);
            for child in object.values() {
                walk_objects(child, visitor);
            }
        }
        Value::Array(items) => {
            for child in items {
                walk_objects(child, visitor);
            }
        }
        _ => {}
    }
}

fn string_alias(object: &Map<String, Value>, names: &[&str]) -> Result<String, LauncherError> {
    names
        .iter()
        .find_map(|name| object.get(*name).and_then(Value::as_str))
        .map(str::to_string)
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))
}

fn string_array(value: Option<&Value>) -> Result<Vec<String>, LauncherError> {
    value
        .and_then(Value::as_array)
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))
        })
        .collect()
}

fn string_map(value: &Map<String, Value>) -> Result<BTreeMap<String, String>, LauncherError> {
    value
        .iter()
        .map(|(key, value)| {
            let value = value
                .as_str()
                .map(str::to_string)
                .or_else(|| value.as_bool().map(|value| value.to_string()))
                .or_else(|| value.as_i64().map(|value| value.to_string()))
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
            Ok((key.clone(), value))
        })
        .collect()
}

struct Reader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }
    fn position(&self) -> usize {
        self.position
    }
    fn skip(&mut self, count: usize) -> Result<(), LauncherError> {
        self.position = self
            .position
            .checked_add(count)
            .filter(|end| *end <= self.data.len())
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        Ok(())
    }
    fn i32(&mut self) -> Result<i32, LauncherError> {
        let value = self.i32_at(self.position)?;
        self.position += 4;
        Ok(value)
    }
    fn i32_at(&self, at: usize) -> Result<i32, LauncherError> {
        Ok(i32::from_le_bytes(
            self.data
                .get(at..at + 4)
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?
                .try_into()
                .unwrap(),
        ))
    }
    fn u32_at(&self, at: usize) -> Result<u32, LauncherError> {
        le_u32(self.data, at)
    }
    fn u64_at(&self, at: usize) -> Result<u64, LauncherError> {
        le_u64(self.data, at)
    }
    fn table_len(&self, at: usize) -> Result<usize, LauncherError> {
        let count = self.i32_at(at)?;
        if count < 0
            || count as usize > MAX_TABLE_ENTRIES
            || count as usize > self.data.len().saturating_sub(at + 4) / 4
        {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        Ok(count as usize)
    }
    fn table_entry(&self, at: usize, index: usize) -> Result<usize, LauncherError> {
        let slot = at + 4 + index * 4;
        relative_position(slot, self.i32_at(slot)?, self.data.len())
    }
    fn fields<const N: usize>(&self, object: usize) -> Result<[u16; N], LauncherError> {
        let back = self.i32_at(object)?;
        if back == 0 {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let table = relative_position(
            object,
            back.checked_neg()
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?,
            self.data.len(),
        )?;
        let vtable_size = u16::from_le_bytes(
            self.data
                .get(table..table + 2)
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?
                .try_into()
                .unwrap(),
        ) as usize;
        let object_size = u16::from_le_bytes(
            self.data
                .get(table + 2..table + 4)
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?
                .try_into()
                .unwrap(),
        ) as usize;
        if vtable_size < 4
            || !vtable_size.is_multiple_of(2)
            || object_size < 4
            || table + vtable_size > self.data.len()
            || object + object_size > self.data.len()
        {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        let count = (vtable_size - 4) / 2;
        let mut offsets = [0u16; N];
        for (index, offset) in offsets.iter_mut().enumerate().take(count.min(N)) {
            *offset = u16::from_le_bytes(
                self.data[table + 4 + index * 2..table + 6 + index * 2]
                    .try_into()
                    .unwrap(),
            );
            if *offset != 0 && (*offset as usize >= object_size || *offset < 4) {
                return Err(LauncherError::of(FailureCode::UntrustedRelease));
            }
        }
        Ok(offsets)
    }
    fn field(&self, object: usize, fields: &[u16], index: usize) -> Option<usize> {
        fields
            .get(index)
            .copied()
            .filter(|offset| *offset != 0)
            .map(|offset| object + offset as usize)
    }
    fn required_u64(
        &self,
        object: usize,
        fields: &[u16],
        index: usize,
    ) -> Result<u64, LauncherError> {
        self.u64_at(
            self.field(object, fields, index)
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?,
        )
    }
    fn optional_u64(
        &self,
        object: usize,
        fields: &[u16],
        index: usize,
    ) -> Result<Option<u64>, LauncherError> {
        self.field(object, fields, index)
            .map(|at| self.u64_at(at))
            .transpose()
    }
    fn required_u32(
        &self,
        object: usize,
        fields: &[u16],
        index: usize,
    ) -> Result<u32, LauncherError> {
        self.u32_at(
            self.field(object, fields, index)
                .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?,
        )
    }
    fn required_relative(
        &self,
        object: usize,
        fields: &[u16],
        index: usize,
    ) -> Result<usize, LauncherError> {
        let at = self
            .field(object, fields, index)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        relative_position(at, self.i32_at(at)?, self.data.len())
    }
    fn str_at(&self, at: usize) -> Result<&'a str, LauncherError> {
        let length = self.u32_at(at)? as usize;
        let bytes = self
            .data
            .get(at + 4..at + 4 + length)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
        std::str::from_utf8(bytes).map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))
    }
    fn string_at(&self, at: usize) -> Result<String, LauncherError> {
        self.str_at(at).map(str::to_string)
    }
    fn required_str(
        &self,
        object: usize,
        fields: &[u16],
        index: usize,
    ) -> Result<&'a str, LauncherError> {
        let at = self.required_relative(object, fields, index)?;
        self.str_at(at)
    }
    fn required_string(
        &self,
        object: usize,
        fields: &[u16],
        index: usize,
    ) -> Result<String, LauncherError> {
        let at = self.required_relative(object, fields, index)?;
        self.string_at(at)
    }
    fn optional_str(
        &self,
        object: usize,
        fields: &[u16],
        index: usize,
    ) -> Result<Option<&'a str>, LauncherError> {
        self.field(object, fields, index)
            .map(|at| {
                relative_position(at, self.i32_at(at)?, self.data.len())
                    .and_then(|target| self.str_at(target))
            })
            .transpose()
    }
    fn optional_string(
        &self,
        object: usize,
        fields: &[u16],
        index: usize,
    ) -> Result<Option<String>, LauncherError> {
        self.field(object, fields, index)
            .map(|at| {
                relative_position(at, self.i32_at(at)?, self.data.len())
                    .and_then(|target| self.string_at(target))
            })
            .transpose()
    }
}

fn relative_position(base: usize, relative: i32, length: usize) -> Result<usize, LauncherError> {
    let target = (base as i64)
        .checked_add(i64::from(relative))
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?;
    usize::try_from(target)
        .ok()
        .filter(|target| *target < length)
        .ok_or(LauncherError::of(FailureCode::UntrustedRelease))
}

fn le_u16(data: &[u8], at: usize) -> Result<u16, LauncherError> {
    Ok(u16::from_le_bytes(
        data.get(at..at + 2)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?
            .try_into()
            .unwrap(),
    ))
}
fn le_u32(data: &[u8], at: usize) -> Result<u32, LauncherError> {
    Ok(u32::from_le_bytes(
        data.get(at..at + 4)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?
            .try_into()
            .unwrap(),
    ))
}
fn le_u64(data: &[u8], at: usize) -> Result<u64, LauncherError> {
    Ok(u64::from_le_bytes(
        data.get(at..at + 8)
            .ok_or(LauncherError::of(FailureCode::UntrustedRelease))?
            .try_into()
            .unwrap(),
    ))
}

fn cancellation_point(cancellation: &CancellationToken) -> Result<(), LauncherError> {
    if cancellation.is_cancelled() {
        Err(LauncherError::of(FailureCode::Cancelled))
    } else {
        Ok(())
    }
}
