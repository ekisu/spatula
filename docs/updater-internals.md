# Updater Internals

This document explains how the patcher/updater actually works: release
discovery, RMAN/RBUN parsing and verification, the verification cache, health
classification, and the transactional reconcile that stages and promotes client
generations. It complements the high-level glossary and invariants in
`CONTEXT.md`.

The code lives in `src/updater/` (parsing, transaction, verification cache,
health, state, model, and path validation) plus `src/services/http.rs` for the
network boundary. The intent here is to describe the algorithms and the
fail-closed invariants; precise code-level detail belongs in the module source.
Entry points are named so you can find them in the crate. Read this document
when changing any code that a client generation passes through, so the
guarantees stay intact.

## The trust chain

The pipeline enforces a dependency chain of trust stages. Each stage must
complete before the next can be trusted:

```text
pinned signing key
  -> authenticated RMAN bytes
  -> manifest bundle and chunk metadata
  -> authenticated bundle/chunk layout
  -> verified chunk content
  -> selected file layout
  -> verified staged generation
  -> verified active generation
```

This is a *trust dependency* ordering, not a temporal pipeline. Selection
("selected file layout") happens during discovery, before any content bytes are
fetched; compressed-frame and chunk verification happen during materialization.
Staged-generation verification hashes the entire selected content before
promotion. Active-generation validation checks the promoted tree before commit
and rehashes files that do not match qualifying staging evidence.

## Discovery (from client config to a trusted manifest)

All discovery work lives in `ReleaseInspector::inspect`. Every failure returns
`LauncherError::UntrustedRelease`.

1. **Client config** is fetched from the pinned
   `clientconfig.rpg.riotgames.com` patchline endpoint, capped at 16 MiB. The
   final URL must equal the requested URL exactly: **redirects are refused, not
   followed**.
2. `checked_https` pins the transport contract for every endpoint: scheme
   `https`, exact host, no userinfo, port 443 or default.
3. **`resolve_artifact_for`** walks the config for the selected closed namespace:
   `keystone.products.teamfighttactics.patchlines.pbe` or `.live`. It requires
   *exactly one* matching configuration and *exactly one* candidate whose
   product is pinned to `teamfighttactics`. PBE pins `global` / `pbe-global`;
   Live pins the account region / `live-<region>`.
   `excluded_paths` must equal `["Engine/Saved", "TFT/.sentry-native",
   "TFT/Saved"]` exactly. Locale and component contracts are read here.
4. `sieve_url` builds the release-list URL against `sieve.services.riotcdn.net`,
   re-validating the product/version-set pin.
5. **`resolve_release`** requires *exactly one* release, a URL under
   `teamfighttactics.secure.dyn.riotcdn.net` whose path is exactly
   `channels/public/releases/<16-hex>.manifest`, and that the published release
   id equals that hex `manifest_id`.
6. The **RMAN manifest** is fetched (cap: 128 MiB compressed + signature +
   header), URL- and size-pinned the same way, parsed, and its `id` must equal
   the release's `manifest_id`.

### `select_target`

`select_target` turns an authenticated manifest plus the locale/components
selection into a `TrustedTarget`: a sorted, validated list of managed files.

- Selectors (locale + components) must be a strict subset of the manifest's
  flag strings.
- A file is included when it has no flags or shares any selector flag.
- **Links are rejected**: a manifest file with a `link` field makes the whole
  target untrusted.
- Files are sorted by lowercase path; the result passes
  `TrustedTarget::validate`.

Known gap: chunk-id lookup during target selection is an unguarded map index
and can panic if `select_target` is ever called with a hand-constructed
`AuthenticatedManifest` containing dangling chunk ids. Manifests produced by
`parse_rman` are safe because chunk-id existence is validated during body
parsing. Hardening this is a candidate if `select_target` stays public.

## RMAN: the authenticated manifest

`AuthenticatedManifest` carries a `version`, `id`, a SHA-256 over the entire
signed blob, bundles, chunks, flag strings, and files.

### Signature verification

`parse_rman` verifies **before decompression**:

- The blob starts with `RMAN`, version is `2.0` or `2.1`, and the length bounds
  (header offset, compressed size, body size) all check out with checked
  arithmetic.
- `PinnedRmanKey` wraps a 2048-bit RSA public key that is validated against an
  embedded fingerprint.
- Signature verification runs RSASSA-PKCS1-v1_5 with SHA-256 over the signed
  region.

### Decompression and body parsing

- The manifest body is zstd, possibly with a seek table; the decoder rejects
  trailing garbage and size mismatches.
- Body parsing reads the six tables (bundles, flags, files, directories,
  chunks). Notable rules:
  - Duplicate chunk ids across bundles must agree on sizes.
  - The path assembly walks the directory parent chain with a cycle guard.
  - A file mask bit without a matching flag string rejects the whole manifest
    (the unknown-feature rejection).
  - Every assembled path must pass managed-path validation.

## RBUN: bundles and chunk reconstruction

- `Bundle` has an exact `size()`: payload + 16 bytes of per-chunk metadata +
  20-byte footer.
- The public `validate_bundle` and `validate_bundle_file` APIs retain full-RBUN
  semantics: exact size, every per-chunk metadata row, the footer (`RBUN`
  magic), and full decoding of every chunk.
- Reconcile uses bundle and chunk coordinates from the authenticated RMAN and
  fetches only merged compressed payload ranges. Materialization seeks relative
  to each artifact's absolute base offset and rejects truncated or overlong
  compressed frames.
- Chunk decoding slices the compressed payload at the chunk's cumulative
  offset, decompresses, and verifies content addressing: the **chunk id is the
  first 8 bytes of the BLAKE3 hash of the decompressed chunk**. Chunks are
  content-addressed by construction.
- The updater derives IDs of all-zero chunks at power-of-two sizes from 1 byte
  through 8 MiB. It generates those bytes only when both the ID and the size
  match the authenticated manifest and selected chunk. They need no local or
  CDN source, although a coalesced range may incidentally include their frames.
  The normal generation verification still reads and hashes the output.

## Verification cache

`src/updater/verification_cache.rs` owns `<data_root>/verification.sqlite3`
(schema v1). It lives at the data root, not under `cache/`, because it is a
persistent performance bookkeeping file rather than a transient working file.

- Schema: `verified_files(generation, manifest_sha256, path, size, stamp)`,
  keyed per install generation and manifest identity.
- `load`, `replace` (transactional DELETE-then-INSERT), and `invalidate` are
  the only operations.
- The `stamp` is an opaque platform-specific metadata blob: on Linux/macOS it is
  a tagged persistent filesystem ID (`fstatfs` `f_fsid`, falling back to `st_dev`
  with a distinct tag only when `f_fsid` is all zero) plus
  inode/length/mtime/ctime; on Windows, volume serial + file index + attributes +
  times + size. Using `f_fsid` keeps stamps stable across reboots on Btrfs and
  other filesystems with dynamic anonymous `st_dev` numbers. Entries are never
  shared across platforms.

### When entries are reused vs. re-verified

Rules enforced in `health.rs`:

- **Quick mode** may reuse a cache entry, but only when the freshly-stat'd
  stamp and size match byte-for-byte. A match means the file is assumed verified
  **without hashing**; any drift forces full content verification.
- **Deep mode never reads the cache**; it always hashes content.
- **Staged verification** is always uncached.
- **Active-generation validation** (before commit) rechecks the promoted install
  state and inventories the whole tree. During uninterrupted reconcile, Linux
  and macOS may reuse current-transaction stamps from the uncached staging
  pass: device, inode, length, mtime, and ctime must all match, and the ctime
  must have a nonzero subsecond component. Files without qualifying stamps
  and files whose stamps changed are rehashed.
  Windows and recovery without the in-memory stamps still Deep-verify.
  This gate never loads stamp evidence from SQLite; it can refresh SQLite
  after validation to speed up ordinary Quick inspection.
- A cache miss or cache-open failure falls back to content verification
  (warn-only; the operation never fails because the cache is broken).
- Refresh is transactional (replace for a `Current` outcome) or an
  `invalidate`; update failures are warn-only. A successful Quick inspection
  skips replacement when its freshly checked entries equal the loaded map.
  Deep verification still refreshes the cache after hashing.

## Health inspection and classification

`health.rs` classifies an install. Routine Quick inspection uses the persistent
cache. Explicit Deep verification and the uncached staging scan read every
file. Promoted validation has its own transaction-scoped evidence policy.

Top-level gates (`inspect`), in order: cancellation, unfinished journal
(`Interrupted`, or `Foreign` when the journal/active state belongs to another
track), missing root (`Absent`), non-directory root (`Foreign`), empty root
(`Absent`), missing state file (`Foreign`), invalid state (`Foreign`), track
mismatch (`Foreign`), release identity mismatch (`Outdated`), selection mismatch
(`Damaged`), then the per-file tree walk.

Per-file walk:

- Inventory walks the whole tree keyed by lowercase relative path; symlinks
  anywhere and duplicate lowercase paths are unsafe. Excluded paths are
  skipped.
- Expected files: absent -> `missing`; present -> verified; unverified ->
  `damaged`.
- Inventoried files not expected -> `obsolete`.
- Any of missing/damaged/obsolete -> `Damaged`.

File verification is chunk-granular: a file is damaged when any single chunk's
BLAKE3 prefix mismatches, size mismatches, trailing bytes exist, or the
post-read stat no longer matches the pre-read stat (the file changed while being
verified).

Sequential verification reads ahead into a bounded buffer and hashes each chunk
directly from that buffer. Read-ahead does not move the authenticated chunk
boundaries or change EOF, cancellation, or pre/post file identity checks.

## Transaction and reconcile

`src/updater/transaction/mod.rs` coordinates the single reconciliation engine
behind `Ensure`, `Repair`, and `Run`. Callers can preview a plan or request
reconciliation; preflight, staging and promotion stay inside the transaction.

- `planning.rs` and `local.rs` classify files, select local sources and budget space.
- `ranges.rs` indexes compressed ranges and owns the transient work set;
  `download.rs` fetches one resumable range.
- `pipeline.rs` schedules transfers and staging jobs. `materialize.rs` rebuilds
  individual files and `verification.rs` checks reusable, staged and promoted data.
- `journal.rs` owns the root lock, recovery and rollback. `files.rs` provides
  filesystem primitives, including durable replacement and tree sync.

### Planning (`plan`)

Classifies each target file against the installed state and disk: `reusable`
(identical chunk list and flags, and content hashes clean), `replacement`,
`addition`, or `removal`. For non-reusable files it also content-verifies
installed chunks and plans only missing compressed ranges. Computes download
(only missing range suffixes), staging, and backup bytes, a
promotion overhead (`staging_bytes / 20` with a 64 MiB floor), and the
`required_install_free` / `required_cache_free` figures preflight will check.
Reconcile keeps this local-chunk selection and range plan within its root-lock
lifetime instead of re-hashing candidates to rebuild it. Copy-time local-chunk
verification and both generation-verification gates remain independent checks;
a public preview plan is never reused as execution authority.

Local-source planning indexes needed chunk IDs, then walks installed files in
path and byte-offset order. It stores only verified winners, not every repeated
occurrence. A corrupt candidate leaves the ID pending so a later copy can still
supply it. The existing schema 1 authenticated-layout and same-index hints are
merged per file; they are still content-checked before selection.

For an outdated install, locked reconcile can defer source verification for an
ID only when every occurrence that needs reconstruction has a same-offset
clone hint. Public plans still verify sources, as do repairs of the current
generation. A shifted or unclonable-by-layout occurrence keeps the entire ID
in the normal plan. Deferred IDs are not read from the installed tree or
requested during acquisition merely as a fallback for a healthy staged clone.

### Preflight

- Creates the managed-root parent and cache root (refusing symlinked/missing
  parents).
- Checks volume affinity with the space probe and raises
  `InsufficientSpace` when `available` is below the requirement.

### Reconcile phases

`reconcile` runs under a cross-process `RootLock` (`ProcessConflict` on
contention) and is fully journaled:

1. Refuse an installed or journaled release track different from the target,
   then `recover` (crash recovery, below).
2. Quick health inspect; `Current` exits early (no-op), `Foreign` refuses.
3. **Downgrade refusal**: a comparable target older than the installed
   generation is refused (`UntrustedRelease`). The release-order parser
   translates `rls-A.B-C-D` style versions into comparable tuples; unparseable
   versions are not comparable and do not refuse.
4. `plan`, then `preflight`.
5. A fresh 32-hex `generation`; staging and backup siblings named after it
   (backup uses the installed generation = last known-good). Pre-existing
   staging/backup -> `UnresolvedTransaction`.
6. Journal written at `Prepare` phase.
7. The body: create staging; copy the excluded-path directories (user data) and
   reusable files; fetch required compressed ranges; materialize each required
   file from range artifacts, verified local chunks, and optionally retained
   bytes on a copy-on-write clone, via `.spatula-part` temp
   files. If a deferred chunk has no usable source or the staging hash check
   finds a mismatch at an unchecked inherited position, discard only staging
   and replan once without deferral under the same lock and `Prepare` journal.
   Re-run disk preflight and reuse matching cached ranges. Missing/extra files,
   metadata drift, cancellation, and mismatches in ordinary writes do not
   trigger the clone retry.
   **Staged-tree
   verification (uncached) must be `Current` else `UntrustedRelease`**; write
   `InstallState` into staging and reload it (round-trip validation); fsync the
   tree; journal to `Backup`; rename old root to backup; journal to `Promote`;
   rename staging to root; journal to `Validate`; **active validation against the
   current staging proof must be `Current` else `UnresolvedTransaction`**; journal to
   `Commit`; journal to `Cleanup`; delete backup, clear the bundle work set,
   then delete the journal.
8. Final report comes from a Quick inspect (a reporting pass, not a fresh
    verification gate - it may reuse the just-refreshed cache).

Per-substage timings are recorded and logged for production reconciliation even
when the caller does not provide a `ReconcileTimings` record. A no-op reports its
health/planning duration and zero for the mutating stages. A supplied record is
reset for each call so prior update timings cannot leak into a later no-op.

### Bundle work set

`<cache_root>/` holds explicit byte-range artifacts named
`<BUNDLE>.<START>-<END>.range` and resumable `.range.part` files. All three
coordinates are fixed-width absolute hexadecimal values. Legacy `.bundle` and
`.bundle.part` names are still recognized for safe purge, clear, and symlink
rejection, but new reconciles acquire range artifacts only. The work set exists
only for the duration of a reconcile, not as a persistent cache:

- Stale bundle files left by a cancelled or interrupted reconcile are purged at
  the start of the next **mutating** reconcile, before the space check, so the
  freed disk is accounted for. The required bundle ids of the new reconcile are
  protected from that purge. The `Current` no-op path never mutates `cache/`.
- Missing chunk intervals are grouped by bundle and merged when the compressed
  gap is at most 1 MiB. A complete artifact is accepted only at its exact named
  length; a partial resumes at `START + partial_length`. The HTTP response must
  exactly repeat the requested absolute start/end and the authenticated total
  bundle size. Planning counts only each missing suffix as `download_bytes`.
- Acquisition does not decompress ranges. Up to four bounded standard-thread
  workers transfer independent ranges. `Run` reserves one transfer slot for
  concurrent Wine acquisition and uses three PBE workers; standalone updater
  operations use all four. After the first error workers stop
  taking queued work, all started workers are joined, and partials remain
  resumable. Workers send byte deltas to the reconcile thread, which alone
  invokes the aggregate monotonic progress callback. Network calls remain
  bounded by the source adapter's configured timeouts.
- Materialization validates each compressed frame boundary, decoded size, and
  BLAKE3 chunk id. A corrupt complete range is deleted on failure so the next
  reconcile downloads it again.
- Once the active tree has passed validation and the journal has
  advanced to `Cleanup` (a "successful commit"), `clear_work_set` deletes every
  bundle and partial. A failure there propagates and leaves the journal at
  `Cleanup`, so the next run's `recover` finishes it. Rollback and interruption
  deliberately keep the work set so partials stay resumable.
- `purge_work_set`/`clear_work_set` refuse symlinked bundle- or range-named entries
  (`UnsafePath`). There is no size cap and no LRU eviction: the work set is
  bounded by a single reconcile.

### Crash recovery (`recover`)

- No journal -> done.
- Journal at `Prepare`/`Backup`: roll back without touching the (still intact)
  old root.
- Journal at `Promote`/`Validate`: re-run active-tree verification (Deep).
  Success keeps the active tree; failure rolls back to the backup.
- Journal at `Commit`/`Cleanup`: the active tree already passed validation.
  A valid matching generation is retained and cleanup finishes without comparing
  it to a newer discovered release; otherwise recovery restores an available
  backup or fails closed without deleting the only active tree.
- New journals use schema 2 and pin channel plus version set. Legacy schema 1 is
  accepted only as PBE. The journal also requires a 32-lowercase-hex generation,
  sibling staging/backup paths with expected prefixes, no symlink, and no unknown
  fields.

### Rollback

`rollback` refuses symlinks and then removes the active root (when promoted),
removes staging, and renames the backup back into place - restoring the last
known-good until commit.

### Cancellation

`CancellationToken` is an `Arc<AtomicBool>`. Checkpoints sit at every bounded
boundary (per reusable file, per range, per materialized file, per chunk, per
network step). Cancellation never interrupts a critical section mid-operation:
it takes effect at the next checkpoint, and because journal phases advance only
between checkpoints, a cancelled closure is converted into a journaled
rollback.

### Durability

`durable_replace` writes to a create-new temp, syncs, atomically renames
(with write-through semantics on Windows), then fsyncs the parent directory
(no-op on Windows).

Materialized output files are not individually synced before their rename;
`sync_tree` still syncs every staged file and directory before promotion. The
staging temp name appends `.spatula-part` to the full file name (never replaces
the extension), so shared-stem siblings like `pakchunk1-WindowsClient.pak` and
`.ucas` can never alias the same temp path. Journal, state, and range-partial
durability syncs are unchanged. On Linux,
copying a whole reusable file or excluded regular file first attempts a Btrfs/
XFS `FICLONE` into a distinct create-new destination, preserves permissions,
and removes a failed clone destination before falling back to `fs::copy`.
Other platforms use `fs::copy`; managed files are never hardlinked.

On Linux, replacement clone hints are skipped when the volume holding the
managed root is backed by rotational storage. Detection reads
`queue/rotational` from sysfs, resolving the real block device through
`/proc/self/mountinfo` when the filesystem exposes an anonymous `st_dev` such
as Btrfs, following partition parents and `slaves/` for DM/LUKS/LVM/mdraid,
and checking all devices for Btrfs multi-device filesystems. Detection failures
fall back to the solid-state behavior, and non-Linux platforms are unchanged.
Repeatedly overwriting partial slices of a reflink-cloned replacement on a
mechanical disk fragments it into thousands of extents; on rotational storage,
unchanged chunks are therefore copied sequentially from the old file into a
newly materialized file while `FICLONE` still applies to whole unchanged files
and excluded paths. Linux also preallocates large sequentially materialized
files with best-effort `fallocate` (ignoring unsupported filesystems and failing
only on real space exhaustion) so the output can be allocated contiguously.
Local chunk reuse and all verification and rollback gates are unchanged.

On Linux and the macOS headless benchmark, a replacement can also start from a
copy-on-write clone. A schema 2/3 record must predict that at least 16 MiB and at
least half of the replacement file retain the same chunk ID, size, and offset.
The record is only a hint. In the optimistic attempt, inherited bytes are first
hashed by the uncached staging-tree gate, not while constructing the draft.
Other locally copied and downloaded chunks still receive their usual copy-time
or decoding checks. A verified reconstruction attempt still checks the clone
while materializing and uses its already-planned local or CDN source for a
mismatch. The staging space budget remains conservative, both generation gates
remain mandatory, and the installed file is never opened for writing.

## Install state

`<root>/.tft-launcher-state.json` (schema 3) records: product, channel, and
version-set pins (`pbe-global` or `live-<region>`), release identity (id, version), manifest digest,
RMAN version, locale/components selection, the pinned excluded-paths list, the
install `generation`, and the full selected file manifest (paths, chunk ids,
chunk sizes, flags, links-absent). Loading refuses symlinks and any validation failure.
Identity vs selection matching classifies `Outdated` vs `Damaged`.

Schema 2/3 chunk sizes allow reconcile to map an old content-addressed chunk id
to its source path, offset, and size, then content-verify it before selecting it
for reuse. Materialization opens and verifies the local chunk again while
copying, so mutation between planning and staging fails closed. For a schema 1
state, reconcile optionally fetches the installed release's public RMAN from
the exact pinned release URL and accepts its chunk boundaries only after the
normal signature, release-id, manifest-digest, and RMAN-version checks. If that
old metadata is unavailable or untrusted, the update still proceeds and limits
legacy reuse to chunks with the same id and position in the same path, tested
at the target file's boundaries. Every successful reconcile writes schema 3;
legacy schemas 1 and 2 are accepted only for PBE.

## Path safety

`validate_managed_paths` and `validate_relative_path` reject: absolute paths,
`..`/`.`, drive prefixes, NUL and control bytes, backslashes, `<>"|?*`, trailing
spaces/dots, Windows reserved names, case collisions, and file-vs-directory
prefix conflicts. They are a shared trust gate applied to RMAN file paths,
`TrustedTarget::validate`, and `InstallState::validate`. Symlinks are refused at
every write, inspect, cache, and extraction boundary.

## Open notes and hardening candidates

- **Cache-assisted final report**: the `HealthReport` returned by a completed
  reconcile is a Quick (cache-backed) read. Do not read it as proof of a fresh
  content verification; the Deep gates were the staged-tree and active-tree
  verifications.
- **`select_target` panic on dangling chunk ids**: see the gap noted above.
- **Signed old-to-new transition**: downgrade refusal is implemented; a retained
  *signed* transition artifact is not (still an open live-validation
  requirement).
- Keep network boundaries narrow (`ContentSource`, `SpaceProbe`,
  `PublicMetadataSource`) so offline tests can replace them; the Ureq-based
  implementations live in `src/services/http.rs`.
