# Project Structure

## Status

The modular-monolith structure and its deterministic offline vertical slices are
implemented. This remains an implementation guide, not a claim that rewriting
experimental behavior promoted its evidence to production readiness.

The trusted release discovery/updater, transactional reconcile, PKCE/callback
boundary, display-only account identity, browser-profile lifecycle, direct-client
settings, startup supervision, platform process ownership, operation
orchestration, and UI actions are covered by offline tests. Strict persisted
preferences or an explicit environment adapter produce one immutable runtime
configuration and one derived storage layout.
The release-track boundary isolates PBE and region-bound Live discovery, state,
cache, and installation paths. Account-subject-bound region probing enables Live
management and launch with region-specific client settings.
The managed Linux runtime core also has offline coverage for bounded download,
digest verification, safe staged extraction, strict state, and managed Wine path
validation, and a live `run` has reached `phase Client ready` and handed off to
a running TFT client (observed; see `docs/linux-wine-launch-findings.md`).
Updater services remain available when launch-only runtime capabilities are
missing. The dedicated embedded Riot browser host runs in a
separate event-loop process and preserves the validated callback interception.
Hidden-profile callback/window behavior has bounded live observations; separately,
one managed run observed the client reach Authorized and Home. Repeatable
ordinary login/MFA remains an explicit live acceptance gate. Windows execution,
clean-machine
prerequisites, a retained signed old-to-new release transition, and exhaustive
full-size crash injection also remain live validation requirements.

The project should remain one Cargo package with a library target and a small
desktop binary. The launcher boundaries are clear enough to separate into Rust
modules, but not yet stable enough to justify a workspace or independent
crates. A modular monolith keeps changes cheap while trust, cancellation,
platform, and UI contracts are established.

## Design Goals

- Keep the UI framework and presentation state outside launcher operations.
- Run filesystem, network, authentication, and process work away from the UI
  thread.
- Represent each user operation as an explicit, cancellable state machine.
- Preserve the updater's fail-closed trust and transactional promotion model.
- Keep Windows and Linux differences behind explicit implementations rather
  than scattered platform conditionals.
- Keep one-use authorization material out of UI state, persisted state,
  logs, support output, and general-purpose errors.
- Make the default test suite deterministic and independent of Riot services,
  installed clients, Wine prefixes, accounts, and browsers.
- Split modules when responsibilities differ; split crates only after their
  contracts are proven.

## Current Layout

```text
spatula/
|-- Cargo.toml
|-- docs/
|   |-- STRUCTURE.md
|   |-- LAUNCHER_BEHAVIOR_PLAN.md
|   |-- updater-internals.md
|   |-- linux-wine-launch-findings.md
|   `-- webview-auth-findings.md
|-- src/
|   |-- main.rs
|   |-- lib.rs
|   |-- channel.rs
|   |-- app/
|   |   |-- mod.rs
|   |   |-- model.rs
|   |   `-- components.rs
|   |-- operation/
|   |   |-- mod.rs
|   |   |-- model.rs
|   |   `-- run.rs
|   |-- updater/
|   |   |-- mod.rs
|   |   |-- model.rs
|   |   |-- parsing.rs
|   |   |-- paths.rs
|   |   |-- state.rs
|   |   |-- health.rs
|   |   |-- transaction.rs
|   |   `-- verification_cache.rs
|   |-- auth/
|   |   |-- mod.rs
|   |   |-- broker.rs
|   |   |-- callback.rs
|   |   |-- identity.rs
|   |   |-- profile.rs
|   |   |-- request.rs
|   |   `-- secret.rs
|   |-- client/
|   |   |-- mod.rs
|   |   |-- settings.rs
|   |   `-- supervisor.rs
|   |-- platform/
|   |   |-- mod.rs
|   |   |-- browser.rs
|   |   |-- windows.rs
|   |   `-- linux.rs
|   |-- runtime.rs
|   |-- config.rs
|   |-- error.rs
|   `-- services.rs
`-- tests/
    |-- operation.rs
    |-- auth.rs
    |-- configuration.rs
    |-- service_composition.rs
    |-- updater_parsing.rs
    |-- updater_safety.rs
    |-- updater_transaction.rs
    |-- client_supervision.rs
    `-- live_clean_install_benchmark.rs
```

Files are introduced only when their responsibility is implemented. RMAN, RBUN,
and discovery share `updater/parsing.rs` while their coupled trust checks remain
small enough that splitting would obscure the authenticated-data flow.

## Module Responsibilities

### `main.rs` and `lib.rs`

`main.rs` starts the eframe/egui application and handles the explicit CLI and
embedded-browser modes. Desktop bootstrap, configuration loading, and runtime
activation are bounded application concerns. `main.rs` contains no launcher
policy and never replaces a configuration failure with an empty service.

`lib.rs` exposes the application and non-UI modules to the binary and integration
tests. It is the package root, not a second orchestration layer.

### `app`

`app` contains egui components, bootstrap state, and view state. It translates
user actions into operation requests and renders immutable operation snapshots
received from the launcher service. Blocking preference I/O, native folder
selection, storage validation, and runtime preparation run on worker threads.

It owns:

- Current navigation, dialogs, selections, and other presentation state.
- Loading, onboarding, invalid-configuration, and ready runtime states.
- Generation-isolated operation snapshot bridges during storage replacement.
- Rendering installation status, progress, recoverable actions, and errors.
- Starting an operation and requesting cancellation.

It does not own:

- Install health or transaction state.
- Network, filesystem, browser, or process handles.
- Authorization codes, PKCE verifiers, launch settings, or tokens.
- Retry, rollback, or process-cleanup policy.

`app/model.rs` is deliberately a view model, not the canonical launcher model.
Components should not infer domain state from progress text.

### `operation`

`operation` is the application boundary between the UI and launcher behavior.
It accepts high-level requests such as `Inspect`, `Run`, `Ensure`, `Verify`,
`Repair`, `Update`, and `Launch`, permits only one conflicting operation for an install,
and publishes structured progress snapshots.

`Repair` and `Update` are user intents over the updater's single reconciliation
engine. They must not become separate implementations with drifting safety
rules.

The default `Run` flow is:

```text
resolve trusted target
  -> classify and reconcile the managed installation
  -> verify the active generation
  -> acquire fresh browser authorization
  -> preflight and start TFTClient
  -> detect the operation-owned shipping process
  -> hand process responsibility to TFTClient
```

The operation layer owns sequencing, operation-wide cancellation, retry policy,
and conversion of subsystem events into user-facing snapshots. It does not
implement RMAN parsing, OAuth callback validation, or process discovery.

`operation/model.rs` defines typed requests, phases, progress, outcomes,
and cancellation state. Human-readable messages supplement these types; they
must not be the protocol between the UI and launcher.

### `updater`

`updater` owns the trusted target and managed-install lifecycle:

- Public policy and release discovery.
- RMAN signature verification before decompression and bounded RMAN parsing.
- Launcher-owned SQLite verification state keyed by manifest and install generation.
- Routine health checks reuse entries only when the platform file identity, size, and
  high-resolution change timestamps still match. Cache misses are content-verified and
  refreshed transactionally; cache failure falls back to content verification.
- Explicit verification, staged generations, promoted generations, and transaction
  recovery always verify managed content and ignore cached results.
- File selection and strict rejection of unsupported selectors or links.
- RBUN validation, transfer, and chunk reconstruction. Downloaded bundle blobs
  are a transient work set: kept only during a reconcile, purged at the start of
  the next mutating reconcile, and cleared after a successful commit.
- Managed path validation and foreign-root refusal.
- Strict launcher-owned install state.
- Chunk-level health classification and deterministic planning.
- Disk and filesystem preflight.
- Install locking, staging, journal recovery, promotion, validation, rollback,
  commit, and cleanup.

Its public surface is narrow: inspect/verify, plan, and reconcile. The
transaction implementation remains internal so callers cannot skip stage
verification or promote content directly.

Updater state and transaction journals stay in this module rather than the
general configuration module. Their schemas and durability rules are updater
invariants. The active client tree is never patched in place, and the last
known-good generation remains available until commit.

The implementation should keep trust stages visible:

```text
pinned signing key
  -> authenticated RMAN bytes
  -> manifest bundle and chunk metadata
  -> validated RBUN structure
  -> verified chunk content
  -> selected file layout
  -> verified staged generation
  -> verified active generation
```

### `runtime`

`runtime.rs` owns the launcher-managed Linux Wine artifact boundary. It resolves
the approved `teamfight-tactics-nix` GitHub latest-release endpoint used by the
historical launcher into exactly one archive and checksum asset, streams the
archive through a bounded HTTP source, verifies the expected size and SHA-256
digest, extracts only regular files and directories into a temporary sibling,
validates `bin/wine` and `bin/wineserver`, and records strict
`.runtime-state.json` only after promotion.
Runtime archive traversal paths, external links, special files, duplicate
entries, and oversized extractions are rejected. Relative links that resolve
inside the staged archive are preserved and revalidated before activation.
Initial runtime installation and prefix provisioning (including the byte-verified
DXVK/VKD3D payload install) are implemented and live-observed. `UpdateAvailable`
and invalid installed runtimes are currently refused; safe replacement,
prefix migration/recreation, repair, rollback, and runtime generations remain
unimplemented.

### `auth`

`auth` owns one bounded OAuth authorization-code attempt with S256 PKCE. It
generates state and a verifier, opens a dedicated embedded login surface,
validates the intercepted callback, and returns ephemeral authorization
material directly to the caller.

`auth/secret.rs` defines purpose-specific secret wrappers that cannot be
serialized and do not reveal their contents through `Debug` or `Display`.
Authorization code and verifier values must never enter app snapshots,
configuration, logs, support output, updater state, or generic error context.
They are
consumed when client launch settings are constructed and dropped immediately
after startup no longer needs them.

The module also owns a separate display-identity request and
`AccountIdentityStore`. It reads account id (`sub`), game name, and tagline from
the dedicated auth flow and may persist exactly those fields to
`<data-root>/account.json` for display across startup. Callback target, state,
issuer, audience, nonce, and required claims are checked, but the current code
does not cryptographically verify the ID-token signature. This record is
presentation metadata, not a credential or proof of account ownership. It is
current-user-only, deleted with Clear sign-in data, and excluded from
diagnostics, support output, logs, backup, and migration.

The module does not collect a password, maintain access/refresh tokens, or define
a launcher-managed token session. The browser engine owns a dedicated persistent
profile so Riot's login cookies and browser storage can provide reuse across
launcher runs. Launcher code may choose the profile location and delete the
whole profile, and it reads one decision input from the profile: whether a Riot
session cookie (`ssid`) is present, used to decide whether the login window
needs to appear. It does not persist, export, copy, serialize, or selectively
edit cookie contents. `auth/profile.rs` owns profile isolation, exclusive use,
and the clear-sign-in-data lifecycle.

The profile is credential-bearing state. It must be separate from configuration,
updater state, diagnostics, and support archives; restricted to the current OS
user; and excluded from backup and migration features. Clearing sign-in data
first closes the login surface and releases browser-engine processes, then
deletes the entire profile and `account.json`. Codes and PKCE verifiers remain
memory-only even when the browser profile persists.

Spatula intentionally uses an embedded user-agent to avoid the reproduced
system-browser flow's privileged port-80 listener. This is an explicit deviation
from OAuth 2.0 for Native Apps (RFC 8252, BCP 212), which rejects embedded
user-agents because the host can inspect credentials, cookies, and page content.
The product accepts that interoperability trade-off but minimizes its reach:
the login surface is isolated from general app state, has no debugging or
extension interfaces, permits navigation only for the authorization flow, and
consults the profile only for the session-cookie presence check that drives
window visibility.

The broker subprocess starts its login window hidden. A present `ssid` cookie
means a usable session, so the authorize navigation redirects straight to the
callback and the window never appears; an absent cookie reveals the window
immediately for interactive login; and a present-but-stale cookie is caught when
the rendered login form finishes loading, which also reveals the window. The
reveal decision is event-driven (callback interception or page-load completion),
never timer-based.

An offline Wry probe confirmed that a navigation policy handler can observe and
reject a synthetic callback before a loopback connection, and that the
hidden-window auto-login and page-load-driven reveal behave as designed (the
`research/webview-redirect-probe` `--hidden-auto` and `--hidden-login` modes).
The production flow applies that policy to the exact `http://localhost/redirect`
URI and retains the same state, issuer, error, and code validation as the
reproduced callback server. This probe establishes only callback/window
mechanics. Separately, the observed managed run reached the client's Authorized
and Home signals, showing launch authorization was accepted in that run.
Repeatability and complete ordinary login/MFA behavior remain live validation
requirements.

### `client`

`client` owns direct TFT startup after a verified installation and fresh
authorization are available. It builds minimal track-specific RiotGamesApi settings,
performs launch preflight, starts the managed bootstrap, and supervises startup.
The settings builder keeps its public default byte contract platform-neutral.
An internal launch policy adds RiotGamesApi's built-in `ActiveBypass` keypair
settings only for Linux/Wine; native Windows omits the object and keeps client
defaults. The Linux adapter also owns a loopback, fixed-upstream Client Config
proxy subprocess. It mutates only the four validated player-policy Booleans in
a TFT player response matching the selected PBE or Live channel, resets
launcher-owned RiotGamesApi persistence before launch, and
holds a cross-process launch lease while it stays alive through client handoff
until the managed Wine prefix exits; the older public Vanguard and installer
rewrites are deliberately absent.

Success is the operation-owned shipping-process handoff:

```text
shipping process observed
  -> transfer process responsibility immediately
```

This boundary does not claim that authorization, the frontend, or a game is
ready, and supervision does not read client logs. Before shipping appears,
timeout, cancellation, startup failure, or bootstrap failure terminates only the
process tree started by the operation. Once shipping is running, handoff wins
before later cancellation or timeout cleanup and leaves TFTClient under user
control.

Launch settings and command arguments are secret-bearing data. They should use
the same non-printing treatment as authorization material and must not appear in
diagnostics or errors.

### `platform`

`platform` contains concrete operating-system integrations used by the domain
modules. Differences belong here when they involve process creation and
enumeration, prerequisite checks, isolated login-surface hosting, path
locations, filesystem behavior, or Wine configuration.

The Windows implementation runs the managed client natively and reports
DirectX/Vanguard prerequisites without changing or bypassing them. The Linux
implementation owns Wine prefix/environment construction and must use the Wine
build configured for that prefix.

Platform-neutral policy stays in `updater`, `auth`, and `client`. Platform files
must not duplicate release trust, transaction, callback-validation, or readiness
policy. Prefer one platform selection point in `platform/mod.rs` over `cfg`
branches spread through the codebase.

The login surface must not force the main application away from eframe/egui.
Windows can host WebView2 through Wry. Linux needs a separately managed
WebKitGTK surface because the auth flow runs in its own re-executed subprocess
with an independent winit event loop; Wry cannot attach a child to the main
window on Linux/Wayland. The subprocess GTK lifecycle and event-loop
integration remain platform-owned.

Traits should be introduced only around nondeterministic or external boundaries
that tests need to replace, such as HTTP, browser opening, callback listening,
time, free-space queries, and process supervision. Define each interface near
the module that consumes it; avoid a generic abstraction layer that merely
renames `std` APIs.

### `config` and `error`

`config.rs` owns schema-versioned, non-sensitive user preferences and the derived
storage layout, including the path of `account.json`, managed root, cache root,
locale, and explicit Wine configuration. It does not own account record contents,
updater generation state, credentials, or the embedded-login profile.

There is currently no diagnostics module or generated support archive. Runtime
observability consists of typed operation snapshots, typed errors, and launcher
logs. Errors discard sensitive context at subsystem boundaries; launcher logs
must not include account fields, callback URLs, profile contents, private client
state, process arguments, or authorization material.

`error.rs` defines actionable error categories shared at the operation boundary.
Subsystems can keep more specific internal errors, but conversion must preserve
safe recovery guidance and discard sensitive context. Errors should distinguish
retryable network failure, cancellation, untrusted release, foreign install,
unsafe path, insufficient space, unresolved transaction, authentication
failure, missing prerequisite, process conflict, and startup failure.

## Dependency Direction

The intended dependency flow is:

```text
main
  -> app
  -> concrete platform wiring

app
  -> operation

operation
  -> updater
  -> auth
  -> client
  -> config

updater, auth, client
  -> narrow external-service interfaces

platform
  -> implementations of those interfaces
```

No updater, authentication, client, platform, or configuration module may depend
on the UI framework. `updater`, `auth`, and `client` must not call one
another directly; `operation` composes them. This keeps standalone verification,
repair, and launch refusal testable without constructing a UI.

## State And Concurrency

There should be one operation task per launcher instance and one cross-process
install lock per managed root. The UI sends commands and receives immutable
snapshots; it does not share mutable domain objects with the worker.

```text
UI event
  -> operation request channel
  -> background operation task
  -> typed subsystem events
  -> sanitized operation snapshot
  -> UI render
```

Cancellation is cooperative and explicit. The operation layer creates a token
and passes it through updater, authentication, and startup work. Each subsystem
must check cancellation at bounded network retry, download, extraction,
verification, callback-wait, and readiness-wait boundaries. Transaction code
must convert cancellation into a safe journaled stop or rollback; cancellation
must never interrupt an invariant-preserving critical section halfway.

Progress should describe completed durable work, total work when known, and the
current typed phase. Avoid fake percentages for target resolution, browser
interaction, promotion, or readiness waits.

## Testing Structure

Unit tests remain next to pure parsers, validators, and state machines.
Integration tests under `tests/` exercise boundaries through public APIs:

- `operation.rs`: sequencing, refusal paths, one retry with fresh
  authorization, and cancellation propagation.
- `auth.rs`: PKCE shape, launch and identity callback validation, display-identity
  extraction, timeout, profile lifecycle, and secret non-disclosure.
- `configuration.rs`: strict preferences, environment-adapter fail-closed
  behavior, and derived storage layout.
- `service_composition.rs`: the operation service wiring, embedded-browser
  re-execution, and sign-in-data lifecycle.
- `updater_parsing.rs`: signed fixtures, malformed RMAN/RBUN bounds, and unknown
  feature rejection.
- `updater_safety.rs`: path attacks, foreign roots, downgrade refusal, cache
  corruption, and disk preflight.
- `updater_transaction.rs`: deterministic fault injection at every journal
  phase, recovery, commit, and rollback.
- `client_supervision.rs`: process ownership, shipping handoff, bootstrap grace,
  and timeout/cancellation cleanup before handoff.
- `live_clean_install_benchmark.rs`: explicit opt-in Linux clean-install timing,
  deep verification, canonical inventory comparison, and transient cleanup.

Tests use temporary synthetic install trees, retained sanitized signed fixtures,
fake HTTP/browser/process boundaries, and a controllable clock. Normal
`cargo test` runs offline and never accesses installed Riot trees, Wine prefixes,
accounts, browsers, or live services. Live checks are separate, explicit,
interactive, bounded, and preserve the evidence labels `hypothesis`, `observed`,
`reproduced`, and `automated`.

## Growth Rules

Preserve the current modular-monolith boundaries and add behavior as complete
vertical slices rather than translating the Python experiment file-for-file.

Keep the package as one crate until a module has all of the following:

- A small stable public API used by more than one real consumer.
- Independent tests and fixtures that do not require crate-internal access.
- A dependency set or release cadence meaningfully different from the app.
- A demonstrated benefit from compile-time dependency enforcement.

The updater is the most likely future extraction candidate, but only after its
manifest model, I/O interfaces, event/cancellation contract, and cross-platform
filesystem semantics stabilize. Do not create separate crates for UI,
authentication, platform implementations, RMAN, or RBUN merely to
mirror conceptual layers.

## Explicit Non-Goals

This structure does not add or reserve modules for party, lobby, queue,
matchmaking, ready-check, game allocation, social, store, inventory, gameplay,
or post-frontend automation. It does not provide RCS or LeagueClient emulation,
binary patching, TLS weakening, or a place to persist account credentials. The
narrowly scoped display-only
`account.json` record is not a credential store and must not grow beyond account
id, game name, and tagline. The validated four-key Linux player-policy override
is not a general boundary for Vanguard impersonation or unrelated anti-cheat
response rewriting.
