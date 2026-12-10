# Spatula Context

This file is the domain reference for anyone (human or agent) working in this
repository. `AGENTS.md` is the operational manual - commands, test
environment, and safety rules. `CONTEXT.md` is the vocabulary and the "why":
what the pieces are called, what they mean, and which invariants a change must
not break. Read this file first, then use `AGENTS.md` for commands, environment,
and operational safety rules.

The authoritative screen/design reference is the Doop canvas `Spatula`
(`pxD9AG-fZH`); state and interaction contracts live in `docs/behavior.md`;
updater mechanics are in `docs/updater-internals.md`; Linux Wine runtime and
launch boundaries are in `docs/runtime-and-launch.md`.

## Product in one paragraph

Spatula is a Rust desktop launcher (Rune, cross-platform Windows+Linux,
Linux-first) for the standalone Teamfight Tactics client. It owns
everything up to TFTClient's shipping process: a launcher-managed installation chosen
from a pinned root, install/update/verify/repair of a trusted release, embedded
browser login, and supervised launch of the client. PBE and region-bound Live
use the same direct launch boundary, with Live settings pinned to the freshly
confirmed account region. Once the owned shipping process is running,
TFTClient owns all later behavior. It deliberately does not emulate Riot Client
Services or LeagueClient, and does not touch parties, matchmaking, social
features, or gameplay.

## Managed data layout

Mutable launcher-owned state derives from one per-instance data root
(`SPATULA_DATA_ROOT` / preferences). The managed installations can optionally
come from a separate shared parent via `SPATULA_INSTALL_ROOT`:

```text
installs/{pbe,live}        managed installs (optionally shared read-mostly)
cache/                     PBE transient bundle work set
cache/live                 Live transient bundle work set
verification.sqlite3       PBE updater verification cache
verification-live.sqlite3  Live updater verification cache
account.json               display-only account id + game name/tagline
client/{persistence,integration,sessions}  client-owned runtime data
auth-profile              the embedded-login browser profile (session-cookie presence decides login-window visibility)
wine/{runtime,prefix,.runtime-state.json}  managed Wine runtime + prefix (Linux)
```

## Glossary

Terms are ordered to read as a story. Terms marked *see also* are defined in
this glossary.

- **Data root** - the single absolute directory all launcher-owned state lives
  under. Changing it swaps the mutable runtime without moving anything. An
  environment-configured `SPATULA_INSTALL_ROOT` may place the large managed
  installations in a shared parent; client state, authentication, Wine prefix,
  leases, and verification caches remain per data root.
- **Trusted target** - the validated result of selecting files out of an
  authenticated manifest for one release track and locale/component set. The
  updater's source of truth for "what should be on disk".
- **Release track** - closed PBE or region-bound Live publishing identity. PBE
  uses `pbe-global`; Live uses `live-<region>`. Track identity is pinned in
  install state and transaction journals so another region is foreign state,
  never an update source.
- **RMAN** - the *Riot Manifest*. A zstd-compressed, RSA-SHA256-signed blob
  describing bundles, chunks, flags, and files. It is authenticated before it
  is decompressed.
- **RBUN** - the *Riot Bundle*. A container file of concatenated compressed
  chunks with a per-chunk metadata table and an `RBUN` footer. Validated
  byte-for-byte, then chunks are decoded out of it.
- **Chunk** - the unit of content. A chunk id *is* the first 8 bytes (LE) of
  the BLAKE3 hash of its decompressed bytes, so chunks are content-addressed.
  Verification compares the digest prefix to the id.
- **Manifest id / release id** - `manifest_id` is the 16-hex id of the RMAN
  manifest; the release must publish the same id. Identity pins in the install
  state.
- **Generation** - one immutable snapshot of the managed install. A new
  generation is staged, verified, and promoted only when the previous one is
  known good; the last good generation is retained until commit.
- **Excluded paths** - `Engine/Saved`, `TFT/.sentry-native`, `TFT/Saved`.
  User/runtime data inside the install that the updater copies between
  generations instead of replacing. The list is pinned: a manifest or state
  with a different list is untrusted.
- **Install state** - `<root>/.tft-launcher-state.json`, the launcher-owned
  record of what generation is installed, for which manifest, selection, and
  file set. Its presence distinguishes an owned install from a foreign one.
- **Verification cache** - `verification.sqlite3` at the data root, keyed by
  (generation, manifest sha, path). Quick checks reuse an entry only when the
  platform file stamp still matches. Explicit verification and staging always
  read content; post-promotion validation never trusts the persisted cache.
- **Bundle work set** - the RBUN blobs and byte-range partials under `cache/`,
  kept only while a reconcile is in flight (so retries resume) and cleared
  after a successful commit. Stale bundles are purged at the start of the next
  mutating reconcile.
- **Reconcile** - the single updater engine behind `Ensure`, `Repair`, and
  `Update`: plan additions/replacements/removals, preflight disk, download
  bundles, stage, verify, promote, verify again, commit.
- **Journal / transaction** - the on-disk record of the reconcile's phase
  (`Prepare` -> `Backup` -> `Promote` -> `Validate` -> `Commit` -> `Cleanup`).
  A crash leaves a journal that recovery re-reads to finish or roll back. A
  journal's presence also classifies an install as `Interrupted`, unless its
  pinned track or active state belongs to another region, which is `Foreign`.
- **Verify before promote / verify before commit** - the staged generation is
  fully content-verified before it replaces the root. Before commit, the active
  tree and install state are checked against the same target. Only an unchanged
  file matching the current transaction's in-memory staging stamp can avoid
  another hash. Recovery without that evidence uses Deep verification.
- **Downgrade refusal** - a target with a comparable, older release version
  than the installed generation is refused as untrusted.
- **One-use authorization code / PKCE verifier** - the Riot OAuth
  authorization-code flow's secrets. Both are memory-only, never persisted,
  consumed into launch settings, and dropped. Launch settings (which contain
  the derived authorization key) are never logged.
- **Authorization key** - `rso_auth.authorization-key`, the value the client
  consumes at startup. Derived from the one-use code; redacted everywhere.
- **Linux Client Config proxy** - a launcher-owned loopback route pinned to
  Riot's HTTPS Client Config origin. It forwards headers without logging them
  and changes only four validated player-policy Booleans to `false` in a TFT
  player response matching the selected PBE or Live channel, so the standalone
  client does not raise `VAN-83` under Wine. Public Client Config responses are
  untouched, and RiotGamesApi persistence is reset before each Linux launch so
  stale cached player policy cannot bypass the route. A
  cross-process launch lease stays with the proxy until the session scope
  empties, preventing concurrent launchers from resetting shared client state.
- **Session scope** - on Linux the client runs inside a transient systemd user
  scope (`spatula-tft-<prefix hash>.scope`). Its cgroup holds every Wine
  process of the session, including ones that leave the bootstrap's process
  group, and is the source of truth for "the game session is over", Stop, and
  launch conflicts. A systemd user session is required; there is no fallback.
- **Account presentation record** - `<data-root>/account.json`, containing only
  the Riot account id (`sub`), game name, and tagline read through the dedicated
  auth flow. It is persisted solely for account display/reuse across launcher
  startup, restricted to the current OS user, deleted with Clear sign-in data,
  and excluded from diagnostics, support output, logs, backup, and migration.
  Its claims are checked for expected issuer, audience, nonce, and required
  fields, but the current implementation does not cryptographically verify the
  ID-token signature. It is presentation metadata, not a credential or proof of
  account ownership.
- **Opaque browser profile** - the persistent, dedicated profile the embedded
  login browser uses so Riot cookies can offer login reuse. It is
  credential-bearing: launcher code deletes the whole profile
  (`clear-sign-in-data`) and reads only the presence of the Riot session cookie
  (`ssid`) to decide whether the login window must appear. Cookie contents are
  never inspected, exported, copied, or migrated.
- **Auto-login window suppression** - the login window starts hidden. A profile
  holding a usable `ssid` session redirects the authorize navigation straight to
  the callback and completes with no window; an absent session reveals the
  window immediately, and a stale session reveals it when Riot renders a login
  form (page-load completion). The reveal is event-driven, never timer-based.
- **Bootstrap / shipping client** - the standalone client is split:
  `TFTClient.exe` is a handoff *stub* that spawns
  `TFTClient-Win64-Shipping.exe` (the real client, hosting the CEF frontend)
  and exits. Supervision hands off as soon as the operation-owned shipping
  process is running. A bootstrap that exits without producing one gets a 30 s
  grace period before failure.
- **Shipping handoff** - the process-responsibility boundary for a successful
  launch. Detecting the operation-owned `TFTClient-Win64-Shipping.exe` transfers
  responsibility immediately, before any later timeout or cancellation can
  terminate it. It is not evidence that authorization succeeded, the frontend
  is ready, or a game is ready; supervision does not read client logs to decide
  handoff. Process creation alone is insufficient unless it is the owned
  shipping process.
- **Trust stages** - the dependency chain every install must walk: pinned key
  -> authenticated RMAN -> manifest metadata -> validated RBUN -> verified
  chunks -> selected layout -> verified staged generation -> verified active
  generation. See `docs/updater-internals.md`.
- **steam-run / stub-ld** - on NixOS, Wine must run inside the `steam-run`
  FHS sandbox. `steam-run` is a symlink into the Nix store, so presence checks
  must follow symlinks (`Path::is_file`, not `symlink_metadata`). Without it,
  Wine runs through the `stub-ld` loader and aborts. Each invocation gets a
  private `/tmp` (it shares the host PID namespace), so `wineserver` commands
  must run in the same invocation as the Wine process they target.
- **DXVK/VKD3D payload** - the graphics DLLs shipped inside the managed Wine
  runtime (`share/dxvk` x64/x32 and `share/vkd3d-proton` x64). Prefix
  provisioning installs them byte-verified into `system32`/`syswow64` and
  repairs length-mismatched copies in place.
- **`SPATULA_WINE_STDERR`** - development-only env var that redirects Wine
  stderr to a named file instead of `/dev/null`; the validated-recipe default
  discards it.

## Updater pipeline at a glance

Discovery (client config -> exactly-one release -> authenticated RMAN) ->
selection (locale + components -> trusted target) -> plan (classify every file)
-> preflight (space, volume) -> reconcile (download bundles, stage, verify,
promote, verify, commit). Every network step is URL- and size-pinned and
redirect-free for metadata; every path is validated; every boundary is an
explicit trait so offline tests can replace it. Full mechanics:
`docs/updater-internals.md`.

## Command surface

`--cli <ensure|verify|repair|update|run|launch|clear-sign-in-data>` is the
headless entry point. `ensure` (alias `install`) reconciles to current,
`verify` checks, `repair`/`update` change state, `run` reconciles then
authorizes and launches, `launch` requires an already-current install,
`clear-sign-in-data` deletes the login profile and account presentation record.
`run` and `launch` retry once
on authorization rejection.

## Module boundaries

Spatula is a single Cargo crate (modular monolith). Dependency direction is
one-way: `main` wires `app` and `platform`; `app` calls `operation` and never
owns domain/IO/secret state; `operation` composes `updater`, `auth`, `client`,
`runtime`, and `config`, which never call each other or depend on `app`/Rune.

## Invariants a change must preserve

- Fail closed on untrusted, ambiguous, or foreign state; never invent a "good"
  outcome from a missing service.
- Verify before promote; retain the last known-good generation until commit.
- One-use authorization material and launch settings never reach logs,
  persistence, diagnostics, or errors.
- The account presentation exception is limited to account id, game name, and
  tagline in `account.json`; no access/refresh token, password, cookie, auth
  code, or PKCE verifier may enter it.
- The browser profile stays isolated and user-scoped; whole-profile deletion is
  the only launcher mutation. Outside the browser engine, only the
  session-cookie presence check for login-window visibility reads from it.
- The active client tree is never patched in place.
- Long-running work never blocks the UI; operations are explicit, cancellable,
  bounded state machines.
- Never log Wine command arguments (they can carry the authorization key).
