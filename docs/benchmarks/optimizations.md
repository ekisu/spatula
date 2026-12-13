# Launcher Performance

## Update And Repeat Play

The September 2026 changes target avoidable work on an existing installation,
rather than increasing transfer or disk concurrency:

- Reconcile retains the verified local-chunk selection and download ranges
  produced by its own planning pass. It no longer hashes those candidates a
  second time merely to rebuild the same plan. Public preview plans are still
  separate from execution, and materialization re-verifies local bytes while
  copying. At the time, both verification gates still hashed all content.
- Local-chunk planning indexes target sizes and legacy records instead of
  repeatedly scanning all target chunks and installed files for each candidate.
- A healthy Quick inspection skips the verification-cache DELETE/INSERT
  transaction when all freshly checked entries equal the loaded map. Deep
  inspection still hashes content and refreshes the cache; misses refresh and
  damaged installs invalidate it as before.
- The September build overlapped optional account presentation refresh with
  client startup. The desktop now reuses the confirmed account presentation
  and validates the browser session before handing off the launch code.
  There is no parallel presentation worker to join on retry.

Offline regression tests check authorization retry, cancellation, cache write
counts, and update trust boundaries. These establish removed work, not a live
speedup percentage. The live follow-up below measures actual launcher behavior;
the older clean-install measurements do not measure warm-update planning or
repeat-Play latency.

The ignored Linux-only `planning_reads_local_content_once_per_reconcile`
synthetic benchmark uses a disposable 32 MiB reusable chunk and stops at
preflight. An offline run read 33,556,076 bytes for public planning and
33,559,117 bytes for locked reconcile planning, confirming that execution
planning reads that chunk once, not twice. These are process read-volume
counters, not physical disk throughput or end-to-end update timings.

### Live Follow-Up (2026-09-04)

An explicitly authorized Live BR1 Update & play reached the shipping process,
fresh Authorized evidence, and a ready frontend state in 213.069 s. About
162.104 s preceded authorization, launch authorization took 0.828 s, and client
startup took 50.135 s. This was a **development build**, not release performance.
The updater's detailed timings were previously conditional on a caller-provided
record, which production omitted, so that first update cannot be accurately
split into download, materialization, and verification timings. Production now
records those timings even without an external record, including no-op checks;
ready-prefix graphics timings also include healthy DLL comparisons.

A separate development warm Run reached ready in 56.476 s (3.516 s before client
startup, 52.960 s startup). A refused ProcessConflict attempt was excluded from
performance results. Cleanup review exposed that a newly created native platform
could signal prefix processes even without owning a child; Drop now requires
owned children, with an offline regression test preserving an existing process.

Release-mode A/B used the same current Live build
`rls-18.1.0.5423749.Set18.Shipping.live`, manifest `D326ABF36A2869A7`, and managed
Wine installation. Each trial freshly confirmed the Live region before starting
the timed Run operation, then used the normal authorization and full readiness
gate. Build time, that process-level region confirmation, and cleanup are outside
the Run timer; therefore these are Play-operation equivalents, not CLI
process-start wall times. No account data, general client logs, arguments, or
authenticated UI captures were collected.

The candidate starts Wine acquisition alongside TFT target resolution instead
of after it. It still overlaps reconcile, uses the existing 3+1 budget, joins
before post-reconcile inspection/prefix preparation, and cancels/joins on failure.
No release freshness cache or credential reuse was introduced.

| Trial Order | Discovery Schedule | Before Client Startup | Client Startup | Run To Ready |
| --- | --- | ---: | ---: | ---: |
| 1 | Serial | 2.179 s | 16.707 s | 18.886 s |
| 2 | Overlapped | 1.367 s | 15.882 s | 17.249 s |
| 3 | Overlapped | 1.335 s | 16.400 s | 17.735 s |
| 4 | Serial | 1.595 s | 15.884 s | 17.479 s |

Mean pre-client time fell from 1.887 s to 1.351 s (0.536 s), while mean Run time
fell from 18.183 s to 17.492 s (0.691 s). Only two trials per schedule were run;
network and client variance remain visible, and one overlapped trial had a longer
end-to-end time than its serial counterpart. This supports removing the small
serialization, **not a stable end-to-end speedup percentage**. The remaining
15.9-16.7 s in these controlled runs belongs predominantly to TFT startup, beyond
the launcher's frontend-readiness boundary. An additional untabulated release
warm-up reached ready in 17.609 s and is not mixed into the A/B means.

A release no-op Update completed in 0.685 s, with about 0.01 s in local reconcile
inspection. It did not install a new release and must not be compared to the
213-second development Update & play. Every test-owned client/prefix process
was stopped after its bounded trial, and the launch lease was allowed to drain
before the next one.

### Temporal progress replay

The offline ruler in `src/operation/run/temporal.rs` feeds timestamped
reconciliation events to the production aggregator. In the development
shell, run:

```bash
test-dev --lib temporal_ruler -- --ignored --nocapture
```

The ten synthetic scenarios vary planning delay, transfer size, stage
durations and staging overlap. For each, the tuple is mean absolute error
and p95 absolute error in percentage points, then seconds at a displayed
100% before completion. Every 100 ms the scorer compares the rounded
integer percentage to elapsed time divided by final duration. Each run
gets equal weight in its group's mean. Only the scorer knows the end
time; the estimator receives elapsed time and the current event.

For recorded inputs, set `SPATULA_PROGRESS_TRACE_DIR` to an existing,
empty directory outside the source and trial trees when running the
opt-in live benchmarks below. Set it again for the offline command.
Each successful trial creates a new `clean-N.tsv` or `update-N.tsv`;
columns are microseconds since resolution began, stage, completed,
and total (zero for unknown), ending with an End marker. Use separate
directories for separate benchmark invocations.

To record the first-install path without Wine, use a dedicated empty
trace directory and an existing scratch parent with room for a full
installation. Like the update comparison, this runs only with explicit
live opt-in and checks the verified inventory outside the timer:

```bash
SPATULA_LIVE_ENSURE_BENCH=1 \
SPATULA_BENCH_PARENT=/absolute/scratch/parent \
SPATULA_PROGRESS_TRACE_DIR=/absolute/empty/trace/directory \
SPATULA_BENCH_REPETITIONS=2 \
cargo test --release --test live_update_benchmark -- --ignored --nocapture
```

The trace includes resolution time but only records reconciliation
events. Clean scoring stops when reconciliation finishes, excluding
any parallel Wine work and prefix setup. Update scoring appends a
**modeled** 18 seconds for warm launch, based on historical release
timings. It does not measure login, client launch or interactive waits.
The game-only clean benchmark uses the same worker budget as Ensure;
the update benchmark has no concurrent Wine worker and uses four game
workers instead of three. Neither replay measures rendering delays or proves
accuracy on other disks, connections or releases.

### Temporal replay results (2026-12-12)

PBE target `rls-19.2.0.6133309.Set19.Shipping.pbe`, update source
`rls-19.1.0.6045507.Set19.Shipping.pbe`. Two game-only clean installs
and two updates independently verified 173 files (18,967,976,742 bytes)
and produced the same SHA-256 inventory digest:
`37e57370fc1a46d8c0bbae9ea294342d83a08dce5565eee770af7b93be5f06c8`.
The first combined Wine benchmark timed out and was discarded.

| Trace | Mean error before → after (pp) | p95 before → after (pp) | Premature 100% before → after |
| --- | ---: | ---: | ---: |
| Clean 1 | 17.983 → 4.704 | 37.810 → 17.318 | 42.181 s → 0 s |
| Clean 2 (held out) | 18.203 → 4.306 | 38.098 → 8.179 | 9.739 s → 0 s |
| Update 1 | 7.499 → 0.812 | 24.813 → 2.363 | 0 s → 0 s |
| Update 2 | 15.389 → 2.055 | 29.431 → 7.923 | 0 s → 0 s |

These are paired replays of the original fixed bands and the temporal
estimator on the same events. Clean 1 and both updates informed calibration;
only Clean 2 was held out. The clean-install p95 still exceeds 10 points
in the first trial. Across the ten synthetic scenarios, mean absolute error
fell from 9.50 to 3.64 points for clean installs and 9.28 to 3.54 for updates.
These results measure percentage accuracy, not a change in installation time.

### Real PBE Update Comparison

The standalone [iteration scenario](real-pbe-update.md) records the
exact local command, expected release identities, validation gates, and baseline.

`tests/live_update_benchmark.rs` performs an explicitly opted-in old-to-current
PBE update on disposable same-filesystem reflinks. Only validated managed game
files and install state are cloned; excluded client data, Wine, browser profiles,
and account presentation are never copied. Source content is read-only. Resolution
and reconcile are timed; an additional Deep verification and independent sorted
SHA-256 inventory comparison run afterward, outside the timer. Each trial root
is removed, and release/manifest drift invalidates comparisons.

The source was `rls-18.1.0.5372836.Set18.Shipping.pbe`, and all accepted trials
resolved `rls-18.2.0.5450971.Set18.Shipping.pbe`, manifest SHA-256
`310fd1af1137c1bc96b77a25e3bf645eb312bacb55dee082f9b4e8b9ea879d80`.
Each final inventory contained 173 files and 6,077,317,687 bytes, with aggregate
SHA-256 `a74244531a8d691d818bc877fb1e8b0541e1711e10a3f7831484120cab6c7eb4`.

The control restored only the redundant local-chunk verification/range-planning
pass; both variants retained the indexed chunk lookup, cache-write optimization,
and all copy/staging/active verification gates. Release builds, four update
transfer workers, and the same Btrfs volume were used throughout.

| Stage | Retained Plan T1 | Retained Plan T2 | Duplicate-Pass T1 | Duplicate-Pass T2 |
| --- | ---: | ---: | ---: | ---: |
| Planning | 22.519 s | 18.420 s | 37.939 s | 32.807 s |
| Acquisition | 62.178 s | 49.458 s | 56.010 s | 71.014 s |
| Materialization | 73.888 s | 70.936 s | 76.795 s | 75.707 s |
| Staged verification | 39.522 s | 35.885 s | 38.667 s | 35.650 s |
| Active Deep verification | 34.253 s | 32.786 s | 35.211 s | 34.203 s |
| **Resolve + update** | **234.257 s** | **209.653 s** | **246.457 s** | **251.124 s** |

Mean planning time fell by 14.903 s (35.373 s to 20.470 s), corroborating the
removed read pass. Mean total time fell by 26.836 s (248.791 s to 221.955 s,
10.8% observed), but CDN/disk/cache variance affects other stages: do not attribute
all of that wall-time difference to planning or advertise it as a stable speedup.
Trials were not interleaved. The server restart interrupted the original second
optimized trial; it is excluded. The completed first result was preserved, the
abandoned disposable root removed, and one replacement trial completed. All four
accepted inventories match, including across the resumed command.

At that point the largest local stages were serial materialization and the two
verification gates. Prior parallel-materialization experiments regressed on this
host's spinning disk. In the later [MacBook/APFS comparison](real-pbe-update.md#follow-up-validate-promoted-files-against-their-staging-stamps),
using in-memory staging stamps reduced median active validation from 16.82 s
to 0.22 s while retaining the full staging check and both gates.

Run this separately from offline checks, with an existing scratch parent on the
source's reflink-capable filesystem:

```text
SPATULA_LIVE_UPDATE_BENCH=1 \
SPATULA_BENCH_SOURCE=/absolute/path/to/old/managed/pbe \
SPATULA_BENCH_PARENT=/absolute/path/to/scratch \
SPATULA_BENCH_REPETITIONS=2 \
cargo test --release --test live_update_benchmark -- --ignored --nocapture
```

The local run used `/mnt/data1/tft-test` as its scratch parent because the older
canonical clean-install scratch path no longer existed. No benchmark directory
was left behind. This release-mode command is intentional; compilation is outside
the measured interval. Failed network or drift samples are invalid, not retries.

## Current pipeline

The PBE updater already acquires selective compressed chunk ranges with up to
four workers, resumes exact range suffixes, reuses verified installed chunks,
and uses Linux reflinks for reusable files where supported. On a clean install,
selective ranges save relatively little because almost every selected chunk is
required; bounded parallel transfer is the important first-run optimization.

The remaining avoidable serialization was in `Run`:

```text
resolve target
-> reconcile and verify PBE
-> download, verify, and extract Wine
-> initialize the Wine prefix
-> authorize and launch
```

Wine artifact acquisition does not depend on the PBE tree. Prefix initialization
does: `wineboot` uses the installed PBE directory as its working directory.

## Implemented

### Concurrent PBE and Wine acquisition

`Run` now starts Wine release discovery, download, verification, extraction,
and staged runtime promotion on a scoped worker while the operation thread
reconciles PBE. Both branches use the same operation cancellation token and are
joined before active-install inspection and Wine prefix initialization. A
failure in either branch cancels the other branch, and error selection preserves
the originating failure rather than reporting the sibling's cancellation.

The concurrent path assigns three transfer workers to PBE and one to Wine.
Standalone `Ensure` and `Repair` retain four PBE workers. An initial
measurement with four PBE workers plus Wine showed enough network and disk
contention to erase most of the theoretical gain, so five concurrent transfers
are deliberately avoided.

Wine progress is not interleaved into the sequential operation progress bands.
PBE progress remains monotonic; after both acquisition branches complete, prefix
bootstrap resumes the existing runtime progress path.

### Inline Wine digest verification

The runtime manager now owns the artifact file and hashes fresh response bytes
as they are written. Extraction still starts only after exact size and SHA-256
verification, preserving the existing trust boundary while removing a second
full read of a fresh artifact.

### Resumable Wine artifact

An interrupted runtime transfer remains as a digest-addressed file:

```text
wine/.runtime-<sha256>.tar.gz.part
```

On retry, the manager rejects symlinks and unexpected file types, hashes the
retained prefix, requests the exact remaining byte range, validates status,
final URL, `Content-Length`, and `Content-Range`, then continues the same digest.
A completed size or digest mismatch deletes the partial. A successful install
deletes it after staged extraction and runtime promotion.

### Runtime substage instrumentation

The runtime manager records per-substage wall time for release resolution,
download, retained-partial rehash, extraction, tree validation, promotion,
`wineboot`, and graphics payload install (`RuntimeTimings`). `ensure_latest`
and `ensure_prefix` log them at info level, and the live benchmark records
both branches and prints each substage per trial, so the dominant Wine
substage is measurable without profiling.

### Batch extraction durability

Instrumentation immediately exposed extraction as the dominant Wine substage:
403.7 and 434.3 seconds of the 439.3 and 461.1 second acquisition times in the
paired 2026-08-08 run (roughly 92%). Extraction previously called `sync_all` (a
full fsync) on every one of the runtime tree's ~4,000 regular files. On the same
spinning disk an isolated 4,000-file write test cost 255 seconds with per-file
fsync versus 42 seconds with a single end-of-write sync, so per-file fsync
dominated the substage.

Extraction now flushes each file to the page cache and issues one
filesystem-wide `syncfs` after the tree is complete, before validation and
promotion. The staged tree is still durable before its rename into place, so the
fail-closed promotion boundary is unchanged; only the number of flush barriers
changes. Non-Linux builds keep per-file `sync_all`.

A paired benchmark on the same host and filesystem, same PBE release and Wine
11.4, measured:

| Substage | Before, `2+1` | After, `2+1` | Before, `3+1` | After, `3+1` |
| --- | ---: | ---: | ---: | ---: |
| PBE reconcile | 345.988 s | 311.222 s | 368.894 s | 278.612 s |
| Wine download | 34.935 s | 11.003 s | 26.318 s | 28.710 s |
| Wine extract | 403.666 s | 36.344 s | 434.285 s | 48.414 s |
| Wine acquisition total | 439.295 s | 47.964 s | 461.137 s | 77.680 s |
| `wineboot` | 92.286 s | 96.075 s | 56.753 s | 83.981 s |
| Graphics payload | 0.318 s | 0.407 s | 0.260 s | 0.300 s |
| **First-install wall time** | **533.223 s** | **408.924 s** | **519.299 s** | **363.665 s** |

Observed improvement: 124.299 seconds (23.3%) on `2+1` and 155.634 seconds
(30.0%) on `3+1`. Both post-fix installations matched the same 4,307-entry
inventory SHA-256 `b1e49acf145b7360bd366bab0cb44e8e58a106c45ff1ae45a9f1fd8c42a9f7f6`
and passed deep verification, so the fix is byte-identical. These are single
live measurements; the roughly 11x extraction drop is corroborated by the
isolated disk test and far exceeds normal network variance.

Wine acquisition is no longer the parallel critical path: PBE reconcile now
exceeds it in both trials, reversing the margin recorded in the materialization
evaluation. Removing the extraction fsync storm also relaxed disk contention
during the overlapped phase, which plausibly explains the faster PBE reconcile
in the post-fix run.

Graphics payload install is reflink-backed (FICLONE with a plain-copy fallback
for unsupported filesystems) and skips only when the destination matches the
payload byte-for-byte.

### PBE reconcile substage instrumentation

The updater now records per-substage wall time for PBE reconcile
(`ReconcileTimings`): `plan` (initial health inspection, reuse planning, and
staging setup before any download), `acquisition` (verified range downloads),
`materialize` (staged file reconstruction), `staged_verify` (full staging tree
check), `flush` (the durability barrier over the staged tree), `promote`
(backup/promote renames), `deep_verify` (active validation of the promoted
tree, using qualifying staging stamps when available), and `cleanup` (backup
removal, work-set clearing, and the final
report). `reconcile` logs them at info level, and the live benchmark records
them alongside `RuntimeTimings`, so the dominant PBE substage is measurable
without profiling before the next PBE optimization.

#### First baseline (`3+1` budget)

Two `3+1` clean installs on 2026-08-08 on the same host and `/mnt/data1`
filesystem, PBE release `rls-18.1.0.5265981.Set18.Shipping.pbe`, Wine
`wine-11.4`, benchmark commit `9b9b2741e4e4` (dirty). Each trial completed deep
PBE verification and matched the 4,307-entry inventory SHA-256
`b1e49acf145b7360bd366bab0cb44e8e58a106c45ff1ae45a9f1fd8c42a9f7f6`, so the
baseline is byte-identical to prior installs. Compilation was outside the timer.

| Substage | Trial 1 | Trial 2 |
| --- | ---: | ---: |
| Reconcile plan | 0.053 s | 0.056 s |
| Range acquisition | 114.526 s | 122.062 s |
| Materialization | 73.879 s | 72.621 s |
| Staged verification | 40.863 s | 40.705 s |
| Durability flush | 0.422 s | 0.280 s |
| Promotion | 0.166 s | 0.150 s |
| Deep verification | 30.743 s | 37.268 s |
| Cleanup | 0.375 s | 0.408 s |
| **PBE reconcile total** | **261.269 s** | **273.775 s** |
| Wine acquisition | 81.628 s | 86.317 s |
| `wineboot` | 107.094 s | 69.857 s |
| **First-install wall time** | **369.777 s** | **345.345 s** |

Range acquisition dominates reconcile at roughly 44% in each trial, followed by
materialization (~27%), the staged-verification gate (~15%), and the active
Deep-verification gate (~12%). The staged durability flush is only 0.28-0.42 s:
the remaining per-file `sync_all` in `sync_tree` runs over page-cache-resident
files written moments earlier, so it is not the reconcile critical path on this
host. The two verification gates together add roughly 72-78 s of hashing and
are explicit safety invariants. The next PBE optimization should therefore
target acquisition and materialization rather than the durability flush.

### Adaptive whole-bundle acquisition: tested and reverted

A prototype merged a bundle's selected ranges into one span when the combined
gap bytes cost less than the requests they eliminated (each request budgeted at
2 MiB), keeping sparse selections selective. Offline tests pinned the boundary
behavior, but the paired live benchmark (2026-08-08, same host and `/mnt/data1`
filesystem, PBE release `rls-18.1.0.5265981.Set18.Shipping.pbe`, Wine 11.4,
commit `2fc3aad2b682` dirty, two `3 + 1` trials) showed no acquisition gain:

| Substage | Baseline T1/T2 | Adaptive T1/T2 |
| --- | ---: | ---: |
| Range acquisition | 114.526 / 122.062 s | 115.535 / 120.544 s |
| Materialization | 73.879 / 72.621 s | 73.709 / 74.193 s |
| Staged verification | 40.863 / 40.705 s | 39.375 / 39.783 s |
| Deep verification | 30.743 / 37.268 s | 35.869 / 36.386 s |
| **PBE reconcile total** | **261.269 / 273.775 s** | **265.389 / 271.924 s** |

Both trials matched the same 4,307-entry inventory SHA-256
`b1e49acf145b7360bd366bab0cb44e8e58a106c45ff1ae45a9f1fd8c42a9f7f6`. Acquisition
was unchanged within network variance, so either the rule rarely fires (a clean
install's selection is already near-contiguous, leaving few multi-range
bundles) or per-request overhead is not the acquisition bottleneck. The
production change and its tests were reverted; range acquisition remains
dominated by transfer and materialization.

### Bounded parallel materialization: tested and reverted

A prototype materialized required staged files through a bounded pool of two to
four scoped threads (largest files first) instead of the serial loop, with byte
delta progress over a channel. Offline tests covered output equality across
worker counts, progress monotonicity, and error propagation, and the live
benchmark (2026-08-09, same host and `/mnt/data1` spinning-disk volume, PBE
release `rls-18.1.0.5265981.Set18.Shipping.pbe`, Wine 11.4, commit `2fc3aad2b682`
dirty, two `3 + 1` trials with `materialize_workers=2`) showed a materialization
regression:

| Substage | Baseline T1/T2 (serial) | Parallel T1/T2 (2 workers) |
| --- | ---: | ---: |
| Range acquisition | 114.526 / 122.062 s | 120.679 / 146.111 s |
| Materialization | 73.879 / 72.621 s | 82.066 / 73.994 s |
| Staged verification | 40.863 / 40.705 s | 37.625 / 35.811 s |
| Deep verification | 30.743 / 37.268 s | 36.611 / 32.410 s |
| **PBE reconcile total** | **261.269 / 273.775 s** | **278.165 / 289.437 s** |

Both trials matched the same 4,307-entry inventory SHA-256
`b1e49acf145b7360bd366bab0cb44e8e58a106c45ff1ae45a9f1fd8c42a9f7f6`. The
materialization substage was 1.4-8.2 s slower with two writers: concurrent
staging writes contend on the single spinning-disk head, exactly the regression
the doc predicted for non-SSD storage. The worker pool and its plumbing were
reverted; staged materialization remains serial.

The prototype also exposed a real latent bug in the serial path: materialization
named its staging temp file with `with_extension("spatula-part")`, so sibling
files sharing a stem (`pakchunk1-WindowsClient.pak` and `.ucas`) mapped to the
same temp path. A single worker never noticed because the temp is created,
consumed, and renamed before the next file starts. The fix - appending
`.spatula-part` to the full file name so the temp path can never alias another
file - was kept, along with the file-level debug diagnostics and the reconcile
failure-code log that made the fault visible.

## Clean-install comparison

Measured on 2026-08-08 on the same host and `/mnt/data1` filesystem, using the
same current PBE release, `en_US` selection, and Wine 11.4 release. Compilation
was outside the timer. The benchmark stopped before authentication or client
launch and performed:

```text
trusted target resolution
PBE reconcile
active PBE inspection
Wine acquisition and prefix initialization
deep PBE verification (outside the duration, as an accuracy gate)
```

| Measurement | Pre-optimization | Optimized |
| --- | ---: | ---: |
| Target resolution | 1.092 s | 1.022 s |
| PBE reconcile | 247.483 s | 330.755 s |
| Wine acquisition | included below | 444.720 s, overlapped |
| Parallel acquisition wall time | n/a | 444.720 s |
| Active PBE inspect | 0.148 s | 0.202 s |
| Wine preparation/bootstrap | 338.498 s total | 100.989 s bootstrap |
| **First-install wall time** | **587.223 s** | **546.935 s** |

Observed improvement: **40.288 seconds (6.86%)**.

Concurrency increased each branch's isolated duration because PBE, Wine, and
runtime extraction share network and disk resources. The wall-clock result is
still lower because most Wine acquisition is hidden behind PBE reconciliation.
These are single live measurements and include normal CDN/network variance; use
repeated runs before treating the percentage as a stable product claim.

### Accuracy comparison

Both resulting installations passed the updater's deep content verification.
For an independent comparison, sorted inventories were generated for regular
files under `installs/pbe` and `wine/runtime`, excluding only the
generation-specific `.tft-launcher-state.json`. Every regular file was hashed
with SHA-256, and symlink paths and targets were compared separately.

| Inventory | Result |
| --- | --- |
| 4,198 regular files | exact path and SHA-256 match |
| 16 symlinks | exact path and target match |
| Regular-file inventory SHA-256 | `7edebd0487e89c87ea1b0748a6522405db18db775e1b3e916e2a56a99b13f542` |
| Symlink inventory SHA-256 | `a7896b7aa05d9187e73c609f284f5304e8931e98ec07d30940df745b585a9714` |

Generated Wine prefix state was not compared byte-for-byte because it is
mutable, host-generated state. Prefix readiness and graphics payload checks
completed in both runs.

## Follow-up evaluation

The committed optimization added 641 lines and removed 84, including tests and
this document. Its measured 40.288-second (6.86%) improvement removes genuine
serialization and also improves interrupted Wine download recovery. That change
is retained.

A later prototype added completed-range materialization scheduling, combined
PBE/runtime disk planning, a cross-process Wine lock, one-use runtime plans, and
concurrent progress aggregation. Including its benchmark and tests, it grew to
roughly 1,800 additional lines. The safety work was valid, but the performance
work did not demonstrate a wall-time return proportional to that complexity.
The production prototype was therefore discarded; only the benchmark harness
and its evidence are retained.

### Why materialization pipelining was dropped

The prototype could materialize a PBE file after all of its finalized range
dependencies arrived while unrelated ranges continued downloading. It preserved
range, chunk, staged-tree, journal, and active-install verification boundaries,
but required a dependency scheduler, interleaved progress accounting, new
temporary-file rules, and more complex cancellation/error coordination.

Wine acquisition remained the parallel critical path in every measured trial:

| Sample | PBE reconcile | Wine acquisition | Margin |
| --- | ---: | ---: | ---: |
| Pair 1, `2+1` | 344.494 s | 432.976 s | Wine +88.482 s |
| Pair 2, `3+1` | 366.401 s | 465.934 s | Wine +99.533 s |
| Hardened `2+1` | 385.670 s | 473.258 s | Wine +87.588 s |

Reducing PBE time inside that margin cannot reduce first-install wall time. The
535.651-second hardened sample is not evidence for pipelining: its prefix
bootstrap took 60.608 seconds, versus roughly 102-116 seconds in the paired run,
which accounts for much of the apparent improvement. Pipelining may be worth
reconsidering for standalone PBE operations only after a controlled PBE-only A/B
benchmark demonstrates a material gain.

Raw extraction from a growing PBE range or unverified Wine stream remains out of
scope.

### Repeatable live benchmark

`tests/live_clean_install_benchmark.rs` is ignored by default and requires both
`SPATULA_LIVE_CLEAN_INSTALL_BENCH=1` and an explicit absolute
`SPATULA_BENCH_PARENT`. The canonical run uses the default `3 PBE + 1 Wine`
budget (`SPATULA_BENCH_WORKERS=3`); setting it to `2` instead runs `2 + 1`, and
omitting it alternates both budgets across repetitions. Each trial uses
atomically created disposable roots, refuses release drift, runs deep PBE
verification, and compares canonical entry type, mode, size, SHA-256, and
symlink target inventories before accepting timings. The PBE state is included
after normalizing only its unique transaction generation. Wine prefixes are
validated through prefix bootstrap but are not compared byte-for-byte. Every
successful trial also asserts that cache ranges, partial runtime artifacts,
staging/backup generations, and transaction journals were removed; only
persistent updater lock files are allowed.
`AGENTS.md` records the operational safety rules and canonical invocation.

Run it after implementing each candidate optimization, so the change is measured
on the same `3 + 1` budget as its baseline rather than asserted. Use an existing
scratch parent under `/mnt/data1` (a free-space scratch volume on the benchmark
host); each trial creates and removes an atomic child root there, and every
trial needs enough free space for one full install.

Run it outside normal offline checks with:

```text
SPATULA_LIVE_CLEAN_INSTALL_BENCH=1 \
SPATULA_BENCH_PARENT=/mnt/data1/spatula-bench-scratch \
SPATULA_BENCH_WORKERS=3 \
SPATULA_BENCH_REPETITIONS=2 \
cargo test --release --test live_clean_install_benchmark -- --ignored --nocapture
```

#### Three-pair worker-budget measurement

On 2026-08-08, three alternating clean-install pairs used PBE release
`rls-18.1.0.5265981.Set18.Shipping.pbe` and Wine `wine-11.4` on the same
filesystem. Each trial completed deep PBE verification and exact inventory
comparison. Times include target resolution, prototype planning, concurrent
acquisition, active inspection, and Wine prefix bootstrap; compilation is
excluded.

| Pair | Order | `2+1` | `3+1` | `2+1` minus `3+1` |
| --- | --- | ---: | ---: | ---: |
| 1 | `2+1`, `3+1` | 539.899 s | 560.972 s | -21.073 s |
| 2 | `3+1`, `2+1` | 589.624 s | 583.895 s | +5.729 s |
| 3 | `2+1`, `3+1` | 587.540 s | 591.169 s | -3.629 s |
| Median | alternating | 587.540 s | 583.895 s | +3.645 s |

`3+1` has the lower median by 0.62%, while `2+1` wins two of the three paired
comparisons. Runtime acquisition was the parallel critical path in every trial,
and total times span 51.270 seconds, so the observed difference is not strong
enough to justify changing the production budget. `Run` retains `3+1`, and
standalone updater operations retain four PBE workers. More repetitions under a
controlled network would be needed to claim a stable worker-budget advantage.

A later hardened-harness run completed one valid `2+1` trial in 535.651 seconds.
It compared 4,307 normalized inventory entries with SHA-256
`b1e49acf145b7360bd366bab0cb44e8e58a106c45ff1ae45a9f1fd8c42a9f7f6` and
left no trial root or transient transaction artifacts. The paired `3+1` trial
failed with `RetryableNetwork` and was excluded rather than retried or reported
as timing evidence.

### Extracted-size metadata decision

GitHub's release asset API exposes compressed `size` and `digest`, but no exact
tar-stream or extracted-file size. The current Wine release is also mutable and
its checksum sidecar is trusted through the approved HTTPS repository boundary,
not a pinned publisher signature. Gzip `ISIZE` remains progress-only because it
is modulo 2^32.

A future runtime release contract should add a signed or otherwise pinned
manifest containing the archive SHA-256, exact tar-stream size, exact regular
file byte sum, and entry count. Until then, a combined preflight must either use
an operationally expensive upper bound or remain deferred; gzip `ISIZE` must not
be promoted into a trust input.

### Next avenues

1. Measure prefix bootstrap independently. `wineboot` is now the largest
   remaining Wine stage at 57-96 seconds, and the leading serial stage after
   Wine acquisition stopped being the critical path. First validate it with a
   stable launcher-owned working directory rather than the installed PBE tree;
   if clean-prefix readiness and an explicit interactive launch still succeed,
   overlap Wine acquisition, `wineboot`, and graphics setup with PBE reconcile.
   Current measurements suggest that could hide most of the serial bootstrap.
   Any prefix seed must exclude user, authentication, account presentation, and
   host-generated sensitive state.
2. Improve runtime delivery only for bandwidth and resilience, not wall time:
   download plus extract now totals roughly 36-48 seconds. The release tarball
   still ships unused content (`include/` and the `bin/` dev tools total about
   65 MiB uncompressed), and compression choices should be evaluated using
   download-plus-extraction wall time rather than archive size alone. Parallel
   Wine ranges and a large-artifact CDN are no longer justified by the current
   measurements.
3. Revisit completed-range materialization for standalone PBE operations. PBE
   reconcile is the parallel critical path again, but only a controlled
   PBE-only A/B benchmark with a meaningful threshold can justify the
   transaction and progress complexity. Raw extraction from a growing PBE range
   or unverified Wine stream remains out of scope.
4. Publish trusted extracted-size metadata so combined disk preflight can be
   accurate without a 32 GiB worst-case reservation.
5. Consider batching completed-range durability only after defining the required
   crash-resume guarantee. Each range currently syncs its file and cache
   directory; a Linux batch barrier could reduce stalls, but this changes resume
   durability rather than content trust and has no measured benefit yet.
6. If repeated measurements show full staging verification is still a critical
   path, evaluate larger read buffers, storage-aware bounded parallel hashing,
   and traversal/read ordering. Keep both trust gates and never use persisted
   cache metadata as evidence for the active gate.

The current production decision is therefore: keep `3+1` for `Run`, keep four
PBE workers and serial materialization for standalone updater operations, retain
both verification gates, and target safe prefix-bootstrap overlap next rather
than broadly increasing updater concurrency.
