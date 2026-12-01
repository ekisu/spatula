# Real PBE Update Scenario

## Goal

Measure an actual old-to-current PBE update repeatedly without changing the
original installation or including authentication, Wine preparation, or client
startup. Use this scenario to evaluate updater changes independently of Play.

Implementation: [`tests/live_update_benchmark.rs`](../../tests/live_update_benchmark.rs).
Full measurement history: [`OPTIMIZATIONS.md`](../../OPTIMIZATIONS.md#real-pbe-update-comparison).

## Run

Run inside the project's development environment. This is an explicitly opted-in
live network operation, not an offline test. The release-mode Cargo command is
intentional; compilation is outside the timer.

The measured local source and scratch parent are:

```bash
SPATULA_LIVE_UPDATE_BENCH=1 \
SPATULA_BENCH_SOURCE=/mnt/data1/tft-test/Spatula-data/installs/pbe \
SPATULA_BENCH_PARENT=/mnt/data1/tft-test \
SPATULA_BENCH_REPETITIONS=2 \
cargo test --release --test live_update_benchmark -- --ignored --nocapture
```

For another machine, change the two absolute paths. Repetitions default to two
and must be between one and four. The source must be an older launcher-managed
PBE installation, and the scratch parent must already exist on a filesystem
supporting reflinks from that source. The updater enforces its free-space
preflight. Do not run alongside another build, benchmark, update, or client if
comparing performance.

Keep the old source installation available and do not update it between trials.
The benchmark refuses symlinks and unsafe managed paths, creates an atomic
`spatula-update-bench-*` child directory, and reflinks only managed regular files
plus install state. It never copies excluded client data, browser profiles,
account presentation, or Wine state. Reflinks share extents, not file identities;
there is no hardlink or full-copy fallback.

## Measured Release Pair

These are the expected identities from the completed comparison, not persisted
release artifacts or an offline replay fixture:

| Field | Value |
| --- | --- |
| Source version | `rls-18.1.0.5372836.Set18.Shipping.pbe` |
| Source release ID | `600B5643ED67B502` |
| Source manifest SHA-256 | `fa8b72dd9e7a8d2104b88bd58c2181ddb764f2d38957ce61a5d5b6a5699b1e1c` |
| Target version | `rls-18.2.0.5450971.Set18.Shipping.pbe` |
| Target manifest SHA-256 | `310fd1af1137c1bc96b77a25e3bf645eb312bacb55dee082f9b4e8b9ea879d80` |
| Final managed file count | 173 |
| Final managed bytes | 6,077,317,687 |
| Final inventory SHA-256 | `a74244531a8d691d818bc877fb1e8b0541e1711e10a3f7831484120cab6c7eb4` |

**The harness discovers the current trusted PBE target on every trial.** It checks
release and manifest consistency within one invocation, but does not pin future
invocations to this historical target. Compare the emitted identities and
inventory digest across commands before comparing times. If PBE advances, collect
a new control and candidate baseline against that same new release; do not mix
those results with this table. The source bytes are not archived in the repo.

## Timing And Validation

The timed interval includes trusted release resolution and reconciliation with
four download workers. `ReconcileTimings` splits planning, acquisition,
materialization, staged verification, flush, promotion, active validation
(`deep_verify` in the timings), and cleanup. Both mandatory verification gates
remain inside reconcile's timer.

Source cloning, compilation, an additional post-update Deep verification,
independent SHA-256 inventory construction, and deletion of the disposable trial
root are outside the timer. Successful trials emit `UPDATE_BENCH`; the completed
invocation emits `UPDATE_SUMMARY`. The output includes release identities, file
count, byte count, inventory digest, and phase durations, not authenticated data.

Each accepted result must pass Deep verification and match the other trial's
sorted managed-file content inventory. State generation is not part of that
inventory. Normal completion and unwinding delete the disposable directory.
A hard termination or server restart can leave a directory behind: confirm no
benchmark process is running, discard the incomplete timing, and remove only the
identified benchmark-created directory. Never remove or repair the source as
benchmark cleanup.

## Baseline

Observed on the local Btrfs spinning-disk volume with release builds:

| Stage | Retained Plan T1 | Retained Plan T2 | Duplicate-Pass Control T1 | Duplicate-Pass Control T2 |
| --- | ---: | ---: | ---: | ---: |
| Planning | 22.519 s | 18.420 s | 37.939 s | 32.807 s |
| Acquisition | 62.178 s | 49.458 s | 56.010 s | 71.014 s |
| Materialization | 73.888 s | 70.936 s | 76.795 s | 75.707 s |
| Staged verification | 39.522 s | 35.885 s | 38.667 s | 35.650 s |
| Active Deep verification | 34.253 s | 32.786 s | 35.211 s | 34.203 s |
| Resolve + update | 234.257 s | 209.653 s | 246.457 s | 251.124 s |

The control temporarily restored only the redundant local-chunk verification and
range-planning pass. That control is not a production option. Both variants kept
the indexed chunk lookup and verification-cache optimization. Mean planning time
fell by 14.903 s; mean total time fell by 26.836 s. CDN, disk, and cache variance
contributed to the latter. Two trials per variant, non-interleaved, do not establish
a stable percentage speedup. One interrupted trial was excluded and replaced.

## RPatch leads from the November 2026 PBE

The reconstructed macOS League RPatch in the sibling `league-client-decomp`
project groups changed contiguous byte ranges into slices of up to 8 MiB
(`components/rpatch/patch-plan.cpp`, `evidence/rpatch-plan-record-order.md`),
separates verified local sources from lookup candidates
(`check-local-sources.cpp`), and groups pending references by chunk ID
(`check-pending-chunks.cpp`). Its builtin path emits zeros for a recognized
chunk ID and size (`builtin-chunk.cpp`, `rpatch-check-builtin-chunks.md`).
These are observations of that binary/reconstruction, not performance numbers
for the Windows TFT patcher.

The saved PBE `6045507` inventory has **1,158,091 chunk occurrences** across
173 files, **212,855 unique IDs**, and a median occurrence size of 1,024 bytes.
Regenerating BLAKE3 prefixes of power-of-two zero buffers independently found
23 ID/size pairs in use: **934,143 occurrences and 2,968,215,551 logical bytes**.
These are not downloaded bytes: all 23 selected zero IDs account for only
632 bytes of distinct compressed frames. Spatula already deduplicates range
acquisition by ID, and merged ranges may fetch the same gaps anyway.

Candidates to measure separately, with the same signed source/target and no
change to staging, rollback, or the active Deep gate:

1. **Generate known zero chunks in staging.** Derive the ID/size pairs from
   BLAKE3 of zeros, match only authenticated records, and avoid both local
   reads and zstd for those occurrences. First try buffered zero writes, then
   measure sparse writes separately (including a trailing hole, readback,
   durable length, and a normal write fallback where sparse I/O is unsuitable).
2. **Batch I/O and reuse decoder state.** Instead of opening a cache-range
   file and allocating a decoder per occurrence, reuse a bounded set of open
   range handles, decode using reusable scratch space, and group sequential
   reads/writes. Keep per-chunk frame, length, and digest validation. Prefer a
   bounded, verified decoded cache only if nonzero repetition justifies it.
3. **Index ranges by bundle and offset.** `range_paths_by_chunk` currently
   searches the complete range list per manifest chunk, after acquisition and
   before the materialization timer. Map only needed unique IDs and binary
   search the sorted ranges for the matching bundle; compute bundle payload
   lengths once rather than summing a bundle per required chunk. Time lookup
   explicitly before comparing phase totals.
4. **Prefer same-position local candidates for a run of matching chunks.**
   Try this before preferring a duplicate in another file, so a relocated
   source remains a verified fallback rather than the default I/O pattern.
   Test a clone-and-patch strategy on a *separate* staging inode only after
   measuring how many spans survive at identical offsets. Do not adopt the
   original patcher's active-file mutation or make the SQLite index trusted.

## Adjacent-build baseline (2026-11-28)

One native arm64 release-mode headless trial on the MacBook (APFS, Rust
1.100.1, four download workers). It ran the unchanged Spatula updater and
public HTTP adapter, not the desktop launcher or Riot RPatch. The source
`rls-19.1.0.6037882.Set19.Shipping.pbe` (`06BB7C972BA1E6E1`) was prepared
from its signed historical RMAN and Deep-verified before cloning. The target
was the published `rls-19.1.0.6045507.Set19.Shipping.pbe` (`339ECD6561FD00ED`).
The pair is adjacent by creation date in the public Windows PBE history at
discovery. Source preparation (~13.72 GB downloaded), compilation, and the
APFS source clone are excluded.

| Stage | Seconds |
| --- | ---: |
| Trusted discovery and selection | 2.097 |
| Planning | 30.438 |
| Acquisition (267,404,866 bytes) | 13.142 |
| Materialization | 52.450 |
| Staged verification | 20.168 |
| Active Deep verification | 20.123 |
| **Resolve + update** | **139.276** |

An extra Deep verification and independent SHA-256 inventory outside the timer
confirmed 173 managed files and 17,790,854,091 bytes. Exact identities:

- Source manifest SHA-256: `62deb1641542ef6d513acd67139d815fc8b52dc2c3622be70d6040e8a91bee8e`.
- Target manifest SHA-256: `f8e2fcf95c8771f9b85b0970fa9d4626a26714c724be0ae638a832dc5d90bfef`.
- Target inventory SHA-256: `f59d6a456b0c6f466a444453dc5534f6a863c8a30d53a15f5fe9f974753fbe3f`.

The signed layouts identify 27 changed files totaling 16,689,525,786 bytes.
Of those, 16,396,202,394 bytes (98.24%) are in chunks with the same ID, length
and absolute offset in the same prior file. The largest `.ucas` alone has
15,795,860,661 such bytes out of 15,826,664,080. This makes a verified
clone-and-patch experiment the first choice for this pair: it could remove
most logical rewrite volume. The follow-up below measures that experiment.

This is one control sample on APFS; it is not a speedup measurement and should
not be compared directly with the historical Linux/Btrfs timings above.

### Follow-up: clone and patch the staging file

The candidate changes only staging materialization. It clones changed files
with sufficient same-offset overlap, hashes the inherited bytes in staging,
and overwrites the remaining chunks from the same verified local/download
sources. The active installation, download plan, space preflight, and both
generation verification gates are unchanged. On unsupported filesystems or
on Windows it reconstructs normally.

Two controls and two candidate trials used the same adjacent APFS/MacBook
scenario. The original control is the baseline above.

| Stage | Control 1 | Control 2 | Clone 1 | Clone 2 |
| --- | ---: | ---: | ---: | ---: |
| Planning | 30.438 s | 30.944 s | 31.127 s | 31.571 s |
| Acquisition | 13.142 s | 7.865 s | 7.794 s | 7.728 s |
| Materialization | 52.450 s | 68.374 s | 18.889 s | 18.968 s |
| Staged verification | 20.168 s | 20.065 s | 19.859 s | 19.891 s |
| Active Deep verification | 20.123 s | 21.134 s | 19.875 s | 19.728 s |
| **Resolve + update** | **139.276 s** | **153.555 s** | **99.691 s** | **101.573 s** |

Mean total fell from **146.416 s to 100.632 s** (45.784 s, 31.3% measured).
Mean materialization fell from **60.412 s to 18.928 s** (41.483 s, 68.7%).
Both candidate runs retained 16,370,656,666 verified bytes across eight
changed files rather than rewriting those bytes. All four runs downloaded
267,404,866 bytes, passed the extra Deep verification, and produced the same
independent SHA-256 inventory. The runs were not interleaved; observed CDN
and control materialization variance make this an APFS workload measurement,
not a universal improvement percentage.

The headless arm64 updater passed 67 offline tests, including clone hints,
corrupt draft bytes, fallback, and source preservation. The Linux checkout
passed `check-fast` and `lint`; the native macOS numbers do not measure Linux
or Windows performance.

### Follow-up: RPatch-style sources, zero chunks, and buffered hashing

The comparison starts from the clone-and-patch updater, not from the original
writer. Each variant keeps the previous changes. The adjacent signed release
pair, APFS MacBook, and four-worker budget are unchanged. A separate offline
clean-install fixture uses 262,144 1 KiB chunks (seven zero chunks per nonzero
chunk), in-memory bundle responses, and a 256 MiB output. Each offline median
is from three runs with byte-identical SHA-256 output.

- **Source index.** Scan older files by path and offset and retain only verified
  winners by ID. A failed readback does not prevent reuse of a later good copy.
  The modern path no longer materializes or sorts one path allocation per
  occurrence. The two live planning samples were 29.427 s and 29.436 s
  versus 31.127 s and 31.571 s with clones alone.
- **Generated zeros.** Recompute special IDs from BLAKE3 of zeros and require
  the signed ID and size. The offline median materialization dropped from
  3.762 s to 1.442 s, and the zero-only bundle was no longer requested. The
  adjacent update had unchanged download bytes and no measured local
  materialization win from zeros; most zero bytes remained on staging clones.
- **Buffered hashing.** Sequential checks hash the next signed chunk directly
  from a bounded read-ahead buffer, without a temporary chunk read. Both
  staged and active Deep checks still independently verify all selected bytes.
  With buffering their sum fell from 39.571 s to 33.525 s in the two
  successive live variants; the sum of the offline phase medians fell from
  1.318 s to 0.762 s.

| Variant | Live samples | Resolve + update | Planning | Staged + active verification |
| --- | ---: | ---: | ---: | ---: |
| Clone only | 2 | 100.632 s | 31.349 s | 39.676 s |
| + Source index | 2 | 95.857 s | 29.432 s | 39.193 s |
| + Generated zeros | 1 | 99.567 s | 29.542 s | 39.571 s |
| + Buffered hashing | 1 | 84.416 s | 28.514 s | 33.525 s |

Two-sample values are medians. The 84.416 s final run was 16.216 s (16.1%)
below the clone-only median, but network acquisition also moved from
7.729–7.794 s with clones alone to 3.623 s in the final run. Do not
attribute the entire wall-time difference to these changes. Each live trial
still downloaded 267,404,866 bytes, passed the independent Deep check, and
matched the preserved 173-file output SHA-256. The final variant passed 71
offline tests; Linux `check-fast` and `lint` also passed.

### Diagnostic: why planning still takes about 29 seconds

A read-only, headless release build on the same MacBook profiled
`Updater::plan` on the preserved `6037882` source with the signed `6045507`
manifest. Manifest discovery, reconcile setup, and staging were outside this
timer. The two samples were 28.377 s and 28.181 s. Walking and verifying
installed chunk sources took 27.092 s and 26.871 s, respectively, and accepted
210,025 unique chunk IDs totaling 12,868,968,474 bytes. Building the target
ID index took 25–28 ms; preparing download ranges took 50–51 ms; computing
clone hints took 25–30 ms. Both runs produced the original 267,404,866-byte
download plan. No installation was written.

Separately, the reconstructed C++ `patch-plan.cpp` from `league-client-decomp`
ran its same-file `(offset, ID)` filter and 8 MiB slice construction against
in-memory layouts projected from the two preserved install states. The
median across seven runs was approximately 60 ms, excluding fixture
parsing. An independent offset/ID check agreed on all 379 selected target
occurrences and 293,323,392 logical bytes; the C++ projection formed 105
slices. This compares metadata planning behavior only: it does not run
native `rp_patch`, discover real SQLite candidates, read or hash installed
payloads, compute a CDN acquisition plan, or verify an applied update. It
is not a comparable end-to-end Riot patcher timing.

These results point to the **timing of byte verification**, not another
index or sort change. The follow-up below tests delaying verification of
same-position clone candidates without treating the index as trusted content.

### Follow-up: defer clone-only verification until staging

The optimized update omits an ID from the eager verification and download plan
only if every occurrence requiring reconstruction has a same-offset clone
candidate. Its bytes are hashed in the staging file before being retained.
If one cannot be supplied by cloning, a verified local source, or an acquired
range, reconcile discards staging and rebuilds the conservative plan once
under the same lock and Prepare journal. The fallback reruns disk preflight.
Public previews and both generation verification gates are unchanged.

The original final run above and a fresh control used eager verification.
Two candidates then ran against the same published and signed `6045507` target,
preserved `6037882` source, MacBook/APFS volume, and four-worker budget.

| Stage | Control 1 | Control 2 | Defer 1 | Defer 2 |
| --- | ---: | ---: | ---: | ---: |
| Planning | 28.514 s | 30.522 s | 1.908 s | 1.979 s |
| Acquisition | 3.623 s | 9.505 s | 4.742 s | 7.742 s |
| Materialization | 17.040 s | 17.277 s | 16.398 s | 16.541 s |
| Staged verification | 16.660 s | 17.184 s | 16.871 s | 16.675 s |
| Active Deep verification | 16.864 s | 16.765 s | 17.122 s | 16.610 s |
| **Resolve + update** | **84.416 s** | **93.100 s** | **59.213 s** | **61.993 s** |

Median planning fell from **29.518 s to 1.943 s** (27.575 s, 93.4%),
and median total from **88.758 s to 60.603 s** (28.155 s, 31.7%). Each
candidate deferred 210,015 IDs and completed without fallback. All four
runs downloaded 267,404,866 bytes, passed the extra Deep check, and matched
the existing independent SHA-256 inventory of 173 files. Control and candidate
runs were not interleaved; these numbers apply to this delta on APFS.

74 offline tests passed, including a corrupt-clone fallback with a failed
download that leaves the old install in place, followed by a successful
repair. `check-fast` and `lint` passed on Linux.

### Follow-up: first verification of inherited bytes at the staging gate

The control already deferred verification of clone-only IDs during planning,
but still read and hashed inherited bytes while constructing each clone. The
candidate leaves same-offset bytes in the independent staging inode and
lets the mandatory uncached staging-tree check supply their first hash.
Ordinary copy/decode checks and the active Deep gate remain unchanged.
Only staged digest mismatches attributed to actual inherited positions can
trigger the one verified reconstruction attempt; missing/extra files or
mismatches in ordinary writes fail closed.

On the same MacBook/APFS and signed adjacent pair we reused one published
control sample and interleaved a fresh control between two candidate runs.

| Stage | Prior control | Fresh control | Candidate 1 | Candidate 2 |
| --- | ---: | ---: | ---: | ---: |
| Planning | 1.979 s | 2.026 s | 2.087 s | 1.953 s |
| Acquisition | 7.742 s | 3.879 s | 8.168 s | 4.537 s |
| Materialization | 16.541 s | 16.293 s | 1.725 s | 0.909 s |
| Staged verification | 16.675 s | 16.733 s | 16.826 s | 16.651 s |
| Active Deep verification | 16.610 s | 16.989 s | 17.304 s | 16.905 s |
| **Resolve + update** | **61.993 s** | **57.812 s** | **48.091 s** | **42.773 s** |

Median materialization fell from **16.417 s to 1.317 s** (92.0%); the
median whole update fell from **59.903 s to 45.432 s** (24.2%). The candidate
skipped the duplicate read of 16,370,656,666 bytes per update. Download
bytes (267,404,866), signed target, and the independent 173-file output
inventory SHA-256 matched in all four runs. Both candidates finished without
fallback. An offline corruption test verified that only inherited digest
mismatches permit fallback, and the integration test preserved the old
generation on failed recovery. The headless suite passed 75 tests; Linux
`check-fast` and `lint` passed. No live Linux or Windows timings were measured.

The reconstructed League macOS RPatch has a `PatchExecutor::HashChunks`
digest check and an indexed Verify route that can compare installed metadata
and chunk layout without hashing all installed bytes. The recovered code
does not establish that Riot runs two full content sweeps around promotion.
That iteration retained both content checks as Spatula's transaction policy.

### Follow-up: validate promoted files against their staging stamps

This iteration follows the indexed RPatch approach for the second gate:
recheck the full layout and active install state, but only rehash files
that lack an unchanged, in-memory stamp from this transaction's full staging
verification. The persistent Quick cache is not evidence for this gate.
Explicit Deep verification, crash recovery, and the Windows promotion path
still read the full content. A failed active check still rolls back.

On the same MacBook/APFS and signed `6037882 → 6045507` pair, one fresh
full-Deep control was interleaved between the two new trials. The other control
is the previous iteration's second accepted run. The Mac stayed awake with
`caffeinate -i` for the trial series.

| Stage | Prior control | Fresh control | Candidate 1 | Candidate 2 |
| --- | ---: | ---: | ---: | ---: |
| Acquisition | 4.537 s | 6.692 s | 7.017 s | 5.032 s |
| Staged verification | 16.651 s | 16.852 s | 16.694 s | 17.373 s |
| Active validation | 16.905 s | 16.735 s | 0.193 s | 0.247 s |
| **Resolve + update** | **42.773 s** | **45.090 s** | **29.967 s** | **28.312 s** |

Median active validation fell from **16.820 s to 0.220 s** (98.7%);
median update time fell from **43.93 s to 29.14 s** (33.7%). Both candidates
reused all 173 staging stamps and rehashed zero files at the second gate.
Every trial still passed a separate Deep check outside the timer and matched the
signed target, the independent 173-file SHA-256 inventory, and the download
size (267,404,866 bytes). The original source and patched baseline were kept.
The Mac headless suite passed 77 tests, including rollback after same-size
corruption with the original mtime restored; Linux `check-fast` and `lint`
passed. Linux has the same fast path when the stamps qualify, but no live
Linux or Windows timing was measured in this iteration.

## Iteration Rules

1. Change one performance boundary at a time; record the revision and local diff.
2. Keep source, target identity, storage, worker budget, and build mode matched.
3. Alternate control/candidate order when possible and compare individual phases,
   not only the total. Do not flush system caches or change host settings implicitly.
4. Require matching inventory digests and successful verification before accepting
   timings. Network failures, release drift, and interrupted trials are invalid;
   do not loop retries without explicit authorization.
5. Preserve copy-time chunk hashing, full staged verification, active validation,
   Deep verification during recovery, rollback, cancellation, and last-known-good
   retention.
6. Retain changes only when the measured benefit justifies their complexity.
   Parallel materialization previously regressed on this disk; increasing worker
   counts is not an established improvement.
