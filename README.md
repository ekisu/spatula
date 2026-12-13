# Spatula

Spatula is a cross-platform (Windows + Linux) Rust desktop launcher built with
[Rune](https://github.com/anomalyco/rune) for the standalone Teamfight Tactics
client. It owns choosing a launcher-managed installation, checking its health,
installing or repairing the current trusted release, completing embedded
browser authentication (with silent session resume), opening TFTClient,
tracking the running session (`Running` + `Stop`), and integrating with the
system tray. PBE and Live use the same direct launch boundary; Live release
selection and client settings are pinned to the freshly confirmed account
region.

Linux is the current development focus; Windows compatibility is kept in mind
from the start so the product does not grow a Linux-only architecture. The
validated behavior originated in the external `tft-launcher-experiments`
reference. Its deterministic boundaries are implemented here; live acceptance
requirements remain explicitly separate.

## Linux releases

Linux packages target x86-64. Launching the game requires a systemd user
session and cgroup v2. Spatula downloads its managed Wine runtime and game
files separately. Use a desktop with working Vulkan drivers.

**AppImage:** download the AppImage and `SHA256SUMS` from the same
[GitHub release](https://github.com/ekisu/spatula/releases). The image is
built on Ubuntu 24.04 and uses the host's GTK 3, WebKitGTK 4.1 and GLib TLS
modules. On Ubuntu 24.04, install `libgtk-3-0t64`, `libwebkit2gtk-4.1-0`,
`glib-networking`, `libxkbcommon0` and `libvulkan1`. From the download
directory, for example:

```sh
sha256sum -c SHA256SUMS
chmod +x Spatula-0.1.0-x86_64.AppImage
./Spatula-0.1.0-x86_64.AppImage
```

If FUSE is unavailable, add `--appimage-extract-and-run`.

**Nix:** with flakes enabled, use the release tag to build from the pinned
sources, e.g. `nix run github:ekisu/spatula/v0.1.0`. From a checkout, use
`nix build` and run `./result/bin/spatula`. On NixOS, make `steam-run`
available on `PATH` for the managed Wine binaries.

### Publishing a release

1. Set the package version in `Cargo.toml`, update `Cargo.lock` with
   `check-fast`, and commit both. Keep the Rust nightly in the workflow and
   flake in sync. When updating Rune, refresh its source hash in `flake.nix`.
2. To rehearse, run **Actions → Linux release → Run workflow** on the desired
   branch. This runs offline tests, builds both packages and checks their
   `--help` output. Download the AppImage from the workflow artifacts for
   desktop testing. Manual runs never publish.
3. Push a tag matching the manifest version exactly (e.g. `v0.1.0` or
   `v0.2.0-rc.1`) on the release commit. After both jobs pass, Actions
   creates a GitHub release with generated notes, the AppImage, SHA-256
   checksum and tagged Nix command. Versions with a suffix are prereleases.
   The publish job uses the built-in GitHub token with `contents: write`.

## Runtime Configuration

The desktop launcher normally loads strict, versioned preferences from the OS
configuration directory (`$XDG_CONFIG_HOME/spatula/preferences.json`, with the
usual home-directory fallback, or the Windows roaming application-data
directory). Preferences contain only an absolute Unicode data root, locale,
selected channel, and optional account-confirmed Live region. They never contain
authorization material or an account identifier.

All launcher-owned paths are derived from that one root:

```text
installs/pbe
installs/live
cache/
verification.sqlite3
verification-live.sqlite3
account.json
client/{persistence,integration,sessions}
auth-profile
wine/{runtime,prefix,.runtime-state.json}
```

First run presents non-blocking storage onboarding. The selected root is checked
for path safety, existing symlinks and file types, and write/rename/delete access
before preferences are saved atomically. Changing the root later prepares a new
runtime before saving and swaps to it without moving, inspecting, or deleting
the old installation, browser profile, client data, or Wine prefix.

Development and CLI environments can opt into an explicit read-only adapter:

- `SPATULA_CONFIGURATION_SOURCE=environment`
- `SPATULA_DATA_ROOT`
- optional `SPATULA_LOCALE` (defaults to `en_US`)
- optional `SPATULA_EVIDENCE_LOG`
- Linux development only: optional `SPATULA_WINE_BINARY`

Legacy independent managed, cache, profile, and prefix roots are not read. In
environment mode Settings reports that configuration is externally controlled.
Missing or partial explicit configuration fails closed instead of creating an
empty operation service.

The embedded Riot login runs in a dedicated subprocess with a persistent
browser-owned profile. It does not substitute a system browser or a privileged
loopback listener. The login window starts hidden and only appears when the user
must authenticate: a profile that still holds a usable Riot session lets the
authorization redirect complete automatically with no window at all, while a
missing or no-longer-accepted session reveals the window for interactive login.
The hidden auto-login path and the window-reveal path were validated live on the
Linux test host. Separately, one managed run was observed reaching the client's
Authorized and Home readiness signals; this does not establish repeatability or
complete ordinary-login/MFA acceptance.

The auth flow may also read a display-only account identity and persist exactly
the account id, game name, and tagline in `<data-root>/account.json` for display
across launcher startup. The file is current-user-only, deleted with Clear sign-in
data, and excluded from diagnostics, support output, logs, backup, and migration.
It contains no access/refresh token, password, cookie, auth code, or PKCE verifier,
and the current claim decoding is not cryptographic ID-token signature validation.

Desktop sign-in uses the dedicated browser profile to obtain the Riot account
and its bearer-authorized `userinfo` response. The subjects and any platform
claims present in both must agree. `PBE1` selects PBE; a supported regional
platform selects Live for that region. Missing or unsupported platforms do not
select a fallback. The last selection in preferences is not proof of the current
account. Use **Switch account** in the account menu to clear the saved sign-in
and sign in again; the PBE and Live installations are left in place.

## Platform Strategy

- **Linux (primary focus):** The app runs through the eframe/egui windowed
  renderer on Linux today. Linux client compatibility (Wine prefix, DXVK/VKD3D,
  Client Config proxy, and handoff) is documented in
  `docs/runtime-and-launch.md`. The managed runtime core supports
  bounded artifact download, SHA-256 verification, safe staged `tar.gz`
  extraction, strict runtime state, and managed Wine path validation. An
  external Wine binary remains a development-only override. Product runtime
  acquisition uses the approved `teamfight-tactics-nix` GitHub latest-release
  endpoint used by the historical launcher, with bounded metadata and checksum
  parsing.
- **Windows (target):** The launcher must run natively on Windows and manage the
  native `TFTClient.exe` tree without relying on Linux-only primitives. Platform
  differences are confined to small, explicit boundaries rather than scattered
  conditionals.

## Development

Prerequisites: Nix with flakes enabled and [devenv](https://devenv.sh/).

```bash
devenv shell
dev
```

Once the shell is entered, the named devenv scripts (`dev`, `check`, etc.) are
on `PATH`. An opencode agent session already runs inside `devenv shell`, so it
calls those scripts directly without re-entering the shell.

On Linux, `dev` defaults to the shell's pinned Mesa Vulkan, EGL, DRI, and GBM
drivers and disables implicit host Vulkan layers to avoid host/shell libc and
C++ runtime mismatches, including in the WebKitGTK login window. Explicit
`VK_DRIVER_FILES`, `__EGL_VENDOR_LIBRARY_FILENAMES`, `LIBGL_DRIVERS_PATH`,
`GBM_BACKENDS_PATH`, and `VK_LOADER_LAYERS_DISABLE` values override these defaults;
proprietary NVIDIA users should select their compatible NVIDIA drivers instead.

Run the complete local quality gate with:

```bash
check
```

Rust follows the nightly channel resolved by devenv. eframe/egui is
pinned to `0.35.0`; the app renders with the native eframe window rather than a
system webview.

Launcher logs go to stderr. Set `RUST_LOG` to tune verbosity (default `info`);
`RUST_LOG=debug` shows per-variable configuration resolution and operation phase
transitions, e.g. `RUST_LOG=debug dev`. Log lines never include credentials or
process arguments. Startup supervision does not read Riot/Wine logs. It hands
off responsibility as soon as the operation-owned shipping process is running;
that handoff does not assert authorization, frontend, or game readiness.
Riot/Wine diagnostics can contain sensitive account or session data; never retain
credentials, account records, browser-profile contents, or authenticated traffic
in diagnostic output.

Debug builds support `SPATULA_WINE_LOADER_DIAGNOSTICS=1` to enable only Wine's
module and exception error channels. Output still defaults to discarded stderr;
`SPATULA_WINE_STDERR` selects a destination. Treat diagnostics as sensitive,
filter before retaining output, and never enable argument or authenticated-network
tracing. Release builds ignore the loader-diagnostics switch.

## Product Boundaries

Spatula owns install, update, verify, repair, browser-login handoff, process
launch, startup supervision, and actionable status/errors. It does not emulate Riot
Client Services or LeagueClient, and it does not own parties, matchmaking, ready
checks, social features, game allocation, match startup, gameplay, or
post-frontend automation.

## Documentation

- `CONTEXT.md` - domain vocabulary, module boundaries, data layout, and invariants.
- Doop canvas [`Spatula`](https://doop.design/), ID `pxD9AG-fZH` -
  authoritative screens and design guidelines, accessed through the configured
  Doop MCP.
- `docs/behavior.md` - launcher state ownership and interaction semantics.
- `docs/updater-internals.md` - updater/patcher mechanics and trust chain.
- `docs/runtime-and-launch.md` - Linux Wine runtime recipe, compatibility boundaries, and supervision.
- `docs/benchmarks/optimizations.md` and `docs/benchmarks/real-pbe-update.md` - performance measurements and benchmark scenarios.
Multiple launcher instances may use separate `SPATULA_DATA_ROOT` directories
while reusing one managed installation parent with `SPATULA_INSTALL_ROOT`.
Keep each instance's authentication profile, client state, Wine prefix, and
launch lease separate; only the large `installs/` tree is intended to be shared.
