# Linux Wine Launch Findings

Date: 2026-07-31

This report records the current Linux experiment for launching the standalone
TFT PBE frontend. It is evidence for future implementation work, not a claim
that Linux is a supported product target yet.

## Result

An interactive browser authorization followed by a direct `TFTClient.exe`
launch reached a visibly rendered TFT frontend under Wine on KDE Wayland.

The successful run used all of the following together:

- Wine 11.4 Staging from `/mnt/data1/spatula/wine`.
- A clean prefix at `/mnt/data1/spatula-tft-pbe-prefix`.
- DXVK 2.7.1 from the same Wine bundle.
- VKD3D-Proton 3.0.1 from the same Wine bundle.
- The standalone PBE client installed under the existing `/mnt/data3` PBE
  tree.
- A fresh Riot browser authorization code and PKCE verifier passed through the
  reproduced `rso_auth.authorization-key` contract.

This configuration is therefore sufficient for the authorized frontend to
render. The experiment did not isolate Wine, DXVK, or VKD3D independently, so
it does not yet prove that every component or override is necessary.

## Evidence

The following results were observed live:

- Starting TFT without an authorization key opened a window with the TFT icon,
  but the window remained black.
- Repeating that unauthenticated test with a clean prefix and matching
  DXVK/VKD3D produced the same black window.
- Starting TFT with a fresh authorization key rendered the frontend.
- Relaunching immediately with the same prefix and RiotGamesApi persistence
  path, but without an authorization key, returned to a black window.
- Riot rejected `http://localhost:8765/redirect` for
  `teamfighttactics-client`.
- The reproduced `http://localhost/redirect` callback on port 80 completed.

The black window is therefore not sufficient evidence of a graphics failure.
In these runs it distinguished the missing authorization-key launch from the
authorized launch. Client-owned persistence did not resume the frontend during
the one immediate relaunch tested here. That does not prove that RiotGamesApi
never persists credentials; it proves only that its stored state was not a
substitute for `rso_auth.authorization-key` under these conditions.

## Prefix Construction

Historical Spatula source initializes a prefix with:

```text
steam-run env \
  WINEPREFIX=/mnt/data1/spatula-tft-pbe-prefix \
  WINEDEBUG=-all \
  WINEDLLOVERRIDES=mscoree,mshtml= \
  /mnt/data1/spatula/wine/bin/wine wineboot -u
```

The old `PHASES.md` also describes an `install_dxvk()` step, but that function
is absent from the checked-in Lisette source. The available Wine bundle was
used as the authoritative graphics payload instead of copying an existing
prefix.

The clean prefix received:

| Prefix destination | Payload |
|---|---|
| `drive_c/windows/system32` | x64 DXVK `d3d9`, `d3d10core`, `d3d11`, and `dxgi` |
| `drive_c/windows/system32` | x64 VKD3D-Proton `d3d12` and `d3d12core` |
| `drive_c/windows/syswow64` | x32 DXVK `d3d9`, `d3d10core`, `d3d11`, and `dxgi` |

The bundle's x32 VKD3D-Proton directory is empty, so no x32 `d3d12` or
`d3d12core` payload was installed. Source and destination DLLs were compared
byte-for-byte after installation. The initialized prefix reported Windows
10.0.19045 through `cmd /c ver`.

Do not open this prefix with another Wine build. Wine may migrate or overwrite
prefix files before running the requested command.

## Launch Environment

The rendered run used:

```text
WINEPREFIX=/mnt/data1/spatula-tft-pbe-prefix
WINEDEBUG=-all
WINEESYNC=1
DXVK_STATE_CACHE_PATH=/mnt/data1/spatula-tft-pbe-prefix/dxvk-cache
WINEDLLOVERRIDES=mscoree,mshtml=;d3d9,d3d10core,d3d11,dxgi,d3d12,d3d12core=n
```

The dedicated DXVK cache directory remained empty after the experiment. This
fact alone does not prove whether DXVK was loaded because current DXVK behavior
and the exercised rendering path were not instrumented.

The game files were executed directly from:

```text
/mnt/data3/Lutris Games/league-of-legends-pbe/drive_c/Riot Games/Teamfight Tactics/PBE/TFTClient.exe
```

The old `league-no-vgk` wrapper and client-config proxy were not used and must
not be reintroduced.

## OAuth Callback On Linux

The Riot client registration used by TFT requires the exact
`http://localhost/redirect` URI in the tested flow. Because this Linux host
normally reserves ports below 1024, the test temporarily changed
`net.ipv4.ip_unprivileged_port_start` from `1024` to `80` through `pkexec`.
The value was restored to `1024` immediately after the callback completed.

This was a test-only workaround. It has been superseded by the product's
embedded navigation interception: the exact callback URL is validated and
cancelled inside the dedicated webview before a loopback request is made. The
product does not bind port 80 or change the system-wide sysctl. See
`docs/webview-auth-findings.md`.

## Wayland Screenshot Validation

`xdotool` did not reliably detect the Wine window under KDE Wayland. KDE's
`spectacle --activewindow` successfully captured the focused window to a
temporary file. The image was analyzed locally without displaying its pixels:

```text
dimensions=1920x1036
mean_luminance=0.5537
luminance_stddev=0.0235
near_black_percent=0.00
```

The temporary image was deleted immediately. The user independently confirmed
that the TFT frontend rendered. Future captures of authenticated UI must remain
window-scoped and temporary, and must be redacted before visual inspection if
they can contain account identifiers.

## Security Boundaries

- The probe did not intentionally write the authorization code, PKCE verifier,
  or encoded authorization key. The encoded key was necessarily exposed in the
  child process arguments, and the browser handled the callback URL.
- The test did not read or retain TFT logs, private settings, lockfiles,
  authenticated traffic, account data, or persistence contents.
- Process arguments were not printed because the settings contain the one-use
  authorization key.
- Test processes were stopped after each bounded run.
- The temporary port policy change was restored.

## Next Questions

- Confirm the authorized launch repeatedly before promoting it from `observed`
  to `reproduced` evidence.
- Determine whether all native graphics overrides are required through bounded
  one-variable-at-a-time tests using fresh authorization each time.
- Keep the embedded callback interception fail-closed; callback-port planning is
  superseded and must not be revived without new evidence.
- Keep browser-session reuse as the only currently demonstrated login
  convenience. Do not design around RiotGamesApi persistence until a launch
  without a fresh authorization key is reproduced.

## Managed Runtime Launch (2026-08-02)

This section records the automated managed-runtime launch, which implements the
manual recipe above from launcher-owned state. Status: `observed`, not yet
promoted to `reproduced` (repeatability across several consecutive runs is not
confirmed). The run exercised the launcher's own runtime acquisition, prefix
provisioning, and supervised launch instead of the manually assembled prefix.

### Result

A live `run` reached `phase Client ready` and handed off to a running TFT
client:

- The supervision loop observed the shipping process, treated the bootstrap's
  exit as a normal handoff, and reported `phase Client ready`.
- `drive_c/users/eki/AppData/Local/TFT/Saved/Logs/TFT.log` contained each
  readiness signal exactly once: `"loginState":"Authorized"` and
  `Entering state [ETFTFrontendState::Home]`.
- Wine stderr captured via `SPATULA_WINE_STDERR` showed `vkd3d-proton`
  pipeline-cache activity, confirming DXVK/VKD3D loaded and the client
  rendered.

### How the managed flow implements the recipe

- **Runtime acquisition** (`src/runtime.rs`) resolves the approved
  `teamfight-tactics-nix` GitHub latest release into exactly one `.tar.gz`
  artifact and one `.sha256` checksum, downloads through a bounded HTTP source,
  verifies the expected size and SHA-256 digest, extracts safely into a staging
  sibling (rejecting traversal, external links, special files, duplicates, and
  oversized entries), validates `bin/wine` and `bin/wineserver`, and records
  strict `.runtime-state.json` only after promotion.
- **Prefix provisioning** (`RuntimeManager::ensure_prefix`) now installs the
  runtime's graphics payload into the prefix exactly as the manual recipe did:
  `share/dxvk/x64/{d3d9,d3d10core,d3d11,dxgi}.dll` and
  `share/vkd3d-proton/x64/{d3d12,d3d12core}.dll` into `system32`, plus
  `share/dxvk/x32/{d3d9,d3d10core,d3d11,dxgi}.dll` into `syswow64`.
  Installation is byte-verified by comparing the complete source and destination
  contents (with length checked first) and self-healing: missing or mismatched
  DLLs are recopied, which is what replaced the Wine builtin DLLs that had
  survived an earlier partial pass.
- **Wine process construction** (`src/platform/linux.rs`) runs Wine under
  `steam-run` with `WINEESYNC=1`, `DXVK_STATE_CACHE_PATH`/`VKD3D_SHADER_CACHE_PATH`
  under the prefix, and native overrides for `d3d9`, `d3d10core`, `d3d11`,
  `dxgi`, `d3d12`, `d3d12core` in addition to the `mscoree`/`mshtml`
  suppression.

### Key behaviors observed and fixed

- **`steam-run` must be detected through symlinks.** `program_on_path` uses
  `Path::is_file()`, which follows symlinks. On NixOS `steam-run` is a symlink
  into the Nix store; a `symlink_metadata`-based check misses it and Wine then
  runs through the `stub-ld` loader, which aborts with "NixOS cannot run
  dynamically linked executables intended for generic linux environments".
- **Bootstrap handoff.** `TFTClient.exe` is a hand-off stub: it spawns
  `TFTClient-Win64-Shipping.exe` and exits while the shipping client keeps
  running and hosts the CEF frontend. Supervision checks `shipping_running`
  first; once the shipping client is observed, an exited bootstrap is a normal
  handoff, and a bootstrap that exits without ever producing a shipping client
  gets a 30 s grace period (`BOOTSTRAP_HANDOFF_GRACE`) before failing.
- **Readiness** requires all three signals - shipping process observed,
  `"loginState":"Authorized"`, and `ETFTFrontendState::Home` - never process
  creation alone.
- **`terminate_tree`** signals the bootstrap's process group with SIGTERM, then
  every process whose `/proc/*/environ` carries `WINEPREFIX=<managed prefix>`,
  drains up to 5 s, then SIGKILLs survivors and hands the child to a reaper
  thread. `wineserver -k` is deliberately not used: Wine hardcodes its server
  socket under `/tmp/.wine-<uid>/server-<dev>-<ino>`, and steam-run's
  `--tmpfs /tmp` makes that socket invisible to later invocations, so a
  cross-sandbox `wineserver -k` always fails.
- **NTFS data roots are unsupported for prefixes.** Wine cannot create the
  colon-containing `dosdevices/c:` entry on NTFS; the working root is on a
  native Linux filesystem.
- **`SPATULA_WINE_STDERR`** is a development-only diagnostic: when set, Wine
  stderr is written to that file; otherwise it goes to `Stdio::null()` (the
  validated recipe). Wine's `err:module`/`err:winediag`/`vkd3d-proton` lines
  were essential for diagnosing the payload issue. This historical bounded
  investigation does not authorize broad log inspection: production reads only
  fresh text needed for its allowlisted readiness signals, and agents/tests must
  not inspect or retain general Riot or Wine logs.

### Security boundaries

As with the earlier experiment, the managed run never logged Wine command
arguments (they can contain the one-use authorization material), did not
inspect or retain authenticated client data, and terminated only the process
tree it started. After handoff the launcher leaves the running TFT client under
user control.
