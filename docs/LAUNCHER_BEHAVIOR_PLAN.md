# Launcher Behavior Implementation Plan

## Status

Proposed implementation plan for turning the current launcher-home scaffold into
the persisted first-run, configuration, installation-status, and settings flow
represented in the hosted Penpot file `Spatula` (file ID
`6f06cb60-262a-804c-8008-6b0ab3f27209`). Penpot is authoritative for screen and
design-system presentation; this document is authoritative for behavior and state
ownership.

The existing trusted updater, authorization broker, client startup supervisor,
and operation sequencing remain the implementation foundation. This plan adds an
application bootstrap boundary around them; it does not replace their safety or
trust models.

## Goals

- Show onboarding when no valid launcher preferences exist.
- Let the user choose one launcher-managed storage root.
- Derive install, cache, client-data, and Linux runtime locations from that root.
- Persist non-sensitive preferences and load them on the next run.
- Construct launcher operations from the resolved preferences instead of
  requiring unrelated environment variables.
- Show installation health, installed version, current-version status, progress,
  and actionable failures from typed state.
- Make the Settings storage control functional without silently migrating data.
- Keep installation state, verification cache, browser profile, configuration,
  and diagnostics in their correct security and durability domains.
- Preserve UI responsiveness by keeping filesystem, network, runtime, browser,
  and process work off the egui thread.

## Non-Goals

- Supporting the live channel before it has separate trusted discovery,
  installation, coexistence, and launch evidence.
- Migrating an existing installation, cache, Wine prefix, or browser profile when
  the storage root changes.
- Persisting Riot passwords, tokens, authorization codes, PKCE verifiers, account
  identifiers, or a launcher-readable login session. The browser engine already
  persists its own opaque profile; Spatula manages that container's lifecycle but
  never interprets or serializes its contents.
- Treating browser-profile existence as proof that an account is connected.
- Reading or fabricating Riot Client Services state.
- Combining user preferences with updater ownership state or the SQLite
  verification cache.
- Blocking first-run configuration on a download, installation, login, or launch.

## Current Gaps

The current UI always opens the launcher home. `main.rs` constructs an
`OperationService` from environment variables before creating `App`; construction
failure is replaced with an empty default service. The UI therefore cannot choose
configuration before services capture their paths, and the original startup
failure is not presented accurately.

The current configuration sources are independent environment values for the
managed installation, bundle cache, client data, browser profile, evidence log,
Wine binary, and Wine prefix. `SPATULA_DATA_ROOT` is not the parent of the game
installation, cache, or Wine runtime despite the Settings copy implying that it
is. Settings rereads that variable instead of displaying the configuration used
by the operation service, and its Change button is intentionally non-interactive.

`LauncherPreferences` is strict and versioned but currently contains only a
locale and is neither loaded nor saved. Updater target selection uses the public
policy default locale while client launch separately hard-codes `en_US`.

The home UI also contains placeholder state:

- PBE is labeled Installed unconditionally.
- Installed version displays a health label rather than a release version.
- Idle operation state is interpreted as Not configured.
- Account status is hard-coded.

Linux launch currently requires an externally supplied Wine build and an existing
matching prefix. That is incompatible with the product claim that the launcher
manages its Linux runtime under the selected storage root.

## State Ownership

The implementation must preserve these separate state classes:

| State | Location | Authority and handling |
| --- | --- | --- |
| User preferences | OS configuration directory | Strict, versioned, non-sensitive bootstrap configuration |
| Install state | `<root>/installs/pbe/.tft-launcher-state.json` | Authoritative launcher ownership and generation metadata; travels with staged and promoted generations |
| Verification cache | `<root>/verification.sqlite3` | Disposable optimization keyed by manifest and generation; corruption falls back to content verification |
| Bundle work set | `<root>/cache/` | Transient download blobs and partials kept only during a reconcile; cleared after a successful commit, purged at the start of the next mutating reconcile |
| Transaction journal | Sibling of the managed install | Strict transient recovery state owned by the updater |
| Login profile | `<root>/auth-profile/` | Browser-owned cookies and storage; whole-profile deletion is the only mutation, and a session-cookie presence check decides login-window visibility |
| Client-generated state | `<root>/client/` | Opaque private client state with current-user-only access where supported; excluded from diagnostics, backup, and migration |
| Wine prefix | `<root>/wine/prefix/` | Opaque sensitive generated runtime/client state with current-user-only access where supported; never inspected, backed up, migrated, or included in diagnostics |
| Launch-readiness evidence | Platform-derived client location | Read only through the bounded readiness adapter; never copied into diagnostics |
| Authorization material | Memory only | One-use code and PKCE verifier; never serialized or logged |
| Operation/UI state | Memory only | Typed snapshots, onboarding draft, dialog state, and cancellation |

Preferences contain only the selected root, never paths inside the login profile,
account status, cookies, or content copied from the profile. Storage summaries,
diagnostics, backup, and migration must skip the profile directory.

## Product Decisions

### Onboarding completion

The preferences file is written only when the user completes onboarding. A
missing file therefore means onboarding is required; an additional persisted
`onboarding_complete` flag is unnecessary. The selected root remains an in-memory
draft until completion.

### Optional sign-in

Onboarding can warm the dedicated browser profile or defer sign-in until Play.
The warm-up uses the normal authorization flow, immediately discards and zeroizes
the unused one-use launch material, and describes only browser sign-in reuse. It
does not establish a durable launcher session, so the production UI must not copy
or fabricate a `signedIn` boolean or account name.

### Browser-managed sign-in persistence

The current Wry host already persists the cookies and browser storage needed for
login reuse by constructing `WebContext::new(Some(profile_path))`. Spatula should
keep using that browser-owned persistence instead of creating its own cookie,
credential, or token format.

For the first product implementation, derive the profile as
`<data-root>/auth-profile`. Keep the existing `OpaqueBrowserProfile` boundary:

- create the directory with current-user-only access where supported;
- pass its path only to the browser host;
- retain it unchanged between authorization attempts;
- read only the presence of the Riot session cookie (`ssid`) to decide whether
  the login window must appear; never serialize, log, summarize, back up, or
  migrate its contents;
- keep the existing in-process active-session guard; and
- delete the whole directory only through Clear sign-in data after the browser
  child has closed, after refusing a profile root that is a symlink or is not a
  directory and without following a link in place of that root.

The login window starts hidden. A profile holding a usable `ssid` session lets
the authorize navigation redirect straight to the callback, so the flow
completes with no window; an absent session reveals the window immediately; a
present-but-stale session reveals it when the rendered login form finishes
loading. The reveal is event-driven (callback interception or page-load
completion), never timer-based.

This is sufficient for the supported single-launcher-instance workflow. A second
GUI/CLI process could still race profile use or deletion, and a crash could leave
an orphan browser process. Cross-process leasing, parent-death containment,
tombstone deletion, and ancestor/junction/reparse-point hardening beyond the
profile-root check are follow-up work if multi-instance support or observed
failures justify them. Until then, concurrent launcher instances are unsupported
and the UI should report a normal busy/process-conflict failure when the current
instance owns the browser.

Changing the selected storage root does not copy the old profile: the new root
starts with a new profile and the old root remains untouched. Environment mode
also derives the profile from its configured data root; it does not accept a
second independent profile location.

### Storage changes

Changing storage selects another independent root. It does not move or delete
the old installation, cache, client state, Wine prefix, or login profile. The
destination is classified with the same absent/current/foreign/interrupted rules
as startup. Migration requires a separate future transactional design.

### Environment configuration

Environment configuration remains an explicit read-only configuration source for
the CLI, development environment, and bounded experiments. Settings cannot edit
or persist its paths, while explicitly requested CLI/launcher operations may
still mutate the configured managed roots. The mode must not be inferred from a
partial collection of variables. `devenv` should set an explicit configuration
source marker; the GUI otherwise uses persisted preferences.

### Path representation

The first persisted schema stores the selected path as a JSON string. A selected
path that is not representable as Unicode is rejected with an actionable error
rather than serialized lossily. Supporting arbitrary platform path encodings can
be a later schema change if a concrete need is demonstrated.

## Target Architecture

### Preferences store

Extend `config.rs` with a small strict schema:

```rust
pub struct LauncherPreferences {
    schema_version: u32,
    data_root: PathBuf,
    locale: String,
}
```

The current schema has never been persisted by production code. Define the first
shipped schema directly rather than adding compatibility code for files the
application never wrote.

Add a filesystem boundary with explicit load outcomes:

```rust
pub enum PreferencesLoad {
    Missing,
    Loaded(LauncherPreferences),
    Invalid(PreferencesFailure),
}

pub trait PreferencesStore {
    fn load(&self) -> PreferencesLoad;
    fn save(&self, preferences: &LauncherPreferences)
        -> Result<(), PreferencesFailure>;
}
```

The concrete store resolves a platform-appropriate OS configuration location,
creates it with current-user-only permissions where supported, writes a temporary
sibling, flushes the file, atomically replaces the destination, and syncs the
parent where the platform provides meaningful directory durability. Loading must
distinguish missing, malformed, unsupported-schema, unsafe-path, permission, and
I/O failures instead of reducing them to `MissingPrerequisite`.

The preferences file must use `deny_unknown_fields`, enforce a bounded file size,
and reject credentials or future unknown fields fail-closed. Saving must never
include arbitrary error context in diagnostics.

### Storage layout

Add a platform-neutral `StorageLayout` derived from one validated root:

```text
<data-root>/
|-- installs/
|   `-- pbe/
|-- cache/                # transient bundle work set only
|-- verification.sqlite3  # updater verification cache
|-- client/
|   |-- persistence/
|   |-- integration/
|   `-- sessions/
`-- wine/                   # Linux only
    |-- runtime/
    |-- prefix/
    `-- .runtime-state.json
```

`StorageLayout` should expose typed accessors and produce the existing
`LauncherPaths` subset for updater operations. Future live support may reserve
`installs/live`, but no live directory should be created until that channel is
supported.

The layout validator must check before persistence and again before each
operation:

- absolute, lexically normalized, non-filesystem-root path;
- Unicode representation under the first preferences schema;
- no component owned by a Riot installation;
- no equality or containment conflicts among derived roots;
- existing components have the expected file type;
- root and relevant ancestors comply with the symlink/junction policy;
- current-user create, write, rename, and delete access through a bounded probe;
- destination managed install is absent, validly owned, or explicitly rejected
  as foreign/interrupted;
- free space can be queried, while the displayed 10 GB remains guidance and the
  updater performs the exact operation-specific preflight.

Creation of `client/`, `auth-profile/`, and `wine/prefix/` must apply
current-user-only permissions where supported. A broadly readable selected parent
does not relax that policy. Launcher code treats these trees as opaque and does
not traverse them for storage summaries, diagnostics, backup, or migration; the
only browser-profile read is the session-cookie presence check that drives
login-window visibility.

Validation must not create the full layout before the user confirms. A temporary
probe may be created and removed in an existing selected directory.

### Resolved runtime configuration

Introduce one immutable configuration object consumed by service construction:

```rust
pub struct RuntimeConfig {
    pub source: ConfigurationSource,
    pub preferences: LauncherPreferences,
    pub storage: StorageLayout,
    pub capabilities: CapabilitySources,
}
```

`RuntimeConfig` contains the valid core storage/updater configuration. Capability
sources describe how to construct the browser profile from
`storage.auth_profile()` and resolve the platform runtime, but do not eagerly open
them. This lets the app become Ready for installation work even when login or
launch capabilities are unavailable.

Replace the environment-only composition entry point with:

```rust
pub fn build_operation_service(
    config: &RuntimeConfig,
) -> Result<OperationService, ServiceBuildFailure>;
```

Keep a separate environment adapter for CLI and explicit development mode. Both
paths must ultimately produce the same core configuration and capability sources
so updater locale, client locale, managed paths, and launch paths cannot drift.

### Capability-specific prerequisites

Service construction must not require launch-only prerequisites. Construct the
updater whenever storage configuration is valid. Resolve or validate browser and
platform launch capabilities only for requests that need them:

| Request | Required capabilities |
| --- | --- |
| Inspect/Verify/Ensure/Repair/Update | trusted resolver and updater |
| Clear sign-in data | browser-profile manager |
| Run | updater, authorizer, runtime, and client supervisor |
| Launch | current verified install, authorizer, runtime, and client supervisor |

Missing Wine must therefore leave installation and verification usable. Failure
snapshots should identify the unavailable capability and actionable recovery,
without exposing sensitive paths or process details.

### Application bootstrap

Add application state separate from operation snapshots:

```rust
pub enum BootstrapState {
    Loading,
    Onboarding(OnboardingDraft),
    Ready(AppRuntime),
    InvalidPreferences(PreferencesFailure),
}
```

Startup should:

1. Render a bounded Loading state.
2. Load preferences off the UI thread.
3. Enter onboarding when preferences are missing.
4. Show an actionable recovery screen when preferences are invalid.
5. Resolve and validate the core storage/updater configuration.
6. Build an `AppRuntime` containing the updater-capable operation service and its
   own snapshot; auth/runtime capabilities remain lazy.
7. Request asynchronous initial installation inspection.
8. Render home from configuration plus typed channel/operation state.

Do not create `OperationService::default()` as a substitute for a startup error.

`AppRuntime` owns one service, one snapshot allocation, and one subscription
bridge. Replacing the runtime uses a new snapshot allocation, so late events from
the old bridge cannot alter the visible generation. Dropping the old service must
close its command channel and let its idle worker and bridge terminate. Add an
explicit shutdown path only if tests show dropping is not sufficient.

### Onboarding model

Keep onboarding state in the UI/application layer rather than operation state:

```rust
pub enum OnboardingStep {
    Storage,
    SignInChoice,
}

pub struct OnboardingDraft {
    step: OnboardingStep,
    selected_root: Option<PathBuf>,
    validation: DraftValidation,
}
```

Storage behavior:

- Open a native directory picker without blocking normal frame updates.
- Show the selected path and derived layout.
- Run validation in a cancellable background task.
- Keep Continue disabled while missing, validating, or invalid.
- Explain the 10 GB recommendation without treating it as exact preflight.
- Perform no install, update, authentication, or launch automatically.

Sign-in-choice behavior:

- Explain that Riot sign-in opens separately when Play is used.
- Provide Finish setup / Sign in when I play.
- Do not display a persistent connected account state.

Completion behavior:

1. Revalidate the draft.
2. Atomically persist preferences.
3. Resolve `RuntimeConfig`.
4. Construct `AppRuntime`.
5. Start initial inspection.
6. Enter home.

A failure after saving but before runtime construction enters an actionable
configuration-error screen; it must not silently return to an empty home.

### Initial inspection and channel state

Inspection has two independently reported stages. A local-only stage strictly
loads launcher ownership state and publishes an absent/foreign/interrupted or
locally recorded release result without claiming that the installation is current
or healthy. It does not require network access. A remote stage then resolves the
authenticated current PBE target and performs the updater's quick inspection,
which may reuse valid SQLite verification entries. Cache failure falls back to
content verification. Promotion, repair validation, and explicit Verify continue
to ignore cached results as currently required.

The local release version is display metadata from strict launcher-owned state,
not proof of current trusted content. Only comparison and verification against the
authenticated target can publish current/healthy status.

Expose sanitized release identity through operation/channel snapshots rather than
letting UI code read `.tft-launcher-state.json`:

```rust
pub struct ChannelStatus {
    pub channel: ChannelId,
    pub availability: ChannelAvailability,
    pub local_install: LocalInstallStatus,
    pub authenticated_health: Option<InstallationHealth>,
    pub installed_version: Option<String>,
    pub current_version: Option<String>,
    pub update_check: UpdateCheckStatus,
}
```

`LocalInstallStatus` expresses only absent, strictly owned, invalid/foreign, or
interrupted local state. `authenticated_health` remains `None` until the current
trusted target is available and verification has established a health result.
The UI must not map `None` to Ready.

Initially only `ChannelId::Pbe` is operational. Live remains visible and disabled
with a typed unavailable reason.

The home model derives presentation consistently:

- absent -> Install & play;
- current and healthy -> Play;
- outdated -> Update & play;
- damaged -> Repair & play or actionable recovery;
- interrupted/foreign/untrusted -> blocked action with specific guidance;
- inspection in progress -> Checking;
- network failure with locally owned state -> retain the installed version but
  report that current-version status is unknown; Run must still resolve and
  verify the trusted current target before launch.

The channel selector, version block, primary action, progress, and settings tools
must consume this same state.

### Locale consistency

Use one resolved locale from preferences for authenticated target selection and
TFTClient launch settings. Validate it against current authenticated public policy
before reconciliation. If unavailable, report a selector/configuration failure;
do not silently install one locale and launch another.

The first UI may keep `en_US` as the only exposed choice, but the persisted and
runtime paths must no longer use independent defaults.

### Settings behavior

Settings displays the canonical resolved root and whether configuration is
persisted or environment-managed. It must not read process environment directly.

The Change action:

1. Is disabled while an operation, login surface, supervised startup, or managed
   client lifecycle prevents safe replacement.
2. Opens the same directory picker and validation used by onboarding.
3. Clearly states that existing data will not be moved or deleted.
4. Revalidates and prepares inert core dependencies for the new root.
5. Atomically saves the new preferences.
6. Activates a new `AppRuntime` and swaps it as one unit.
7. Starts initial inspection for the destination.

If preparation fails before persistence, keep the old runtime and preferences. If
persistence fails, keep the old runtime. `PreparedRuntime` must not start workers,
open login surfaces, create prefixes, or mutate installations. After save, an
activation failure leaves the old runtime visible but enters an explicit
restart/recovery state that identifies the saved root; it must not pretend the old
runtime matches persisted configuration. Lazy auth/runtime capability failures do
not count as activation failures and remain request-specific.

Environment-managed mode displays the configured root but keeps Change disabled
with an explanation that the launcher was started in read-only override mode.

### Account presentation

Replace the hard-coded account chip with non-sensitive, truthful state:

- Sign in when you play;
- Signing in;
- Sign-in failed;
- Authorization accepted for the current launch;
- Sign-in data cleared.

Do not persist these states. Do not show a summoner/account name unless a future
validated API provides it under an explicitly reviewed privacy and storage model.
Do not infer status by inspecting the login profile.

### Linux runtime manager

Complete Linux product behavior requires a runtime manager under
`<data-root>/wine`. This is a separate trusted installation problem and must not
be represented as complete merely by deriving paths.

`spatula-old/src/wine/wine.lis` and `spatula-old/PHASE_2_PLAN.md` are the starting
point: old Spatula already fetched a managed Wine release, downloaded and checked
an archive, extracted it, recorded a version, used a launcher-owned prefix, and
ran prefix-scoped `wineserver` cleanup. Its packaging also showed that the bundle
needs an FHS/multiarch/Vulkan host environment. Reuse that narrow design rather
than building a general runtime package manager.

Do not port the old implementation directly. It selected a moving latest release
and assets by suffix, trusted a checksum beside the artifact, used unbounded HTTP,
extracted traversal-prone archive paths directly into the active directory,
treated `bin/wine` existence and a weak `.version` file as ownership, and lacked
transactional update, repair, rollback, and prefix compatibility. It also belongs
to a historical Riot Client/proxy design that is prohibited here: no old
client-config proxy, anti-cheat modification, Riot Client Services orchestration,
authenticated-header forwarding, or `--client-config-url` behavior may be reused.
Any historical runtime artifact requires a new provenance, licensing, and patch
review before approval.

The MVP runtime manager needs only:

- an approved release endpoint that returns one unambiguous Linux artifact with a
  release ID/version, expected size, and SHA-256 digest;
- a small strict `.runtime-state.json` containing only the installed release ID,
  version, and artifact digest;
- startup comparison between that installed release and the available release so
  the UI can report Missing, Ready, or Update available;
- cancellable, bounded, streaming download and digest verification;
- extraction into a temporary sibling with basic archive safety: reject absolute
  paths, parent traversal, links, special files, and writes outside staging;
- first installation of `wine/runtime` only after the complete staged runtime
  contains the expected executables, so interruption cannot turn a partial
  extraction into an installed runtime;
- prefix initialization and all Wine commands from that managed runtime, never a
  host executable from `PATH`;
- the validated environment/DLL overrides and prefix-scoped `wineserver` cleanup;
  and
- errors and diagnostics that do not expose process arguments or generated client
  data.

If a newer release is available, the MVP reports Update available but does not
replace the installed runtime or open its prefix with another Wine build. Runtime
replacement, prefix recreation/migration, generalized repair, revocation,
rollback, and runtime generations remain follow-up design work. A failed initial
download or extraction leaves no installed runtime. The release publisher,
artifact license/provenance, digest source, and supported host packaging still
need review, and the existing validated local Wine paths remain development
overrides rather than product defaults.

MVP tradeoffs:

- Keep release ID/version and digest state because those are the minimum needed
  to identify what was installed and compare it with the available release.
- Keep bounded download, digest verification, temporary extraction, and basic
  path/link rejection because omitting them would accept corrupt downloads,
  partial installs, or archive writes outside the runtime directory.
- Keep managed command paths and prefix-scoped cleanup because using host Wine or
  an unrelated `wineserver` would invalidate the tested runtime boundary.
- Defer automatic runtime update, repair, rollback, multiple generations,
  signature/revocation policy, prefix migration, and exhaustive archive/platform
  hardening until a concrete failure or release process requires them.
- Consequently, Update available is informational in the MVP: existing installs
  are not changed, fresh installs receive the available release, damaged runtimes
  have no automatic repair path, and a release that requires a new prefix cannot
  be adopted without later implementation work.

Windows runtime configuration remains native and must not acquire or create Wine
state.

## Delivery Milestones

### Milestone 1: Persisted configuration foundation

- Extend preferences with `data_root` and connect the existing locale.
- Implement platform preferences location and atomic `PreferencesStore`.
- Add strict load outcomes and actionable configuration failures.
- Add `StorageLayout` and complete derived-layout validation.
- Derive the browser profile under `StorageLayout` and preserve its private
  whole-directory lifecycle.
- Add explicit persisted versus environment configuration source.
- Update README and devenv configuration semantics.

Acceptance criteria:

- Missing preferences is distinguishable from corrupt or unsupported preferences.
- A valid root round-trips across process restart.
- No sensitive field can deserialize through the strict schema.
- Environment mode is explicit and read-only.
- No updater, browser, or client operation is started.

### Milestone 2: Configuration-driven operation foundation

- Replace environment-only composition with `build_operation_service`.
- Derive updater and client paths from `StorageLayout`.
- Resolve one locale for update and launch.
- Make auth and launch prerequisites lazy and request-specific.
- Route browser authorization and whole-profile clear through the existing
  `OpaqueBrowserProfile` boundary.
- Preserve explicit environment adapters for CLI/development use.

Acceptance criteria:

- Ensure, Verify, Repair, and Update can run without a launch-ready Wine runtime.
- Run and Launch fail with a specific runtime prerequisite when appropriate.
- Missing auth/runtime capabilities do not prevent updater-ready construction.
- The current instance cannot clear the profile while its browser is active and
  reads only the session-cookie presence check, never exposing profile contents.
- Every operation in one generation uses one immutable resolved configuration.
- Existing updater, auth, client, and diagnostics tests continue to pass.

### Milestone 3: Bootstrap and onboarding

- Add `BootstrapState` and remove default empty-service fallback.
- Implement storage and sign-in-choice onboarding screens.
- Add native directory selection and asynchronous draft validation.
- Persist only on onboarding completion.
- Build and enter `AppRuntime` from the committed configuration.

Acceptance criteria:

- First launch shows onboarding.
- Canceling directory selection makes no persistent change.
- Unsafe, foreign, inaccessible, and non-Unicode roots show distinct guidance.
- Finishing setup restarts into home on the next process launch.
- Finishing setup never downloads, authenticates, or launches automatically.

### Milestone 4: Accurate startup and home state

- Add local inspection followed by authenticated remote inspection after runtime
  construction.
- Propagate installed/current release versions and typed channel health.
- Remove hard-coded Installed, Not configured, and account-state assumptions.
- Keep live disabled with a typed reason.

Acceptance criteria:

- Absent, current, outdated, damaged, interrupted, foreign, and offline states
  produce distinct home actions and guidance.
- Quick inspection may reuse SQLite entries; explicit Verify and promotion do not.
- The displayed installed version comes through a sanitized operation snapshot.
- Network failure does not convert an owned installation into a false healthy or
  unconfigured state.

### Milestone 5: Functional Settings storage

- Reuse onboarding picker and validation in Settings.
- Add safe runtime replacement and stale-snapshot isolation.
- Persist and activate a new independent root without migration.
- Display the read-only environment configuration source honestly.

Acceptance criteria:

- Change is unavailable during active or supervised work.
- Failed validation or save leaves the current runtime untouched.
- Successful change inspects the destination and survives restart.
- No old installation, cache, client state, or login profile is moved or deleted.

### Milestone 6: Launcher-managed Linux runtime

- Define and review trusted runtime metadata and distribution policy.
- Implement release lookup, version comparison, bounded initial download, digest
  check, safe staged extraction, and prefix setup.
- Integrate runtime status into Inspect, Run, Settings, and diagnostics.

Acceptance criteria:

- A clean supported Linux system can prepare the validated runtime under the
  selected root without external Wine environment variables.
- Wine and `wineserver` always come from the recorded managed release.
- Interrupted initial runtime preparation does not create an installed runtime.
- A newer release is reported without mutating the installed runtime or prefix.
- Runtime diagnostics expose allowlisted versions/status only.
- A partial tree containing `bin/wine` or missing valid runtime state is never
  considered installed or launchable.
- Prefix-scoped cleanup cannot affect unrelated Wine processes.

### Milestone 7: Bounded live authentication acceptance

- Validate the production embedded login flow interactively against the exact
  approved callback, client ID, issuer, and PKCE contract.
- Exercise ordinary login and MFA when the test account requires it.
- Confirm profile reuse reads only session-cookie presence and never exports or
  copies profile data.
- Confirm TFTClient consumes the code plus verifier and reaches the existing
  shipping-process, authorization, and frontend-readiness success boundary.
- Keep the run opt-in, cancellable, time-bounded, scoped to processes it starts,
  and limited to coarse non-sensitive milestones.

Acceptance criteria:

- A successful test observes the complete authorization-to-frontend boundary,
  not browser completion or process creation alone.
- Cancellation, callback rejection, authorization rejection, and timeout clean up
  only test-started processes.
- No credentials, callback URLs, cookies, tokens, account data, Riot logs, or
  authenticated traffic are retained outside the browser-owned profile; the test
  reads only the session-cookie presence check and never exports profile data.
- Product completion/support claims remain blocked until this live gate passes.

## Test Plan

### Preferences and storage

- Missing, valid, truncated, oversized, unknown-field, and unsupported-schema
  preferences.
- Atomic replacement failure leaves the previous valid file intact.
- Current-user directory/file permissions where supported.
- Data-root and locale round-trip.
- Relative, filesystem-root, traversal, Riot-owned, non-Unicode, file, symlink,
  junction, permission-denied, and overlapping derived paths.
- Destination classification for absent, owned, foreign, and interrupted installs.
- Explicit environment-mode precedence and partial-environment rejection.

### Bootstrap and onboarding

- First run, restart after completion, invalid-preferences recovery, and save
  failure.
- Picker cancel, validation cancellation, stale validation result, and repeated
  selection.
- Continue enablement follows typed draft state.
- Finish setup performs no updater/auth/client request.
- UI inspection at `1100x720` and `700x640`.

### Service lifecycle

- Build updater capabilities without Wine/client prerequisites.
- Build failure retains the old runtime during Settings changes.
- Runtime swap ignores late old-generation snapshots.
- Old idle worker and snapshot bridge terminate after replacement.
- Root change is rejected while an operation is active.
- Locale reaches both target selection and launch settings.

### Browser profile lifecycle

- Profile path always derives from the selected root, including environment mode.
- Browser reuse persists across restart through synthetic opaque profile data.
- Clear is idempotent when absent and refused while this instance owns a browser
  session.
- Clear refuses a profile root that is a symlink or not a directory.
- No profile contents reach logs, snapshots, preferences, or diagnostics.
- Storage changes never copy or migrate the old profile.
- Login window starts hidden and is revealed only by the session-cookie presence
  check or page-load completion; a usable session completes auto-login invisibly.

### Channel and home state

- Local inspection without network, followed by authenticated remote inspection
  for absent/current/outdated/damaged/interrupted/foreign roots.
- Installed and current version propagation.
- Offline and corrupt-cache fallback behavior.
- Quick versus deep cache policy remains unchanged.
- PBE actions derive from health; live stays disabled.
- Account presentation never derives from profile existence.

### Linux runtime

- Release ID/version comparison and valid runtime-state round trip.
- Wrong digest/size, oversized or interrupted response, cancellation, and timeout.
- Archive traversal, absolute paths, links, special files, and extraction failure.
- Partial staging is not installed; a newer available release does not mutate the
  installed runtime or prefix.
- Release ID/digest, environment construction, and prefix-scoped cleanup that
  leaves unrelated Wine processes alone.
- Clean setup and update-available detection remain offline using trusted
  fixtures; any live launch validation remains explicit and bounded.

## Documentation Updates

Each milestone updates documentation with implemented behavior rather than future
claims:

- `README.md`: normal persisted startup, explicit environment mode, CLI behavior.
- Penpot file `Spatula`: accepted screens and reusable design-system changes.
- This document: truthful optional-sign-in and storage-change semantics.
- `STRUCTURE.md`: bootstrap/configuration ownership and runtime lifecycle.
- `AGENTS.md`: onboarding and Settings inspection constraints.
- Linux findings: promote runtime evidence labels only when reproduced or
  automated; a Rust implementation alone does not promote evidence.

## Completion Criteria

The missing behavior is complete when a new user can start Spatula without
launcher-specific environment variables, choose a safe storage root, finish
onboarding without authentication, restart into the same configuration, see an
accurate asynchronously inspected PBE installation state, install or reconcile
through the existing trusted updater, authenticate only when launch needs it,
and change to another independent root through Settings without moving or
exposing sensitive state.

Completion also requires the bounded live authentication acceptance gate; offline
tests alone do not establish login, MFA, profile reuse, or code consumption by
the current TFTClient release.

On Linux, the complete product claim additionally requires launcher-managed,
trusted, reproducible Wine runtime and prefix provisioning. Until that milestone
is complete, external runtime configuration remains a development mode and the UI
must identify the missing runtime prerequisite honestly.
