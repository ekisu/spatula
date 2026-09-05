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

The old `league-no-vgk` wrapper and its broad public Client Config rewrite were
not used and must not be reintroduced. A later, narrowly scoped player-policy
proxy is documented below.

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

## Linux keypair attestation compatibility

RiotGamesApi exposes a built-in `ActiveBypass` state for platforms where its
keypair attestation support check is unavailable. Spatula selects that state
only for Linux/Wine launches by adding this top-level object to the existing
encoded `-riotgamesapi-settings` document:

```json
{
  "keypair": {
    "enabled": true,
    "rollout_percentage": 100,
    "attestation": {"bypass": true}
  }
}
```

The setting is an internal platform policy, not a preference or environment
switch. Native Windows launches omit `keypair` and retain the client's default
attestation behavior. This path does not rewrite public Client Config responses
and does not implement or emulate TPM hardware, Vanguard, NCrypt persistence,
or a successful server-verified attestation. The encoded settings remain
secret because the same document carries the one-use authorization key; logs
and debug formatting must never expose it.

Unit coverage verifies the exact nested object, complete omission under the
default policy, host-platform selection, and existing secret redaction. A
bounded real-display PBE launch with Wine 11.15 on 2026-08-24 confirmed
`Attestation bypass configured`, `attestationState=ActiveBypass`,
`keypairSupported=true`, Authorized, Home, and the launcher's `Client ready`
signal. This proves selection and acceptance of the client's bypass state in
that run; it is not evidence of hardware-backed attestation.

## Linux player-policy compatibility

The keypair `ActiveBypass` is necessary but does not control TFT's later
Vanguard policy/UI path. Matched current-build investigation runs showed that
the old public-response changes, including installer dependency removal and
public Vanguard booleans, still produced `VAN-83`. Spatula therefore does not
carry those changes.

For Linux/Wine only, Spatula starts a dedicated loopback Client Config proxy
subprocess pinned to `https://clientconfig.rpg.riotgames.com`, places its URL in
the secret-bearing RiotGamesApi settings document, and resets launcher-owned
RiotGamesApi persistence before launch. The subprocess survives launcher
handoff, monitors only whether the managed Wine prefix still has processes, and
exits after the client closes. It holds a private cross-process launch lease for
that lifetime so two launchers cannot concurrently reset shared RiotGamesApi
persistence or start the same managed prefix. Public responses pass through
unchanged. Only a TFT player response matching the launcher's selected PBE or
Live channel may be changed, and only these Boolean keys are set to `false`:

```text
tft.client_settings.vanguard.required
tft.client_settings.vanguard.netrequired
lol.client_settings.vanguard.enabled
lol.client_settings.vanguard.enabled_embedded
```

The proxy forwards end-to-end request headers because authenticated player
requests require them, but it never logs headers, response bodies, query
values, or unrelated player configuration; the subprocess deliberately starts
before the normal logger is initialized. It binds only to `127.0.0.1`, uses the
fixed Riot HTTPS upstream without redirects, bounds response bodies, strips
conditional validators from transformed traffic, and fails closed when a
target response is unsuccessful, malformed, or contains an allowlisted key with
a non-Boolean type. Native Windows continues to use Riot's origin directly and
retains the client's default policy.

The investigation's build-5358213 run reached Authorized and Home without the
`VAN-83` modal and subsequently completed a working Normal match while this
four-key player profile and `ActiveBypass` were in force. This is compatibility
evidence for the current standalone TFT PBE client under Wine; it does not run
Vanguard, fabricate attestation, or weaken TLS verification.

A bounded region-confirmed Live BR1 run on 2026-08-28 first reproduced the
post-authorization startup stall while Live player responses passed through
unchanged. Selecting `live` as the proxy's exact patchline matcher then reached
the shipping process, Authorized, a visibly rendered frontend, and the Home
transition before launcher handoff. This is one observed Live-region run, not
evidence for every Live region or future client build.

On 2026-08-31, a later Live BR1 build reached the shipping process, Authorized,
and a visibly rendered lobby but emitted `Entering state
[ETFTFrontendState::Lobby` instead of a Home transition. The old Home-only gate
therefore timed out and terminated a successfully started client. Startup
supervision now accepts the exact Home or Lobby transition prefix as the third
readiness signal; shipping-process and fresh Authorized evidence remain required.

The same Live BR1 client later exposed a distinct active-game startup path. A
relaunch while a Normal match was still active emitted fresh Authorized and
`Reconnecting to GameId[` but no frontend-state transition, then entered the
board successfully. Supervision now accepts that exact value-redacted prefix as
the third readiness signal. A subsequent live reconnect returned `Client ready`
and handed off normally; shipping-process and fresh Authorized evidence remain
required, and stale pre-launch log content remains excluded by the start cursor.

## Live lobby CPU observation (2026-08-31)

A bounded profile of that Live BR1 lobby found that the client's selected
120 FPS limit, rather than one isolated runaway thread, drove most of its CPU
use. Over a 20-second `/proc` sample, the main game thread used 46.5% of one
core, two foreground workers used 23.8% and 22.0%, eight background workers
used 7.9-9.5% each, the render thread used 14.6%, and the RHI thread used
12.0%. The task workers woke roughly 2,700-8,800 times per second.

`perf` samples showed both real RADV command recording on the foreground and
background workers and Unreal's adaptive worker wait loop. The wait loop
accounted for 22-36% of each worker's samples: short gaps between recurring
render tasks caused workers to spin before parking, but the spin was not the
producer of the tasks. Minimizing the window reduced total client CPU only from
240.7% to 206.0%, and restoring the still-unfocused window returned it to
236.4%, so visibility did not make the lobby meaningfully idle.

Changing only TFT's supported in-game frame-rate limit from 120 to 60 in the
same lobby approximately halved the complete task/render pipeline. The main
thread fell to 23.0%, foreground workers to 13.1% and 12.2%, background workers
to 4.4-5.1% each, the render thread to 8.0%, and the RHI thread to 6.1%; worker
wake rates also approximately halved. Total client CPU was roughly 130-140%,
while 80 quarter-second GPU samples averaged 17.6% busy (8-29% range). A second
profile retained the same workload shape and found no separate lobby-only hot
spot hidden by the original cadence.

This is an `observed` single-machine A/B, not evidence that the launcher should
override a user's game-wide frame-rate preference. It does show that the high
120 FPS lobby load scales with TFT's own frame cadence and that the game's
supported 60 FPS setting is an effective mitigation on this host.

## Live normal-match CPU observation (2026-08-31)

A later bounded profile followed the same Live BR1 process into a normal match.
At the selected 60 FPS limit, a 20-second `/proc` sample measured 485.4% raw
process CPU. The primary game thread used 79.4% of one core, two foreground
workers used 48.9% and 47.0%, each of eight background workers used 22.5-24.7%,
the render and RHI threads used 23.6% and 20.4%, and the busiest VKD3D queue and
RHI submission threads used 14.5% and 11.2%. Worker wake rates reached roughly
4,200-9,200 voluntary switches per second. GPU busy averaged 29.5% over 80
quarter-second samples (19-41% range), so the GPU was not saturated.

Changing the supported in-game limit to 120 FPS and allowing it to settle did
not change this match workload: the corresponding sample measured 489.0% raw
CPU with effectively identical per-thread load, wake rates, GPU range, and
instruction count. Unlike the lobby A/B, the menu limit was therefore not the
governing constraint at that point in the match. The evidence does not
distinguish a CPU/task-dependency limit from another effective presentation
cadence.

Function-level sampling and PE unwind boundaries identified several parts of
the workload despite the stripped shipping executable:

- Unreal's worker spin-before-park function accounted for 17.3% of task-worker
  cycles, or about 9.6% of all non-layer client cycles. It consumed roughly 0.47
  core at the observed load but did not create the recurring tasks.
- Packed skeletal-pose extraction accounted for 12.0% of worker cycles and
  6.7% of all non-layer cycles. Its quantized track reads, SIMD shuffles,
  interpolation, and transform writes match the shipped ACL plugin and Unreal's
  ACL decompression path. Nearby animation sampling, curve/track lookup, and
  skeletal output helpers added more dispersed work.
- The Renderer/RenderCore PE region accounted for 10.6% of worker cycles, 29.4%
  of render/RHI cycles, and 9.4% overall. An embedded
  `RenderCore/Private/RenderingThread.cpp` reference independently anchors this
  address region. RADV and `d3d12core` leaf functions added 5.4% and 2.3%
  overall, including command recording performed from task workers.
- Per-thread hardware counters measured only 0.41-0.48 instructions per cycle
  on task workers, 0.28 on the primary game thread, and 0.36 on the render
  thread. Generic cache-miss ratios were approximately 28% on workers and
  42-44% on the game/render threads, while L1 data-load miss ratios were only
  6.2-7.7%. Frontend-stalled cycles measured 18-24% on workers, 31% on the game
  thread, 45% on the render thread, and 38% on RHI. The pipeline is consequently
  dominated by worker waits and a broad, branchy engine code footprint with
  deeper-cache actor, bone, curve, and render-state traversal, not just
  arithmetic inside the pose decoder.

Short phase-labelled samples measured 366.1% raw CPU in a carousel/transition,
381.0% in one combat interval, and 417.6% in one planning interval. Planning and
combat retained nearly the same function mix, and combat introduced no dominant
simulation-only function. The match baseline therefore tracks visible actor,
idle-animation, effect, UI, and render-state population more strongly than the
combat/planning distinction in these samples.

The Vulkan low-latency layer's timestamp-reaper thread was identified
separately and excluded from all function percentages above. It used about 25%
of one core in a later interval; in that interval the complete process measured
509.7% while the game-side total after excluding the three layer-owned threads
was 484.8%. A 12-second minimize control was inconclusive because XWayland kept
the game rendering: GPU busy remained 27.1% and the function mix did not change
materially. These are `observed` samples from one match and one machine, not a
claim about every board composition, round, client build, or platform.

## Unreal animation-control experiments (2026-08-31)

Debug-only, non-persisted launch profiles tested the compiled Unreal controls
through narrowly allowlisted `ExecCmds` arguments. `a.URO.ForceAnimRate 2`
reduced a 120 FPS lobby from approximately 241% to 139% raw CPU: background
workers fell from 7.9-9.5% each to 2.4-3.1%, foreground workers approximately
halved, and GPU busy averaged 13.4%. This demonstrates that some lobby skeletal
components opt into Update Rate Optimizations.

The same control did not reduce Normal-match work. A two-frame profile measured
410.7% game-side CPU in one planning interval, while packed pose extraction
remained 17.1% of worker samples. Raising the forced animation interval to ten
frames still left approximately 470% game-side CPU on a later board and packed
pose extraction at 15.5% of worker samples. The absence of a large CPU or pose
extraction response at ten frames is strong evidence that the sampled board
units do not enable URO.

Two other isolated profiles were also negative. `r.SkeletalMeshLODBias 1` left
packed pose extraction at 15.1% of worker samples and did not lower total work;
either the relevant units have no materially smaller authored bone LOD or the
bias affects only other mesh work. Enabling the Animation Budget Allocator with
a 1 ms budget left packed pose extraction at 16.1% of worker samples, indicating
that the sampled match components are not registered as budgeted skeletal mesh
components. Absolute process totals varied with board population and transient
shader precompilation, so the component-level conclusions rely on the unchanged
worker/function mix rather than cross-round totals.

These are `observed` results from one Live BR1 match and client build. They rule
out global launch-time URO, skeletal-LOD bias, and Animation Budget controls as
reliable match mitigations for this build. Enabling URO on board components,
using budgeted skeletal mesh components, visibility-based ticking, significance
policies, or adding authored bone LODs requires TFT's Unreal project and cannot
be safely retrofitted by the launcher.
