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
current trusted release, completing interactive browser authentication, and
opening TFTClient. Once the normal authorized frontend is ready, TFTClient owns
all later behavior.

## Current Stage

- This is a working eframe/egui desktop launcher with persisted configuration,
  trusted install/update/verification, embedded authentication, managed Linux
  Wine preparation, direct launch, and startup supervision. Windows and broader
  live acceptance remain incomplete. Keep the native eframe window rather than
  replacing it with a webview renderer unless a demonstrated blocker requires
  revisiting that choice.
- eframe/egui is pinned to `0.35.0`; keep its crate versions aligned.
- Rust comes from devenv's nightly channel (used to enable the Cranelift codegen
  backend for fast dev builds) and the generated lock file makes each
  checked-out environment reproducible. Test/release builds still run on the
  LLVM backend.
- The Python experiment is behavioral and protocol evidence. Do not import it
  as a runtime dependency or translate it wholesale without first defining a
  narrow Rust boundary.

## Linux Test Environment

- Start with `docs/linux-wine-launch-findings.md` for the exact prefix recipe,
  live launch evidence, authentication result, and unresolved graphics
  questions.
- Host-specific Wine binaries, prefixes, and display settings belong in the
  ignored `AGENTS.local.md`, when present.
- Graphics-matched clean-prefix experiments use Wine 11.4 Staging with the
  prefix's own DXVK 2.7.1 and VKD3D-Proton 3.0.1 DLLs. Do not open that prefix
  with another Wine build.
- Launch the graphics-matched prefix with `WINEESYNC=1`, its `dxvk-cache`
  directory as `DXVK_STATE_CACHE_PATH`, and native overrides for `d3d9`,
  `d3d10core`, `d3d11`, `dxgi`, `d3d12`, and `d3d12core` in addition to the
  `mscoree` and `mshtml` suppression used during prefix setup.
- Launch the standalone client at
  `drive_c/Riot Games/Teamfight Tactics/PBE/TFTClient.exe` directly; never reuse
  the old `league-no-vgk` wrapper or its broad public Client Config rewrite.
  Spatula's narrow Linux player-policy proxy is a separate validated boundary.
- Treat the prefix as mutable user state and its generated data as sensitive.
  Never inspect or retain its logs, lockfiles, cookies, private settings,
  account data, authenticated caches, or process arguments.
- Use the Wine version configured for the prefix. Do not probe an existing
  prefix with another Wine build because Wine may migrate it before launching
  the requested command.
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
- Preserve the visual language defined in the hosted Penpot file `Spatula`
  (file ID `6f06cb60-262a-804c-8008-6b0ab3f27209`). Its `Screens` page is the
  authoritative screen reference and its `Design System` page owns reusable
  colors, typography, components, and tokens. Use the configured Penpot MCP to
  inspect and update it; do not add exported HTML prototypes or duplicate static
  design specifications to the repository. Keep MCP authentication in user-level
  configuration or the environment; never commit its token.
- Keep Penpot and the native egui implementation synchronized when changing the
  interface. Product, security, and operation-state behavior documented in this
  repository remains authoritative where it constrains a visual design.
- The launcher targets desktop window sizes and does not maintain a separate
  narrow layout. Verify design changes at the `1100x720` default and `700x640`
  minimum sizes represented in Penpot and implemented by the native window.

## Commands

The agent session already runs inside `devenv shell` (the devenv profile is
active and the named scripts are on `PATH`). Call the scripts directly; do not
prefix them with `devenv shell` or open a nested shell:

```text
dev            # run the native-rendered desktop app
check-fast     # fast compiler pass with the development feature set
lint           # lint all targets with the development feature set
test-dev       # run tests with the development feature set
check          # format, lint, and test
sweep          # prune stale build/incremental variant dirs (--dry-run to preview)
```

Use these wrappers instead of invoking development Cargo commands directly so
`inspection` remains enabled consistently and Cargo can reuse its build cache.
`dev`, `test-dev`, and `check` also run `sweep` on success: the devenv
cranelift/wild layout duplicates `build/<pkg>/<hash>/` and
`incremental/<pkg>-<hash>/` per feature/profile/rustc combination, and
cargo-sweep cannot prune them (it only reads `.fingerprint/` + `deps/`, which
this layout does not produce). `sweep` keeps the newest `SWEEP_KEEP` (default
2) variants per package/target and deletes the rest. Use `cargo build --release`
when validating release packaging behavior; release builds do not enable
`inspection`.

## UI Inspection

- The project configures `egui_mcp` from `rerun-io/kittest_inspector` for live
  UI inspection. Install the pinned server inside the devenv environment with
  `cargo install --locked egui_mcp --version 0.1.0` if the configured binary is
  absent, then restart OpenCode so it reloads `opencode.json`.
- The development wrappers enable the Cargo `inspection` feature consistently.
  `dev` also sets `EGUI_INSPECTION=1`; the app listens only on
  `127.0.0.1:5719`. Normal and release builds do not enable the inspection
  feature.
- Run `dev`, keep the native window visible, and attach the `egui` MCP before
  interacting with the app. Screenshots require a rendered, non-minimized
  window; use `xdotool search --name Spatula windowactivate` on this Linux test
  host if the inspector reports that the app is not painting.
- Iterate in an observe, act, verify loop. Prefer accessibility-tree IDs or
  content locators over raw coordinates, wait for animations to settle after
  actions, and verify both the `1100x720` default and `700x640` minimum layouts.
- Stopping and relaunching the running app for a fresh state must never match the
  agent shell itself: its working directory and devenv paths may contain
  "spatula". Use the exact process name match only, never a
  substring/full-command match:
  `for p in $(pgrep -x spatula); do kill "$p"; done`. This matches only processes
  whose `comm` is exactly `spatula`; it does not match wrapper shells whose
  `comm` is `bash`. Do not use `pkill -f spatula`.
  The host-specific background relaunch command is in `AGENTS.local.md`. The
  egui MCP server reconnects on `tools.egui.attach`, but disconnect first if the
  app was relaunched.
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
or launch TFTClient. `OPTIMIZATIONS.md` documents its measurements, inventory
checks, limitations, and interpretation.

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

## LikeC4 Diagram Review

The architecture and use-case diagrams live in `docs/likec4/` (the LikeC4
project referenced by `opencode.json`). Review them with a live crit session:

- Serve the project first: run `npx likec4 serve --port 6174` from
  `docs/likec4/` in the background and keep its log. There is no global
  `likec4` binary; use `npx likec4` (pinned via the workspace, requires
  >= 1.53.0). Validate every edit with `npx likec4 validate --json --no-layout
  --file <edited-file> ... docs/likec4`.
- Attach crit to the running app with `crit live http://localhost:6174/` (run it
  in the background too). It detects the Vite dev server and proxies HMR, then
  prints the daemon URL (`http://localhost:<port>/live`) that opens in the
  browser. For a static artifact instead of a dev server, use
  `crit preview <file.html>`. `crit live` and `crit preview` also block for the
  duration of the review, so give them the same infinite timeout (24 hours, e.g.
  a 86400-second timeout) as the session command below.
- The crit session command blocks until the reviewer approves or closes the
  review: `crit --session <session-id>`. It is interactive, so ALWAYS give it
  an effective infinite timeout (24 hours, e.g. a 86400-second timeout). A short
  timeout kills the session mid-review and returns no result; with a long
  timeout it waits and prints the final verdict (e.g. `approved: true`).
- After a review round, unresolved comments are in `crit comments --json` and in
  `~/.crit/reviews/<session-id>/review.json`. Reply with
  `crit comment --reply-to <comment-id> --author 'OpenCode' '<explanation>'`.
  The live session may re-ID comments, so read the review file (or
  `crit comments --json`) to resolve ids before replying; `crit status` shows
  the current session, daemon, port, and review file path.

## Reference Priorities

Start with the reference repository's `docs/launcher-overview/README.md`, then
read `ROADMAP.md`, `OPERATIONS.md`, and focused tests or implementation sections
for the behavior being ported. Keep its evidence labels (`hypothesis`,
`observed`, `reproduced`, and `automated`) intact; a Rust rewrite does not
promote evidence by itself.
