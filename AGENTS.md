# Spatula TFT Launcher

`CONTEXT.md` holds the domain vocabulary and architecture "why"; this file is
the operational manual. Read `CONTEXT.md` first when decoding project terms,
then use this file for commands, environment, and safety rules.

## Mission

Maintain a small, cross-platform (Windows + Linux) graphical launcher for the
standalone Teamfight Tactics PBE client. Linux is the current development focus,
but the launcher must also work on Windows, so platform choices must not
silently hard-code Linux-only behavior. This repository contains the Rust
product implementation derived from validated experiments in the
`launcher-experiments` opencode reference.

The launcher presents a safe user interface for choosing a
launcher-managed installation, checking its health, installing or repairing the
current trusted release, completing interactive browser authentication,
opening TFTClient, tracking the running client session (`Running` + `Stop`),
and integrating with the OS system tray. Spatula still does not own frontend
UI, matchmaking, or gameplay inside TFTClient.

## Current Stage

- This is a working [Rune](https://github.com/anomalyco/rune) GPU-rendered
  desktop launcher with persisted configuration, trusted install/update/
  verification, embedded authentication with silent session resume, dynamic
  seasonal artwork + timeless Runeterra fallback, managed Linux Wine
  preparation, direct launch, startup supervision, running-game lifecycle
  tracking (`Stop`), and native system tray integration. Windows and broader
  live acceptance remain incomplete. Keep the native Rune window rather than
  replacing it with a webview renderer unless a demonstrated blocker requires
  revisiting that choice.
- Rune is pinned to an explicit Git revision in `Cargo.toml` alongside its
  patched `winit = "=0.30.13"` matching `wry = "=0.55.1"`.
- Rust comes from devenv's nightly channel (used to enable the Cranelift codegen
  backend for fast dev builds) and the generated lock file makes each
  checked-out environment reproducible. Test/release builds still run on the
  LLVM backend.
- The Python experiment is behavioral and protocol evidence. Do not import it
  as a runtime dependency or translate it wholesale without first defining a
  narrow Rust boundary.

## Linux Test Environment

- The launcher acquires its own Wine runtime and prefix under
  `<data-root>/wine/`; `docs/runtime-and-launch.md` documents the recipe,
  launch environment, session scope, compatibility boundaries, and supervision
  rules. Host-specific paths (data root, scratch parents) belong in the ignored
  `AGENTS.local.md`, when present.
- Launching requires a systemd user session on a cgroup v2 host. The game
  session is the `spatula-tft-*.scope` unit; to end a stray session use
  `systemctl --user stop <unit>` rather than signalling processes by name.
- Only run the managed prefix with the managed runtime's `wine`/`wineserver`,
  inside `steam-run` when it is on `PATH` (its private `/tmp` holds the
  server socket). Another Wine build may migrate the prefix.
- Never reuse the old `league-no-vgk` wrapper or its broad public Client Config
  rewrite. Spatula's narrow Linux player-policy proxy is a separate validated
  boundary.
- Keep live authentication tests explicit, interactive, bounded, and scoped to
  processes started by the test. Do not infer successful authentication from
  process creation alone.

## Product Boundaries

- Own install, update, verify, repair, browser-login handoff, process launch,
  startup supervision, and actionable status/errors.
- Do not own parties, matchmaking, ready checks, social features, game
  allocation, match startup, gameplay, or post-frontend automation.
- Do not emulate Riot Client Services or LeagueClient.
- Do not patch binaries or weaken TLS verification.
- The four-key Linux player-policy override is the only approved compatibility
  exception; do not generalize it into Vanguard impersonation or broader
  anti-cheat response rewriting.
- Treat the reference repository and installed Riot trees as read-only unless a
  task explicitly says otherwise.

## Engineering Guidance

- Keep UI state separate from launcher operations. Long-running filesystem,
  network, authentication, and process work must not block the UI thread.
- Model launcher operations as explicit, cancellable states with bounded
  timeouts and actionable failures.
- Preserve transactional updater properties from the experiments: fail closed
  on untrusted or ambiguous state, verify before promotion, and retain the last
  known-good installation until commit. When changing updater behavior, read
  `docs/updater-internals.md` for the invariants each stage enforces.
- The reproduced direct-launch flow uses a one-use authorization code and PKCE
  verifier; never persist either.
- A dedicated embedded-login browser profile may persist cookies and browser
  storage solely to provide login reuse. The login window starts hidden: launcher
  code reads only the presence of the Riot session cookie (`ssid`) to decide
  whether the window must appear (a usable session completes auto-login with no
  window; a missing or stale session reveals the window). Launcher code never
  persists, exports, copies, serializes, backs up, migrates, or includes profile
  contents in diagnostics. Isolate the profile from configuration and updater
  data, restrict it to the current OS user, and provide a clear sign-in-data action
  that deletes the whole profile after its webview closes.
- The one approved exception outside the profile is `<data-root>/account.json`:
  a display-only record containing exactly the Riot account id (`sub`), game
  name, and tagline read by the dedicated auth flow. It may be loaded at startup
  solely to display/reuse the account presentation. Restrict it to the current
  OS user; delete it with Clear sign-in data; and exclude it from diagnostics,
  support output, logs, backup, and migration. Do not treat the current claim
  decoding as cryptographic ID-token signature validation.
- Outside that account presentation record and the dedicated browser-engine
  profile, do not persist access or refresh tokens, passwords, cookies, auth
  codes, PKCE verifiers, lockfile secrets, or authenticated traffic. If a
  validated future flow requires a launcher-managed refresh
  credential, store it only through Windows protected credential storage, never
  in files or updater state, and define expiry, rotation, revocation, and
  deletion behavior before implementation.
- Redact process arguments and diagnostics because launch settings can contain
  credentials.
- Prefer the smallest testable boundary and avoid compatibility code without a
  demonstrated need.
- Keep offline tests independent of Riot services and accounts. Make live tests
  explicit, opt-in, interruptible, and honest about what was observed.
- Preserve the visual language defined in the hosted Doop canvas `Spatula`
  (canvas ID `pxD9AG-fZH`). Use the configured Doop MCP to inspect and update
  it; do not add exported HTML prototypes or duplicate static design
  specifications to the repository. Keep MCP authentication in user-level
  configuration or the environment; never commit its token.
- Keep the Doop canvas (authoritative page `V2 · Spatula Launcher`, page ID
  `u1xRPkogSa`) and the native Rune implementation synchronized when changing
  the interface. Product, security, and operation-state behavior documented in
  this repository remains authoritative where it constrains a visual design.
- The launcher targets desktop window sizes and does not maintain a separate
  narrow layout. Verify design changes at the `1100x720` default and `700x640`
  minimum sizes represented in Doop and implemented by the native window.

## Commands

These scripts come from `devenv.nix`. Call them directly when they are on
`PATH` (inside `devenv shell`); otherwise run them as
`devenv shell -- bash -c '<script> …'`:

```text
dev            # run the native-rendered desktop app
check-fast     # fast compiler pass with the development feature set
lint           # lint all targets with the development feature set
test-dev       # run tests with the development feature set
check          # format, lint, and test
```

Use these wrappers instead of invoking development Cargo commands directly so
`inspection` remains enabled consistently and Cargo can reuse its build cache.
Use `cargo build --release` when validating release packaging behavior; release
builds do not enable `inspection`.

## UI Inspection

- The development wrappers enable the Cargo `inspection` feature, which maps to
  `rune/tooling`. Normal and release builds do not enable `inspection`.
- Render deterministic headless PNG snapshots and accessibility/layout trees of
  any built-in scene (`signed-out`, `checking`, `install`, `install-prompt`,
  `updating`, `ready`, `starting`, `running`, `popovers`, `settings`,
  `branches`) without opening a window or hitting Riot services:
  `dev --scene ready --size 1100x720 --snap /tmp/ready-1100.png` and
  `dev --scene ready --size 700x640 --snap /tmp/ready-700.png` (or `--tree`
  for the element/accessibility JSON dump).
- Verify visual changes at both the `1100x720` default and `700x640` minimum
  sizes and back interactive flows with `rune::Runtime` unit tests.
- Drive a live window with `dev --inspect-socket <path>`: a newline-delimited
  JSON-RPC 2.0 Unix socket (`hello`, `windows`, `tree`, `snap`, `input`,
  `wait`, `clock`). Click by element key, e.g.
  `{"method":"input","params":{"key":"primary-cta","type":"click"}}`. The
  reference is the "Agent tooling" section of `crates/rune/README.md` and
  `crates/rune/src/tooling/inspect_socket/protocol.rs` at the pinned Rune
  revision. A window hidden to the tray stops rendering, so its tree is stale;
  re-show it through the tray item's `org.kde.StatusNotifierItem.Activate`
  and wait for the target key before clicking.
- Stopping a live running app must never match the agent shell itself: use the
  exact process name match only (`for p in $(pgrep -x spatula); do kill "$p"; done`),
  never `pkill -f spatula`.
- Keep UI-only inspection offline: do not click actions that install, repair,
  authenticate, or launch TFTClient unless the task explicitly authorizes that
  live operation.

Use the headless operation entry point when exercising launcher behavior without
the GUI:

```text
cargo run -- --cli <ensure|verify|repair|update|run|launch|clear-sign-in-data>
```

Omitting the command after `--cli` defaults to `ensure`; `install` is also
accepted as an alias for `ensure`. `verify` checks the managed installation,
while `ensure`, `repair`, and `update` may change it. `run` reconciles the
installation and then performs interactive authorization and launch; `launch`
requires an already-current installation but still authorizes and starts the
client. `clear-sign-in-data` deletes the dedicated login profile and
`account.json`. Treat commands
that mutate state, open authentication, or launch TFTClient as explicit live
operations subject to the same safety rules as their GUI equivalents.

## Live Clean-Install Benchmark

`tests/live_clean_install_benchmark.rs` is the opt-in benchmark that performs a
clean install with the default `3 PBE + 1 Wine` worker budget. Setting
`SPATULA_BENCH_WORKERS=2` instead compares the `2 PBE + 1 Wine` budget; without
it the harness alternates both budgets across repetitions. It directly uses the
acquisition and prefix-readiness boundaries, then stops: it cannot authenticate
or launch TFTClient. `docs/benchmarks/optimizations.md` documents its
measurements, inventory checks, limitations, and interpretation.

Run it only with explicit live authorization and an existing absolute scratch
parent with enough free space. Each trial uses an atomically created child root,
deep-verifies PBE, compares canonical inventories, and deletes the child before
the next trial. The canonical run uses two `3 + 1` trials; select a local scratch
parent with sufficient space:

```text
SPATULA_LIVE_CLEAN_INSTALL_BENCH=1 \
SPATULA_BENCH_PARENT=/absolute/path/to/spatula-bench-scratch \
SPATULA_BENCH_WORKERS=3 \
SPATULA_BENCH_REPETITIONS=2 \
cargo test --release --test live_clean_install_benchmark -- --ignored --nocapture
```

This release-mode command is an intentional exception to the normal development
wrappers. Compilation is outside the timer. Treat `RetryableNetwork` and release
identity drift as invalid samples, not performance results; do not loop retries
without explicit authorization.

## Reference Priorities

Start with the reference repository's `docs/launcher-overview/README.md`, then
read `ROADMAP.md`, `OPERATIONS.md`, and focused tests or implementation sections
for the behavior being ported. Keep its evidence labels (`hypothesis`,
`observed`, `reproduced`, and `automated`) intact; a Rust rewrite does not
promote evidence by itself.
