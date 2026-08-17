# First-Install Optimizations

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
Standalone `Ensure`, `Repair`, and `Update` retain four PBE workers. An initial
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
(backup/promote renames), `deep_verify` (active Deep verification of the
promoted tree), and `cleanup` (backup removal, work-set clearing, and the final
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
6. If repeated measurements show the two mandatory tree-verification gates are a
   critical path, evaluate larger read buffers, storage-aware bounded parallel
   hashing, and traversal/read ordering. Never replace active Deep verification
   with cache metadata or remove either staged or active trust gate.

The current production decision is therefore: keep `3+1` for `Run`, keep four
PBE workers and serial materialization for standalone updater operations, retain
both verification gates, and target safe prefix-bootstrap overlap next rather
than broadly increasing updater concurrency.
