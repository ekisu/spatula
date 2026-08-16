# Remaining First-Install Optimizations

The remaining opportunities split into end-to-end first-run improvements and
PBE-reconcile improvements. The strongest overlooked PBE opportunity is the
per-file durability barrier in `sync_tree`; the largest end-to-end opportunity
is hiding prefix bootstrap behind PBE reconciliation.

## Highest-value avenues

### Overlap prefix bootstrap with PBE reconciliation

`wineboot` currently waits for PBE reconciliation because it uses the installed
PBE tree as its working directory (`src/runtime.rs`). That appears to be an
incidental dependency rather than a Wine requirement.

If clean-prefix validation succeeds with a stable launcher-owned working
directory, the runtime worker could perform:

```text
Wine acquire -> wineboot -> graphics payload
```

while the main worker performs PBE reconciliation. In the latest measurements,
Wine acquisition plus bootstrap finishes in roughly 132-174 seconds, below the
279-311 second PBE reconciliation. This could therefore hide nearly the entire
remaining 57-96 second serial bootstrap.

Validate this with clean-prefix readiness and a successful explicit interactive
launch. Generated prefixes are mutable host state and should not be expected to
match byte-for-byte.

### Remove the PBE per-file fsync storm

The same durability pattern already removed from Wine extraction still exists
in `sync_tree`: every staged PBE file receives `sync_all`, followed by directory
syncs (`src/updater/transaction.rs`).

On Linux, evaluate the same model used by runtime extraction:

```text
finish the complete staged tree
-> issue one syncfs barrier
-> validate and promote
```

Keep the existing behavior on other platforms. This preserves the requirement
that the staged tree is durable before promotion while potentially eliminating
many expensive flush barriers. It is the smallest promising PBE-specific
change.

Instrumentation evidence (first `3+1` baseline) shows the current flush is only
0.28-0.42 s because `sync_tree` runs over just-written, page-cache-resident
files. A Linux batch `syncfs` is therefore unlikely to move reconcile wall
time on this host; revisit only with evidence from a slower or less cached
storage tier.

## PBE substage instrumentation

`PBE reconcile` is currently one 279-311 second timing bucket. Record separate
wall times for:

- Initial health inspection and planning
- Range acquisition
- Materialization
- Staged verification
- Durability flush
- Promotion
- Active Deep verification
- Cleanup

This instrumentation should precede another complex optimization. It will show
whether downloads, materialization, repeated hashing, or `sync_tree` now
dominates.

Implemented as `ReconcileTimings` (logged by `reconcile` and collected per trial
by the live benchmark). The first `3+1` baseline (2026-08-08, commit
`9b9b2741e4e4`) recorded 261.3/273.8 s reconciles split as: range acquisition
~114-122 s, materialization ~72-74 s, staged verification ~41 s, deep
verification ~31-37 s, and a durability flush of only 0.28-0.42 s. Downloads,
materialization, and the two mandatory verification gates therefore dominate;
`sync_tree` does not.

## Acquisition improvements

### Adaptively fetch nearly complete bundles

Clean installations require almost every selected chunk, but ranges are only
merged across gaps of at most 1 MiB. When selected coverage is high, fetching a
whole RBUN or accepting larger gaps may be faster by reducing:

- HTTP range requests
- Range files and renames
- Per-range `sync_all` and directory syncs
- HDD seeks during later materialization

Use a cost rule based on extra gap bytes versus request and range count rather
than globally increasing the merge threshold.

Run the live clean-install benchmark after implementing this change (and after
each later candidate optimization), using an existing scratch parent under
`/mnt/data1` and the default `3 + 1` worker budget for two trials; the harness
measures the change against the same `3 + 1` baseline instead of asserting it.

*Tested and reverted.* A cost-rule prototype collapsed a bundle's several
ranges into one span when the combined gap bytes cost less than the requests
they eliminated (each request budgeted at 2 MiB), keeping sparse selections
selective. Offline tests pinned the boundary behavior. The paired live
benchmark (2026-08-08, same host/volume/release, two `3 + 1` trials, commit
`2fc3aad2b682` dirty) recorded acquisition at 115.5/120.5 s versus the
114.5/122.1 s baseline - unchanged within network variance - and identical
4,307-entry inventory SHA-256 `b1e49acf145b7360bd366bab0cb44e8e58a106c45ff1ae45a9f1fd8c42a9f7f6`.
The rule either rarely fires (a clean install's selection is already
near-contiguous, so 1 MiB merging yields one range per bundle) or per-request
overhead is not the bottleneck. The production change and its tests were
reverted; acquisition remains dominated by transfer and materialization.

### Batch range durability

Every completed range currently performs `output.sync_all()` and then syncs the
cache directory. A Linux batch barrier after all acquired ranges could reduce
stalls.

This changes crash-resume durability, not content trust: corrupt or incomplete
artifacts are still rejected during verified decoding. Define the required
interrupted-download durability guarantee before changing this behavior.

## Materialization

### Try bounded parallel file materialization after acquisition

Current materialization processes files serially after all ranges finish. A
small two-worker experiment is substantially simpler than completed-range
scheduling and may help when decompression is CPU-bound or storage is
SSD-backed.

It may regress spinning-disk performance, so retain it only with
filesystem-specific benchmark evidence.

*Tested and reverted.* A bounded two-to-four-worker pool with byte-delta progress
was implemented and pinned by offline tests, then measured on the same
`/mnt/data1` spinning-disk volume (2026-08-09, two `3 + 1` trials, commit
`2fc3aad2b682` dirty). Materialization regressed 1.4-8.2 s (82.066/73.994 s vs
the 73.879/72.621 s serial baseline) and reconcile total rose 16.9/15.7 s;
identical 4,307-entry inventory SHA-256
`b1e49acf145b7360bd366bab0cb44e8e58a106c45ff1ae45a9f1fd8c42a9f7f6`. Concurrent
staging writes contend for the single spinning-disk head, the predicted
regression, so the worker pool was reverted; materialization stays serial. The
experiment exposed and fixed a latent bug: the staging temp name used
`with_extension("spatula-part")`, which aliases shared-stem siblings like
`pakchunk1-WindowsClient.pak`/`.ucas` (invisible serially, fatal when
parallel). The temp name now appends `.spatula-part` to the full file name, and
file-level debug diagnostics plus a reconcile failure-code log were kept.

### Reconsider completed-range pipelining with a strict threshold

Now that PBE is again the critical path, the discarded scheduler is
performance-relevant. Its roughly 1,800-line implementation cost remains hard
to justify. First run a controlled PBE-only prototype and require a meaningful
improvement, such as at least 10% or 30 seconds, before restoring the full
transaction, cancellation, and progress machinery.

Raw extraction from a growing PBE range or an unverified stream remains out of
scope.

## Verification

Materialization verifies chunks, then the staging tree is fully verified, and
the promoted tree receives another Deep verification. The latter two are
explicit safety invariants and must remain.

If instrumentation shows hashing is substantial, evaluate:

- Larger read buffers than 64 KiB
- Bounded parallel hashing on SSDs
- Parallel hashing of page-cache-resident files
- Better traversal and read ordering

Do not replace active Deep verification with cache metadata or remove either
trust gate merely for speed.

## Longer-term avenues

### Ship a sanitized trusted prefix seed

A runtime-version-specific pristine prefix could avoid most `wineboot` work. It
must exclude authentication, user identity, machine-specific sensitive state,
and mutable client data. Portability across hosts and Wine versions requires
strong validation. This is more complex than overlapping bootstrap and should
come later.

### Slim or recompress the Wine runtime

Removing unused development content and benchmarking alternative compression
remains useful for bandwidth and resilience, but the current 36-48 second
download-plus-extraction stage is not the end-to-end critical path.

## Recommended order

1. Instrument PBE reconcile substages. *Done; the first baseline shows range
   acquisition and materialization dominate while the durability flush is
   negligible.*
2. Test adaptive whole-bundle acquisition, the current measured dominant cost.
   *Done; the cost-rule prototype measured 115.5/120.5 s acquisition versus the
   114.5/122.1 s baseline (within network variance) and was reverted. Range
   acquisition is dominated by transfer and materialization, not per-request
   overhead, on this host.*
3. Evaluate materialization after acquisition evidence lands; a two-worker
   experiment is cheap, but it may regress spinning-disk performance.
   *Done; the two-worker pool regressed materialization 1.4-8.2 s on the
   `/mnt/data1` spinning-disk volume and was reverted. Materialization stays
   serial; the experiment's temp-name collision fix and diagnostics were kept.*
4. Only then reconsider the Linux batch `syncfs` prototype; the baseline shows
   the staged flush is not currently a reconcile cost on this host.
5. Validate `wineboot` with a launcher-owned working directory and overlap
   prefix setup with PBE reconciliation (independent of the PBE substage
   evidence).

Broadening updater concurrency, parallel Wine ranges, a large-artifact Wine
CDN, raw extraction from unverified streams, and removal of either verification
gate are not justified by the current evidence.
