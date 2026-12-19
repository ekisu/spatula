use super::files::{MAX_SYNC_WORKERS, sync_paths_parallel, sync_tree};
#[cfg(target_os = "linux")]
use super::files::{is_rotational_sysfs, parse_mountinfo_source};
use super::materialize::{
    ClonedDraft, MaterializationSources, MaterializeContext, Materialized, materialize,
    materialize_temporary, write_materialized_chunks,
};
use super::planning::{
    MIN_RETAINED_CLONE_BYTES, clone_only_ids, clone_source, plan_with_old_manifest_for_storage,
};
use super::ranges::{RangeIndex, download_ranges};
use super::verification::verify_tree;
use super::{ChunkExemptions, ClonePlanning, CloneSource, DownloadRange, ZeroChunks};
use crate::config::LauncherPaths;
use crate::error::{FailureCode, LauncherError};
use crate::operation::CancellationToken;
use crate::updater::model::{Chunk, ManagedFile, TrustedTarget};
use crate::updater::parsing::{AuthenticatedManifest, Bundle, RmanChunk};
use crate::updater::state::InstallState;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tempfile::TempDir;

#[test]
fn sync_tree_flushes_nested_files_without_changing_contents() {
    let temporary = TempDir::new().unwrap();
    let nested = temporary.path().join("nested");
    let deep = nested.join("deep");
    fs::create_dir_all(&deep).unwrap();
    let path = nested.join("staged.bin");
    let deep_path = deep.join("more.bin");
    let content = b"staged content";
    fs::write(&path, content).unwrap();
    fs::write(&deep_path, b"deep content").unwrap();

    sync_tree(temporary.path()).unwrap();

    assert_eq!(fs::read(path).unwrap(), content);
    assert_eq!(fs::read(deep_path).unwrap(), b"deep content");
}

#[test]
fn sync_paths_parallel_visits_every_path_and_propagates_errors() {
    let paths: Vec<PathBuf> = (0..64).map(|i| PathBuf::from(format!("f{i}"))).collect();
    let seen = Mutex::new(BTreeSet::new());
    sync_paths_parallel(&paths, MAX_SYNC_WORKERS, |path| {
        seen.lock().unwrap().insert(path.to_path_buf());
        Ok(())
    })
    .unwrap();
    assert_eq!(seen.into_inner().unwrap().len(), paths.len());

    let err = sync_paths_parallel(&paths, MAX_SYNC_WORKERS, |path| {
        if path == Path::new("f17") {
            Err(LauncherError::of(FailureCode::Filesystem))
        } else {
            Ok(())
        }
    })
    .unwrap_err();
    assert_eq!(err.classification(), FailureCode::Filesystem);
}

fn patterned_bytes(size: usize, seed: u8) -> Vec<u8> {
    let block = (0..4096)
        .map(|index| ((index * 31 + usize::from(seed)) % 251) as u8)
        .collect::<Vec<_>>();
    let mut bytes = block.repeat(size.div_ceil(block.len()));
    bytes.truncate(size);
    bytes
}

fn content_chunk(content: &[u8]) -> Chunk {
    let digest = blake3::hash(content);
    Chunk {
        id: u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap()),
        size: content.len() as u64,
    }
}

fn encoded_chunk(content: &[u8], bundle_id: u64, offset: u64) -> (RmanChunk, Vec<u8>) {
    let digest = blake3::hash(content);
    let id = u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap());
    let compressed = zstd::encode_all(std::io::Cursor::new(content), 3).unwrap();
    (
        RmanChunk {
            id,
            bundle_id,
            offset,
            compressed_size: compressed.len() as u32,
            uncompressed_size: content.len() as u32,
        },
        compressed,
    )
}

fn scenario() -> (
    AuthenticatedManifest,
    TrustedTarget,
    Vec<u8>,
    Vec<u8>,
    Vec<u8>,
    TempDir,
) {
    let content_a = (0..100).map(|i| (i * 7 % 251) as u8).collect::<Vec<_>>();
    let content_b = (0..400).map(|i| (i * 13 % 253) as u8).collect::<Vec<_>>();
    let (chunk_a, compressed_a) = encoded_chunk(&content_a, 1, 0);
    let (chunk_b, compressed_b) = encoded_chunk(&content_b, 1, compressed_a.len() as u64);
    let chunks = BTreeMap::from([(chunk_a.id, chunk_a), (chunk_b.id, chunk_b)]);
    let manifest = AuthenticatedManifest {
        version: [2, 1],
        id: 1,
        sha256: "1".repeat(64),
        bundles: vec![Bundle {
            id: 1,
            chunks: chunks.values().copied().collect(),
        }],
        chunks,
        flags: BTreeMap::new(),
        files: Vec::new(),
    };
    let target = TrustedTarget {
        channel: crate::channel::TftChannel::Pbe,
        version_set: "pbe-global".to_owned(),
        release_id: 1,
        release_version: "test".to_string(),
        manifest_sha256: "1".repeat(64),
        rman_version: [2, 1],
        locale: "en_US".to_string(),
        components: Vec::new(),
        files: vec![
            ManagedFile::new(
                "one.bin",
                vec![Chunk {
                    id: chunk_a.id,
                    size: content_a.len() as u64,
                }],
            ),
            ManagedFile::new(
                "three.bin",
                vec![
                    Chunk {
                        id: chunk_b.id,
                        size: content_b.len() as u64,
                    },
                    Chunk {
                        id: chunk_a.id,
                        size: content_a.len() as u64,
                    },
                ],
            ),
            ManagedFile::new(
                "two.bin",
                vec![Chunk {
                    id: chunk_b.id,
                    size: content_b.len() as u64,
                }],
            ),
        ],
    };
    let temporary = TempDir::new().unwrap();
    let mut payload = compressed_a;
    payload.extend_from_slice(&compressed_b);
    (manifest, target, content_a, content_b, payload, temporary)
}

fn write_ranges(cache: &Path, ranges: &[DownloadRange], payload: &[u8]) {
    fs::create_dir_all(cache).unwrap();
    for range in ranges {
        let start = usize::try_from(range.start).unwrap();
        let end = usize::try_from(range.end).unwrap();
        fs::write(range.path(cache), &payload[start..=end]).unwrap();
    }
}

fn range_paths(
    manifest: &AuthenticatedManifest,
    target: &TrustedTarget,
    cache: &Path,
    payload: &[u8],
) -> (Vec<DownloadRange>, RangeIndex) {
    let ranges = download_ranges(
        manifest,
        target,
        &BTreeSet::new(),
        &BTreeMap::new(),
        &ChunkExemptions::default(),
    )
    .unwrap();
    write_ranges(cache, &ranges, payload);
    let paths = RangeIndex::new(&ranges, cache, None);
    (ranges, paths)
}

#[test]
fn materialize_reconstructs_files_with_monotonic_progress() {
    let (manifest, target, content_a, content_b, payload, temporary) = scenario();
    let cache = temporary.path().join("cache");
    let (_, range_paths) = range_paths(&manifest, &target, &cache, &payload);
    let sources = MaterializationSources {
        manifest: &manifest,
        ranges: &range_paths,
        local_chunks: &BTreeMap::new(),
        clone_sources: &BTreeMap::new(),
        exempt: &ChunkExemptions::default(),
    };
    let staging = temporary.path().join("staging");
    let mut ctx = MaterializeContext::new().unwrap();
    for file in &target.files {
        let mut steps = Vec::new();
        materialize(
            file,
            &sources,
            &mut ctx,
            &staging,
            &CancellationToken::new(),
            &mut |bytes| steps.push(bytes),
        )
        .unwrap();
        assert_eq!(
            *steps.last().unwrap(),
            file.size(),
            "{} must reach its full size",
            file.path
        );
        assert!(
            steps.windows(2).all(|pair| pair[1] >= pair[0]),
            "{} progress must be monotonic",
            file.path
        );
    }
    assert_eq!(fs::read(staging.join("one.bin")).unwrap(), content_a);
    assert_eq!(fs::read(staging.join("two.bin")).unwrap(), content_b);
    let mut expected_three = content_b.clone();
    expected_three.extend_from_slice(&content_a);
    assert_eq!(fs::read(staging.join("three.bin")).unwrap(), expected_three);
}

#[test]
fn materialize_rejects_an_unknown_chunk() {
    let (manifest, target, _, _, payload, temporary) = scenario();
    let cache = temporary.path().join("cache");
    let (_, range_paths) = range_paths(&manifest, &target, &cache, &payload);
    let sources = MaterializationSources {
        manifest: &manifest,
        ranges: &range_paths,
        local_chunks: &BTreeMap::new(),
        clone_sources: &BTreeMap::new(),
        exempt: &ChunkExemptions::default(),
    };
    let missing = ManagedFile::new(
        "missing.bin",
        vec![Chunk {
            id: u64::MAX,
            size: 64,
        }],
    );
    let mut ctx = MaterializeContext::new().unwrap();
    let result = materialize(
        &missing,
        &sources,
        &mut ctx,
        temporary.path(),
        &CancellationToken::new(),
        &mut |_| {},
    );
    assert!(matches!(
        result,
        Err(failure) if failure.classification() == FailureCode::UntrustedRelease
    ));
}

#[test]
fn materialize_keeps_temp_names_unique_for_shared_stem_files() {
    let temporary = TempDir::new().unwrap();
    let content_a = (0..9000).map(|i| (i * 7 % 251) as u8).collect::<Vec<_>>();
    let content_b = (0..5000).map(|i| (i * 13 % 253) as u8).collect::<Vec<_>>();
    let (chunk_a, compressed_a) = encoded_chunk(&content_a, 1, 0);
    let (chunk_b, compressed_b) = encoded_chunk(&content_b, 1, compressed_a.len() as u64);
    let chunks = BTreeMap::from([(chunk_a.id, chunk_a), (chunk_b.id, chunk_b)]);
    let manifest = AuthenticatedManifest {
        version: [2, 1],
        id: 1,
        sha256: "1".repeat(64),
        bundles: vec![Bundle {
            id: 1,
            chunks: chunks.values().copied().collect(),
        }],
        chunks,
        flags: BTreeMap::new(),
        files: Vec::new(),
    };
    let target = TrustedTarget {
        channel: crate::channel::TftChannel::Pbe,
        version_set: "pbe-global".to_owned(),
        release_id: 1,
        release_version: "test".to_string(),
        manifest_sha256: "1".repeat(64),
        rman_version: [2, 1],
        locale: "en_US".to_string(),
        components: Vec::new(),
        files: vec![
            ManagedFile::new(
                "TFT/Content/Paks/pakchunk1-WindowsClient.pak",
                vec![Chunk {
                    id: chunk_a.id,
                    size: chunk_a.uncompressed_size as u64,
                }],
            ),
            ManagedFile::new(
                "TFT/Content/Paks/pakchunk1-WindowsClient.ucas",
                vec![Chunk {
                    id: chunk_b.id,
                    size: chunk_b.uncompressed_size as u64,
                }],
            ),
        ],
    };
    let mut payload = compressed_a;
    payload.extend_from_slice(&compressed_b);
    let cache = temporary.path().join("cache");
    let (_, range_paths) = range_paths(&manifest, &target, &cache, &payload);
    let sources = MaterializationSources {
        manifest: &manifest,
        ranges: &range_paths,
        local_chunks: &BTreeMap::new(),
        clone_sources: &BTreeMap::new(),
        exempt: &ChunkExemptions::default(),
    };
    let staging = temporary.path().join("staging");
    let mut ctx = MaterializeContext::new().unwrap();
    for file in &target.files {
        materialize(
            file,
            &sources,
            &mut ctx,
            &staging,
            &CancellationToken::new(),
            &mut |_| {},
        )
        .unwrap();
    }
    assert_eq!(
        fs::read(staging.join("TFT/Content/Paks/pakchunk1-WindowsClient.pak")).unwrap(),
        content_a
    );
    assert_eq!(
        fs::read(staging.join("TFT/Content/Paks/pakchunk1-WindowsClient.ucas")).unwrap(),
        content_b
    );
}

#[test]
fn clone_hint_requires_identical_offsets_and_a_majority_of_the_file() {
    let (_, mut target, _, _, _, temporary) = scenario();
    let large = Chunk {
        id: 10,
        size: MIN_RETAINED_CLONE_BYTES,
    };
    let small = Chunk { id: 20, size: 10 };
    target.files = vec![ManagedFile::new("known.bin", vec![small, large, small])];
    let state = InstallState::for_target(&target, "1".repeat(32));
    let old = state.file_records().next().unwrap();
    let changed = Chunk { id: 30, ..small };
    let same_position = ManagedFile::new("known.bin", vec![changed, large, changed]);
    let hint = clone_source(temporary.path(), &old, &same_position).unwrap();
    assert_eq!(hint.path, temporary.path().join("known.bin"));
    assert_eq!(hint.retained, [false, true, false]);
    let shifted = ManagedFile::new("known.bin", vec![large, small]);
    assert!(clone_source(temporary.path(), &old, &shifted).is_none());
    let mostly_new = ManagedFile::new(
        "known.bin",
        vec![
            small,
            large,
            Chunk {
                id: 40,
                size: large.size * 2,
            },
        ],
    );
    assert!(clone_source(temporary.path(), &old, &mostly_new).is_none());
}

#[test]
fn clone_only_index_excludes_ids_needed_at_other_offsets() {
    let (_, mut target, _, _, _, temporary) = scenario();
    let chunk = |id| Chunk { id, size: 8 };
    target.files = vec![
        ManagedFile::new("a.bin", vec![chunk(1), chunk(2), chunk(3)]),
        ManagedFile::new("b.bin", vec![chunk(1), chunk(2), chunk(4)]),
        ManagedFile::new("c.bin", vec![chunk(1), chunk(3)]),
    ];
    let clone = |path: &str, retained| {
        (
            path.to_string(),
            CloneSource {
                path: temporary.path().join(path),
                retained,
            },
        )
    };
    let clones = BTreeMap::from([
        clone("a.bin", vec![true, true, true]),
        clone("b.bin", vec![true, false, true]),
    ]);
    let reusable = BTreeSet::from(["c.bin".into()]);
    assert_eq!(
        clone_only_ids(&target, &reusable, &clones, &CancellationToken::new()).unwrap(),
        HashSet::from([1, 3, 4])
    );
    assert_eq!(
        clone_only_ids(
            &target,
            &BTreeSet::new(),
            &clones,
            &CancellationToken::new()
        )
        .unwrap(),
        HashSet::from([4])
    );
}

#[test]
fn unavailable_deferred_clone_does_not_publish_an_incomplete_file() {
    let (manifest, target, _, _, _, temporary) = scenario();
    let file = &target.files[0];
    let clone_sources = BTreeMap::from([(
        file.path.clone(),
        CloneSource {
            path: temporary.path().join("missing.bin"),
            retained: vec![true],
        },
    )]);
    let exempt = ChunkExemptions {
        deferred: HashSet::from([file.chunks[0].id]),
        ..Default::default()
    };
    let sources = MaterializationSources {
        manifest: &manifest,
        ranges: &RangeIndex::default(),
        local_chunks: &BTreeMap::new(),
        clone_sources: &clone_sources,
        exempt: &exempt,
    };
    let staging = temporary.path().join("staging");
    let mut ctx = MaterializeContext::new().unwrap();
    assert_eq!(
        materialize(
            file,
            &sources,
            &mut ctx,
            &staging,
            &CancellationToken::new(),
            &mut |_| {}
        )
        .unwrap(),
        Materialized::NeedsVerifiedSources
    );
    assert!(fs::read_dir(staging).unwrap().next().is_none());
}

#[test]
fn cloned_draft_hashes_retained_bytes_and_repairs_corrupt_candidates() {
    let (manifest, target, a, b, payload, temporary) = scenario();
    let cache = temporary.path().join("cache");
    let (_, ranges) = range_paths(&manifest, &target, &cache, &payload);
    let sources = MaterializationSources {
        manifest: &manifest,
        ranges: &ranges,
        local_chunks: &BTreeMap::new(),
        clone_sources: &BTreeMap::new(),
        exempt: &ChunkExemptions::default(),
    };
    let chunk_a = target.files[0].chunks[0];
    let chunk_b = target.files[2].chunks[0];
    let expected = ManagedFile::new("draft.bin", vec![chunk_a, chunk_b, chunk_b, chunk_a]);
    let prior = [a.clone(), vec![0; 2 * b.len()], a.clone()].concat();
    let path = temporary.path().join("draft.bin");
    fs::write(&path, prior).unwrap();
    let mut output = BufWriter::new(OpenOptions::new().write(true).open(&path).unwrap());
    let draft = ClonedDraft {
        retained: &[true, true, false, true],
        input: Some(BufReader::new(File::open(&path).unwrap())),
        offset: Some(0),
    };
    let mut steps = Vec::new();
    let mut ctx = MaterializeContext::new().unwrap();
    let retained = write_materialized_chunks(
        &expected,
        &sources,
        None,
        &mut ctx,
        &mut output,
        Some(draft),
        &CancellationToken::new(),
        &mut |bytes| steps.push(bytes),
    )
    .unwrap();
    output.flush().unwrap();
    assert_eq!(retained, Some(2 * chunk_a.size));
    assert_eq!(steps.last(), Some(&expected.size()));
    assert!(steps.windows(2).all(|pair| pair[0] <= pair[1]));
    assert_eq!(
        fs::read(path).unwrap(),
        [a.clone(), b.clone(), b, a].concat()
    );
}

#[test]
fn staging_gate_retries_only_corrupt_inherited_bytes() {
    let (manifest, target, a, b, payload, temporary) = scenario();
    let cache = temporary.path().join("cache");
    let (_, ranges) = range_paths(&manifest, &target, &cache, &payload);
    let staging = temporary.path().join("staging");
    fs::create_dir(&staging).unwrap();
    fs::write(staging.join("one.bin"), &a).unwrap();
    fs::write(staging.join("two.bin"), &b).unwrap();
    let three = staging.join("three.bin");
    let actual = [b.clone(), a.clone()].concat();
    let mut corrupted = actual.clone();
    corrupted[0] ^= 1;
    fs::write(&three, &corrupted).unwrap();
    let sources = MaterializationSources {
        manifest: &manifest,
        ranges: &ranges,
        local_chunks: &BTreeMap::new(),
        clone_sources: &BTreeMap::new(),
        exempt: &ChunkExemptions::default(),
    };
    let retained = [true, false];
    let draft = ClonedDraft {
        retained: &retained,
        input: None,
        offset: Some(0),
    };
    let mut output = BufWriter::new(OpenOptions::new().write(true).open(&three).unwrap());
    let token = CancellationToken::new();
    let mut ctx = MaterializeContext::new().unwrap();
    assert_eq!(
        write_materialized_chunks(
            &target.files[1],
            &sources,
            None,
            &mut ctx,
            &mut output,
            Some(draft),
            &token,
            &mut |_| {}
        )
        .unwrap(),
        Some(b.len() as u64)
    );
    output.flush().unwrap();
    drop(output);
    assert_eq!(fs::read(&three).unwrap(), corrupted);

    let unchecked = BTreeMap::from([("three.bin", retained.as_slice())]);
    let no_reusables = HashSet::new();
    assert!(
        verify_tree(
            &staging,
            &target,
            &unchecked,
            &no_reusables,
            &token,
            &mut |_| {}
        )
        .unwrap()
        .is_none()
    );
    fs::write(staging.join("extra.bin"), b"unexpected").unwrap();
    assert_eq!(
        verify_tree(
            &staging,
            &target,
            &unchecked,
            &no_reusables,
            &token,
            &mut |_| {}
        )
        .err(),
        Some(LauncherError::of(FailureCode::UntrustedRelease))
    );
    fs::remove_file(staging.join("extra.bin")).unwrap();
    fs::write(staging.join("one.bin"), vec![0; a.len()]).unwrap();
    assert_eq!(
        verify_tree(
            &staging,
            &target,
            &unchecked,
            &no_reusables,
            &token,
            &mut |_| {}
        )
        .err(),
        Some(LauncherError::of(FailureCode::UntrustedRelease))
    );
    fs::write(staging.join("one.bin"), &a).unwrap();

    let mut rewritten_bad = actual.clone();
    rewritten_bad[b.len()] ^= 1;
    fs::write(&three, rewritten_bad).unwrap();
    assert_eq!(
        verify_tree(
            &staging,
            &target,
            &unchecked,
            &no_reusables,
            &token,
            &mut |_| {}
        )
        .err(),
        Some(LauncherError::of(FailureCode::UntrustedRelease))
    );
    fs::write(three, actual).unwrap();
    assert!(
        verify_tree(
            &staging,
            &target,
            &unchecked,
            &no_reusables,
            &token,
            &mut |_| {}
        )
        .unwrap()
        .is_some()
    );
}

#[test]
fn unavailable_clone_source_falls_back_to_reconstruction() {
    let (manifest, target, a, _, payload, temporary) = scenario();
    let cache = temporary.path().join("cache");
    let (_, ranges) = range_paths(&manifest, &target, &cache, &payload);
    let file = &target.files[0];
    let clone_sources = BTreeMap::from([(
        file.path.clone(),
        CloneSource {
            path: temporary.path().join("missing.bin"),
            retained: vec![true],
        },
    )]);
    let sources = MaterializationSources {
        manifest: &manifest,
        ranges: &ranges,
        local_chunks: &BTreeMap::new(),
        clone_sources: &clone_sources,
        exempt: &ChunkExemptions::default(),
    };
    let staging = temporary.path().join("staging");
    let mut ctx = MaterializeContext::new().unwrap();
    materialize(
        file,
        &sources,
        &mut ctx,
        &staging,
        &CancellationToken::new(),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(fs::read(staging.join(&file.path)).unwrap(), a);
}

#[test]
fn builtin_zero_requires_matching_manifest_id_and_size() {
    let (mut manifest, _, _, _, _, _) = scenario();
    let (record, _) = encoded_chunk(&[0; 1024], 4, 0);
    let target = Chunk {
        id: record.id,
        size: 1024,
    };
    assert!(!ZeroChunks::from_manifest(&manifest).contains(&target));
    manifest.chunks.insert(
        record.id,
        RmanChunk {
            uncompressed_size: 2048,
            ..record
        },
    );
    assert!(!ZeroChunks::from_manifest(&manifest).contains(&target));
    manifest.chunks.insert(record.id, record);
    assert!(ZeroChunks::from_manifest(&manifest).contains(&target));
    assert!(!ZeroChunks::from_manifest(&manifest).contains(&Chunk {
        size: 2048,
        ..target
    }));
}

#[test]
fn replacement_keeps_the_active_source_intact_when_the_target_shrinks() {
    let (manifest, target, a, b, payload, temporary) = scenario();
    let cache = temporary.path().join("cache");
    let (_, ranges) = range_paths(&manifest, &target, &cache, &payload);
    let file = &target.files[0];
    let prior = [a.clone(), b].concat();
    let old = temporary.path().join("active.bin");
    fs::write(&old, &prior).unwrap();
    let clone_sources = BTreeMap::from([(
        file.path.clone(),
        CloneSource {
            path: old.clone(),
            retained: vec![true],
        },
    )]);
    let sources = MaterializationSources {
        manifest: &manifest,
        ranges: &ranges,
        local_chunks: &BTreeMap::new(),
        clone_sources: &clone_sources,
        exempt: &ChunkExemptions::default(),
    };
    let staging = temporary.path().join("staging");
    let mut ctx = MaterializeContext::new().unwrap();
    materialize(
        file,
        &sources,
        &mut ctx,
        &staging,
        &CancellationToken::new(),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(fs::read(staging.join(&file.path)).unwrap(), a);
    assert_eq!(fs::read(old).unwrap(), prior);
}

#[cfg(target_os = "linux")]
#[test]
fn mountinfo_source_resolves_longest_prefix_subvolumes_and_escapes() {
    let mountinfo = concat!(
        "1:43 1 259:3 / / rw,noatime shared:1 - ext4 /dev/nvme0n1p3 rw\n",
        "27:386 43 0:45 / /mnt/data1 rw,relatime shared:841 - btrfs /dev/sda1 rw,compress=zstd:3,subvol=/\n",
        "28:386 43 0:46 /subvol /mnt/data1/sub rw shared:842 - btrfs /dev/sda2 rw\n",
        "29:386 43 0:47 / /mnt/data10 rw shared:843 - btrfs /dev/sdb1 rw\n",
        "30:386 43 0:48 / /mnt/my\\040disk rw shared:844 - ext4 /dev/my\\040disk rw\n",
    );
    assert_eq!(
        parse_mountinfo_source(mountinfo, Path::new("/")),
        Some(PathBuf::from("/dev/nvme0n1p3"))
    );
    assert_eq!(
        parse_mountinfo_source(mountinfo, Path::new("/home/eki")),
        Some(PathBuf::from("/dev/nvme0n1p3"))
    );
    assert_eq!(
        parse_mountinfo_source(mountinfo, Path::new("/mnt/data1")),
        Some(PathBuf::from("/dev/sda1"))
    );
    assert_eq!(
        parse_mountinfo_source(mountinfo, Path::new("/mnt/data1/sub/file")),
        Some(PathBuf::from("/dev/sda2"))
    );
    assert_eq!(
        parse_mountinfo_source(mountinfo, Path::new("/mnt/data10/client")),
        Some(PathBuf::from("/dev/sdb1"))
    );
    assert_eq!(
        parse_mountinfo_source(mountinfo, Path::new("/mnt/data1-other")),
        Some(PathBuf::from("/dev/nvme0n1p3"))
    );
    assert_eq!(
        parse_mountinfo_source(mountinfo, Path::new("/mnt/my disk/sub")),
        Some(PathBuf::from("/dev/my disk"))
    );
}

#[cfg(target_os = "linux")]
fn write_rotational_flag(block: &Path, value: &str) {
    fs::create_dir_all(block.join("queue")).unwrap();
    fs::write(block.join("queue/rotational"), format!("{value}\n")).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn sysfs_rotational_handles_disks_partitions_slaves_and_missing_files() {
    use std::os::unix::fs::symlink;

    let temporary = TempDir::new().unwrap();
    let blocks = temporary.path().join("block");

    let ssd = blocks.join("nvme0n1");
    write_rotational_flag(&ssd, "0");
    let ssd_partition = ssd.join("nvme0n1p1");
    fs::create_dir_all(&ssd_partition).unwrap();
    assert!(!is_rotational_sysfs(&ssd));
    assert!(!is_rotational_sysfs(&ssd_partition));

    let hdd = blocks.join("sda");
    write_rotational_flag(&hdd, "1");
    let hdd_partition = hdd.join("sda1");
    fs::create_dir_all(&hdd_partition).unwrap();
    assert!(!hdd_partition.join("queue/rotational").exists());
    assert!(is_rotational_sysfs(&hdd));
    assert!(is_rotational_sysfs(&hdd_partition));

    let mixed = blocks.join("dm-0");
    fs::create_dir_all(mixed.join("slaves")).unwrap();
    symlink("../../sda/sda1", mixed.join("slaves/sda1")).unwrap();
    symlink("../../nvme0n1/nvme0n1p1", mixed.join("slaves/nvme0n1p1")).unwrap();
    assert!(is_rotational_sysfs(&mixed));

    let nested = blocks.join("dm-1");
    fs::create_dir_all(nested.join("slaves")).unwrap();
    symlink("../../dm-0", nested.join("slaves/dm-0")).unwrap();
    assert!(is_rotational_sysfs(&nested));

    let all_ssd = blocks.join("dm-2");
    fs::create_dir_all(all_ssd.join("slaves")).unwrap();
    symlink("../../nvme0n1/nvme0n1p1", all_ssd.join("slaves/nvme0n1p1")).unwrap();
    assert!(!is_rotational_sysfs(&all_ssd));

    let missing = blocks.join("unknown");
    fs::create_dir_all(&missing).unwrap();
    assert!(!is_rotational_sysfs(&missing));
    assert!(!is_rotational_sysfs(&blocks.join("absent")));
}

#[test]
fn rotational_planning_skips_clone_sources_but_keeps_local_chunk_reuse() {
    let temporary = TempDir::new().unwrap();
    let half = usize::try_from(MIN_RETAINED_CLONE_BYTES / 2).unwrap();
    let content_a = patterned_bytes(half, 1);
    let content_b = patterned_bytes(half, 2);
    let content_d_old = patterned_bytes(256, 3);
    let content_d_new = patterned_bytes(256, 4);
    let chunk_a = content_chunk(&content_a);
    let chunk_b = content_chunk(&content_b);
    let chunk_d_old = content_chunk(&content_d_old);
    let chunk_d_new = content_chunk(&content_d_new);

    let (rman_new, compressed_new) = encoded_chunk(&content_d_new, 1, 0);
    assert_eq!(rman_new.id, chunk_d_new.id);
    let manifest = AuthenticatedManifest {
        version: [2, 1],
        id: 2,
        sha256: "2".repeat(64),
        bundles: vec![Bundle {
            id: 1,
            chunks: vec![rman_new],
        }],
        chunks: BTreeMap::from([(rman_new.id, rman_new)]),
        flags: BTreeMap::new(),
        files: Vec::new(),
    };
    let old_target = TrustedTarget {
        channel: crate::channel::TftChannel::Pbe,
        version_set: "pbe-global".to_owned(),
        release_id: 1,
        release_version: "old".to_string(),
        manifest_sha256: "1".repeat(64),
        rman_version: [2, 1],
        locale: "en_US".to_string(),
        components: Vec::new(),
        files: vec![ManagedFile::new(
            "TFT/Content/Paks/pakchunk1-WindowsClient.ucas",
            vec![chunk_d_old, chunk_a, chunk_b],
        )],
    };
    let mut target = old_target.clone();
    target.release_id = 2;
    target.release_version = "new".to_string();
    target.manifest_sha256 = "2".repeat(64);
    target.files = vec![ManagedFile::new(
        "TFT/Content/Paks/pakchunk1-WindowsClient.ucas",
        vec![chunk_d_new, chunk_a, chunk_b],
    )];

    let root = temporary.path().join("installs");
    let pak_dir = root.join("TFT/Content/Paks");
    fs::create_dir_all(&pak_dir).unwrap();
    let old_bytes = [
        content_d_old.as_slice(),
        content_a.as_slice(),
        content_b.as_slice(),
    ]
    .concat();
    fs::write(pak_dir.join("pakchunk1-WindowsClient.ucas"), &old_bytes).unwrap();
    let old_state = InstallState::for_target(&old_target, "a".repeat(32));
    old_state.write_staged(&root).unwrap();
    let paths = LauncherPaths::new(
        root,
        temporary.path().join("cache"),
        temporary.path().join("verification.sqlite3"),
    )
    .unwrap();

    let prepared = plan_with_old_manifest_for_storage(
        &paths,
        &target,
        Some(&manifest),
        Some(&old_state),
        None,
        ClonePlanning::DeferToStaging,
        true,
        &CancellationToken::new(),
    )
    .unwrap();
    assert!(prepared.clone_sources.is_empty());
    assert!(prepared.exempt.deferred.is_empty());
    assert!(prepared.local_chunks.contains_key(&chunk_a.id));
    assert!(prepared.local_chunks.contains_key(&chunk_b.id));
    assert!(!prepared.local_chunks.contains_key(&chunk_d_new.id));
    assert_eq!(prepared.ranges.len(), 1);

    let cache = temporary.path().join("cache");
    write_ranges(&cache, &prepared.ranges, &compressed_new);
    let ranges = RangeIndex::new(&prepared.ranges, &cache, None);
    let sources = MaterializationSources {
        manifest: &manifest,
        ranges: &ranges,
        local_chunks: &prepared.local_chunks,
        clone_sources: &prepared.clone_sources,
        exempt: &prepared.exempt,
    };
    let staging = temporary.path().join("staging");
    fs::create_dir(&staging).unwrap();
    let mut ctx = MaterializeContext::new().unwrap();
    assert_eq!(
        materialize(
            &target.files[0],
            &sources,
            &mut ctx,
            &staging,
            &CancellationToken::new(),
            &mut |_| {}
        )
        .unwrap(),
        Materialized::Ready
    );
    let expected = [
        content_d_new.as_slice(),
        content_a.as_slice(),
        content_b.as_slice(),
    ]
    .concat();
    let destination = staging.join("TFT/Content/Paks/pakchunk1-WindowsClient.ucas");
    assert_eq!(fs::read(&destination).unwrap(), expected);
    assert!(!materialize_temporary(&destination).exists());
}

fn large_sequential_scenario() -> (
    AuthenticatedManifest,
    TrustedTarget,
    Vec<u8>,
    Vec<u8>,
    Vec<u8>,
    TempDir,
) {
    let chunk_size = 600 * 1024;
    let content_a = patterned_bytes(chunk_size, 11);
    let content_b = patterned_bytes(chunk_size, 12);
    let (chunk_a, compressed_a) = encoded_chunk(&content_a, 1, 0);
    let (chunk_b, compressed_b) = encoded_chunk(&content_b, 1, compressed_a.len() as u64);
    let chunks = BTreeMap::from([(chunk_a.id, chunk_a), (chunk_b.id, chunk_b)]);
    let manifest = AuthenticatedManifest {
        version: [2, 1],
        id: 1,
        sha256: "1".repeat(64),
        bundles: vec![Bundle {
            id: 1,
            chunks: chunks.values().copied().collect(),
        }],
        chunks,
        flags: BTreeMap::new(),
        files: Vec::new(),
    };
    let target = TrustedTarget {
        channel: crate::channel::TftChannel::Pbe,
        version_set: "pbe-global".to_owned(),
        release_id: 1,
        release_version: "test".to_string(),
        manifest_sha256: "1".repeat(64),
        rman_version: [2, 1],
        locale: "en_US".to_string(),
        components: Vec::new(),
        files: vec![ManagedFile::new(
            "large.bin",
            vec![
                Chunk {
                    id: chunk_a.id,
                    size: chunk_size as u64,
                },
                Chunk {
                    id: chunk_b.id,
                    size: chunk_size as u64,
                },
            ],
        )],
    };
    let temporary = TempDir::new().unwrap();
    let mut payload = compressed_a;
    payload.extend_from_slice(&compressed_b);
    (manifest, target, content_a, content_b, payload, temporary)
}

#[test]
fn sequential_materialization_preallocates_and_preserves_content() {
    let (manifest, target, content_a, content_b, payload, temporary) = large_sequential_scenario();
    let cache = temporary.path().join("cache");
    let (_, ranges) = range_paths(&manifest, &target, &cache, &payload);
    let sources = MaterializationSources {
        manifest: &manifest,
        ranges: &ranges,
        local_chunks: &BTreeMap::new(),
        clone_sources: &BTreeMap::new(),
        exempt: &ChunkExemptions::default(),
    };
    let staging = temporary.path().join("staging");
    let mut ctx = MaterializeContext::new().unwrap();
    assert_eq!(
        materialize(
            &target.files[0],
            &sources,
            &mut ctx,
            &staging,
            &CancellationToken::new(),
            &mut |_| {}
        )
        .unwrap(),
        Materialized::Ready
    );
    let destination = staging.join("large.bin");
    assert_eq!(
        fs::read(&destination).unwrap(),
        [content_a.as_slice(), content_b.as_slice()].concat()
    );
    assert!(!materialize_temporary(&destination).exists());
}

#[test]
fn preallocated_materialization_cleans_up_on_cancel_and_error() {
    let (manifest, target, _, _, payload, temporary) = large_sequential_scenario();
    let cache = temporary.path().join("cache");
    let (_, ranges) = range_paths(&manifest, &target, &cache, &payload);
    let sources = MaterializationSources {
        manifest: &manifest,
        ranges: &ranges,
        local_chunks: &BTreeMap::new(),
        clone_sources: &BTreeMap::new(),
        exempt: &ChunkExemptions::default(),
    };
    let first_chunk = target.files[0].chunks[0].size;

    let cancelled_staging = temporary.path().join("cancelled");
    fs::create_dir(&cancelled_staging).unwrap();
    let token = CancellationToken::new();
    let cancel = token.clone();
    let mut ctx = MaterializeContext::new().unwrap();
    let result = materialize(
        &target.files[0],
        &sources,
        &mut ctx,
        &cancelled_staging,
        &token,
        &mut |bytes| {
            if bytes >= first_chunk {
                cancel.cancel();
            }
        },
    );
    assert!(matches!(
        result,
        Err(failure) if failure.classification() == FailureCode::Cancelled
    ));
    assert!(fs::read_dir(&cancelled_staging).unwrap().next().is_none());

    let broken = ManagedFile::new(
        "broken.bin",
        vec![
            Chunk {
                id: target.files[0].chunks[0].id,
                size: first_chunk,
            },
            Chunk {
                id: u64::MAX,
                size: first_chunk,
            },
        ],
    );
    let failed_staging = temporary.path().join("failed");
    fs::create_dir(&failed_staging).unwrap();
    let mut ctx = MaterializeContext::new().unwrap();
    let result = materialize(
        &broken,
        &sources,
        &mut ctx,
        &failed_staging,
        &CancellationToken::new(),
        &mut |_| {},
    );
    assert!(matches!(
        result,
        Err(failure) if failure.classification() == FailureCode::UntrustedRelease
    ));
    assert!(fs::read_dir(&failed_staging).unwrap().next().is_none());
}
