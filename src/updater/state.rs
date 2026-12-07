use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::channel::ReleaseTrack;
use crate::error::{FailureCode, LauncherError};

use super::model::{
    EXCLUDED_PATHS, ManagedFile, STATE_FILE, TrustedTarget, is_hex, is_lower_hex, strictly_sorted,
};
use super::paths::validate_managed_paths;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InstallState {
    schema: u32,
    product: String,
    patchline: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version_set: Option<String>,
    release_id: String,
    release_version: String,
    manifest_sha256: String,
    rman_version: [u16; 2],
    selectors: Selectors,
    excluded_paths: Vec<String>,
    generation: String,
    managed_files: Vec<StateFile>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Selectors {
    locale: String,
    components: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StateFile {
    path: String,
    #[serde(
        serialize_with = "serialize_hex_u64_vec",
        deserialize_with = "deserialize_hex_u64_vec"
    )]
    chunks: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chunk_sizes: Option<Vec<u64>>,
    flags: Vec<String>,
    link: Option<String>,
}

const HEX_LUT: [u8; 256] = {
    let mut table = [0xFFu8; 256];
    let mut i = 0usize;
    while i < 10 {
        table[b'0' as usize + i] = i as u8;
        i += 1;
    }
    let mut j = 0usize;
    while j < 6 {
        table[b'a' as usize + j] = (10 + j) as u8;
        table[b'A' as usize + j] = (10 + j) as u8;
        j += 1;
    }
    table
};

#[inline]
fn parse_hex16(s: &str) -> Option<u64> {
    let bytes = s.as_bytes();
    if bytes.len() != 16 {
        return None;
    }
    let mut acc = 0u64;
    let mut bad = 0u8;
    for &b in bytes {
        let n = HEX_LUT[b as usize];
        bad |= n;
        acc = (acc << 4) | u64::from(n & 0x0F);
    }
    if bad & 0xF0 != 0 { None } else { Some(acc) }
}

fn serialize_hex_u64_vec<S>(chunks: &[u64], serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    use serde::ser::SerializeSeq;
    const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";
    let mut seq = serializer.serialize_seq(Some(chunks.len()))?;
    let mut buf = [0u8; 16];
    for &id in chunks {
        for (i, slot) in buf.iter_mut().enumerate() {
            let shift = (15 - i) * 4;
            *slot = HEX_UPPER[((id >> shift) & 0xF) as usize];
        }
        let text = std::str::from_utf8(&buf).expect("ASCII hex");
        seq.serialize_element(text)?;
    }
    seq.end()
}

fn deserialize_hex_u64_vec<'de, D>(deserializer: D) -> Result<Vec<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct HexU64(u64);

    impl<'de> serde::Deserialize<'de> for HexU64 {
        fn deserialize<D2>(deserializer: D2) -> Result<Self, D2::Error>
        where
            D2: serde::Deserializer<'de>,
        {
            struct HexVisitor;
            impl serde::de::Visitor<'_> for HexVisitor {
                type Value = HexU64;

                fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    formatter.write_str("a 16-character hexadecimal chunk ID")
                }

                fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
                where
                    E: serde::de::Error,
                {
                    parse_hex16(v)
                        .map(HexU64)
                        .ok_or_else(|| E::custom("invalid 16-character hex chunk ID"))
                }
            }
            deserializer.deserialize_str(HexVisitor)
        }
    }

    struct VecVisitor;
    impl<'de> serde::de::Visitor<'de> for VecVisitor {
        type Value = Vec<u64>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a sequence of 16-character hexadecimal chunk IDs")
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
            while let Some(HexU64(id)) = seq.next_element()? {
                out.push(id);
            }
            Ok(out)
        }
    }

    deserializer.deserialize_seq(VecVisitor)
}

pub(crate) struct StateFileRef<'a> {
    file: &'a StateFile,
}

impl InstallState {
    pub(crate) fn load(root: &Path) -> Result<Self, LauncherError> {
        let path = root.join(STATE_FILE);
        let metadata =
            fs::symlink_metadata(&path).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err(LauncherError::of(FailureCode::UnsafePath));
        }
        let bytes = fs::read(path).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        let state: Self = serde_json::from_slice(&bytes)
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        state.validate()?;
        Ok(state)
    }

    pub(crate) fn for_target(target: &TrustedTarget, generation: String) -> Self {
        Self {
            schema: 3,
            product: "teamfighttactics".to_string(),
            patchline: target.channel.slug().to_string(),
            version_set: Some(target.version_set.clone()),
            release_id: format!("{:016X}", target.release_id),
            release_version: target.release_version.clone(),
            manifest_sha256: target.manifest_sha256.clone(),
            rman_version: target.rman_version,
            selectors: Selectors {
                locale: target.locale.clone(),
                components: target.components.clone(),
            },
            excluded_paths: EXCLUDED_PATHS
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
            generation,
            managed_files: target
                .files
                .iter()
                .map(|file| StateFile {
                    path: file.path.clone(),
                    chunks: file.chunks.iter().map(|chunk| chunk.id).collect(),
                    chunk_sizes: Some(file.chunks.iter().map(|chunk| chunk.size).collect()),
                    flags: file.flags.iter().cloned().collect(),
                    link: None,
                })
                .collect(),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn write(&self, root: &Path) -> Result<(), LauncherError> {
        let bytes =
            serde_json::to_vec(self).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        super::transaction::durable_replace(&root.join(STATE_FILE), &bytes)
    }

    pub(crate) fn write_staged(&self, root: &Path) -> Result<(), LauncherError> {
        let bytes =
            serde_json::to_vec(self).map_err(|_| LauncherError::of(FailureCode::Filesystem))?;
        super::transaction::stage_replace(&root.join(STATE_FILE), &bytes)
    }

    pub(crate) fn generation(&self) -> &str {
        &self.generation
    }

    pub(crate) fn release_version(&self) -> &str {
        &self.release_version
    }

    #[allow(dead_code)]
    pub(crate) fn release_id(&self) -> u64 {
        u64::from_str_radix(&self.release_id, 16).expect("validated release ID")
    }

    #[allow(dead_code)]
    pub(crate) fn manifest_sha256(&self) -> &str {
        &self.manifest_sha256
    }

    #[allow(dead_code)]
    pub(crate) fn rman_version(&self) -> [u16; 2] {
        self.rman_version
    }

    #[allow(dead_code)]
    pub(crate) fn selectors(&self) -> (&str, &[String]) {
        (&self.selectors.locale, &self.selectors.components)
    }

    #[allow(dead_code)]
    pub(crate) fn file_records(&self) -> impl Iterator<Item = StateFileRef<'_>> {
        self.managed_files.iter().map(|file| StateFileRef { file })
    }

    pub(crate) fn files(&self) -> impl Iterator<Item = (&str, Vec<u64>, &Vec<String>)> {
        self.managed_files
            .iter()
            .map(|file| (file.path.as_str(), file.chunks.clone(), &file.flags))
    }

    fn validate(&self) -> Result<(), LauncherError> {
        let track = ReleaseTrack::from_state(&self.patchline, self.version_set.as_deref());
        let schema_matches_track = match self.schema {
            1 | 2 => self.patchline == "pbe" && self.version_set.is_none(),
            3 => self.version_set.is_some(),
            _ => false,
        };
        if !schema_matches_track
            || self.product != "teamfighttactics"
            || track.is_none()
            || !is_hex(&self.release_id, 16)
            || self.release_version.is_empty()
            || !is_lower_hex(&self.manifest_sha256, 64)
            || self.rman_version[0] != 2
            || !matches!(self.rman_version[1], 0 | 1)
            || self.selectors.locale.is_empty()
            || !strictly_sorted(&self.selectors.components)
            || self.excluded_paths != EXCLUDED_PATHS
            || !is_lower_hex(&self.generation, 32)
            || self.managed_files.iter().any(|file| {
                file.chunks.is_empty()
                    || match (&file.chunk_sizes, self.schema) {
                        (None, 1) => false,
                        (Some(sizes), 2 | 3) => sizes.len() != file.chunks.len(),
                        _ => true,
                    }
                    || !strictly_sorted(&file.flags)
                    || file.link.is_some()
            })
        {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }

        validate_managed_paths(self.managed_files.iter().map(|file| file.path.as_str()))
            .map_err(|_| LauncherError::of(FailureCode::UntrustedRelease))?;
        if !self
            .managed_files
            .windows(2)
            .all(|pair| pair[0].path.to_ascii_lowercase() < pair[1].path.to_ascii_lowercase())
        {
            return Err(LauncherError::of(FailureCode::UntrustedRelease));
        }
        Ok(())
    }

    pub(crate) fn matches_identity(&self, target: &TrustedTarget) -> bool {
        self.matches_track(
            ReleaseTrack::from_state(target.channel.slug(), Some(&target.version_set))
                .expect("validated target track"),
        ) && u64::from_str_radix(&self.release_id, 16) == Ok(target.release_id)
            && self.release_version == target.release_version
            && self.manifest_sha256 == target.manifest_sha256
            && self.rman_version == target.rman_version
    }

    pub(crate) fn matches_track(&self, expected: ReleaseTrack) -> bool {
        self.product == "teamfighttactics"
            && ReleaseTrack::from_state(&self.patchline, self.version_set.as_deref())
                == Some(expected)
    }

    pub(crate) fn matches_selection(&self, target: &TrustedTarget) -> bool {
        if self.selectors.locale != target.locale
            || self.selectors.components != target.components
            || self.managed_files.len() != target.files.len()
        {
            return false;
        }

        self.managed_files
            .iter()
            .zip(&target.files)
            .all(|(state, target)| state.matches(target))
    }
}

impl StateFile {
    fn matches(&self, target: &ManagedFile) -> bool {
        self.path == target.path
            && self.flags.iter().eq(target.flags.iter())
            && self.chunks.len() == target.chunks.len()
            && self
                .chunks
                .iter()
                .zip(&target.chunks)
                .all(|(&id, chunk)| id == chunk.id)
            && self.chunk_sizes.as_ref().is_none_or(|sizes| {
                sizes
                    .iter()
                    .zip(&target.chunks)
                    .all(|(size, chunk)| *size == chunk.size)
            })
    }
}

#[allow(dead_code)]
impl StateFileRef<'_> {
    pub(crate) fn path(&self) -> &str {
        &self.file.path
    }

    pub(crate) fn chunk_ids(&self) -> impl Iterator<Item = u64> + '_ {
        self.file.chunks.iter().copied()
    }

    pub(crate) fn chunk_sizes(&self) -> Option<&[u64]> {
        self.file.chunk_sizes.as_deref()
    }

    pub(crate) fn flags(&self) -> &[String] {
        &self.file.flags
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::{Value, json};

    use super::*;
    use crate::updater::model::Chunk;

    fn target() -> TrustedTarget {
        TrustedTarget {
            channel: crate::channel::TftChannel::Pbe,
            version_set: "pbe-global".to_owned(),
            release_id: 0x0123_4567_89AB_CDEF,
            release_version: "rls-1.2.3.4".to_string(),
            manifest_sha256: "a".repeat(64),
            rman_version: [2, 1],
            locale: "en_US".to_string(),
            components: vec!["game".to_string()],
            files: vec![ManagedFile {
                path: "TFT/TFTClient.exe".to_string(),
                chunks: vec![Chunk { id: 1, size: 10 }, Chunk { id: 2, size: 20 }],
                flags: BTreeSet::from(["executable".to_string()]),
            }],
        }
    }

    fn schema_three_value() -> Value {
        serde_json::to_value(InstallState::for_target(&target(), "b".repeat(32))).unwrap()
    }

    #[test]
    fn newly_created_state_is_schema_three_with_track_and_chunk_sizes() {
        let state = InstallState::for_target(&target(), "b".repeat(32));
        let value = serde_json::to_value(&state).unwrap();

        assert_eq!(value["schema"], 3);
        assert_eq!(value["version_set"], "pbe-global");
        assert_eq!(value["managed_files"][0]["chunk_sizes"], json!([10, 20]));
        state.validate().unwrap();

        let file = state.file_records().next().unwrap();
        assert_eq!(file.path(), "TFT/TFTClient.exe");
        assert_eq!(file.chunk_ids().collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(file.chunk_sizes(), Some([10, 20].as_slice()));
        assert_eq!(file.flags(), &["executable".to_string()]);
    }

    #[test]
    fn schema_one_without_chunk_sizes_remains_valid() {
        let mut value = schema_three_value();
        value["schema"] = json!(1);
        value.as_object_mut().unwrap().remove("version_set");
        value["managed_files"][0]
            .as_object_mut()
            .unwrap()
            .remove("chunk_sizes");

        let state: InstallState = serde_json::from_value(value).unwrap();
        state.validate().unwrap();
        assert_eq!(state.file_records().next().unwrap().chunk_sizes(), None);
        assert!(state.matches_selection(&target()));
    }

    #[test]
    fn schema_specific_chunk_size_shape_is_enforced() {
        let mut missing = schema_three_value();
        missing["managed_files"][0]
            .as_object_mut()
            .unwrap()
            .remove("chunk_sizes");
        let missing: InstallState = serde_json::from_value(missing).unwrap();
        assert!(missing.validate().is_err());

        let mut mismatched = schema_three_value();
        mismatched["managed_files"][0]["chunk_sizes"] = json!([10]);
        let mismatched: InstallState = serde_json::from_value(mismatched).unwrap();
        assert!(mismatched.validate().is_err());

        let mut legacy_with_sizes = schema_three_value();
        legacy_with_sizes["schema"] = json!(1);
        legacy_with_sizes
            .as_object_mut()
            .unwrap()
            .remove("version_set");
        let legacy_with_sizes: InstallState = serde_json::from_value(legacy_with_sizes).unwrap();
        assert!(legacy_with_sizes.validate().is_err());
    }

    #[test]
    fn unknown_fields_remain_rejected() {
        let mut value = schema_three_value();
        value["managed_files"][0]["unexpected"] = json!(true);

        assert!(serde_json::from_value::<InstallState>(value).is_err());
    }

    #[test]
    fn schema_three_sizes_participate_in_selection_matching() {
        let mut value = schema_three_value();
        value["managed_files"][0]["chunk_sizes"] = json!([10, 21]);
        let state: InstallState = serde_json::from_value(value).unwrap();

        state.validate().unwrap();
        assert!(!state.matches_selection(&target()));
    }

    #[test]
    fn live_state_pins_region_and_cannot_match_pbe() {
        let mut live = target();
        live.channel = crate::channel::TftChannel::Live;
        live.version_set = "live-BR1".to_owned();
        let state = InstallState::for_target(&live, "b".repeat(32));

        state.validate().unwrap();
        assert!(state.matches_identity(&live));
        assert!(!state.matches_identity(&target()));
        assert!(state.matches_track(crate::channel::ReleaseTrack::live(
            crate::channel::LiveRegion::Br1
        )));
    }
}
