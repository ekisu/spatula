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
materialization, staged verification, flush, promotion, active Deep verification,
and cleanup. Both mandatory verification gates remain inside reconcile's timer.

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

## Iteration Rules

1. Change one performance boundary at a time; record the revision and local diff.
2. Keep source, target identity, storage, worker budget, and build mode matched.
3. Alternate control/candidate order when possible and compare individual phases,
   not only the total. Do not flush system caches or change host settings implicitly.
4. Require matching inventory digests and successful verification before accepting
   timings. Network failures, release drift, and interrupted trials are invalid;
   do not loop retries without explicit authorization.
5. Preserve copy-time chunk hashing, staged verification, active Deep verification,
   rollback, cancellation, and last-known-good retention.
6. Retain changes only when the measured benefit justifies their complexity.
   Parallel materialization previously regressed on this disk; increasing worker
   counts is not an established improvement.
