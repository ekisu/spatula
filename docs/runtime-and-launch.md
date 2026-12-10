# Runtime And Launch

Operational reference for the managed Linux Wine runtime, direct `TFTClient.exe`
launch, compatibility boundaries, startup supervision, and the opt-in Windows
client-config proxy test feature. Historical investigation logs remain in Git
history.

## Managed Linux Wine Runtime

- **Acquisition (`src/runtime.rs`)**: resolves the approved
  `teamfight-tactics-nix` GitHub latest release into one `.tar.gz` archive and
  one `.sha256` checksum, downloads through a bounded HTTP source, verifies
  expected size and SHA-256 digest, stages safely (rejecting traversal,
  external links, special files, duplicates, and oversized entries), validates
  `bin/wine` and `bin/wineserver`, and writes `.runtime-state.json` only after
  promotion.
- **No automatic migration**: never open an existing prefix with a different
  Wine build because Wine may migrate it in place. `UpdateAvailable` and
  `Invalid` runtimes are currently refused.
- **NixOS sandbox**: Wine runs inside `steam-run`. Presence detection must
  follow symlinks (`Path::is_file`, not `symlink_metadata`), otherwise Wine
  falls back to `stub-ld` and aborts.
- **Filesystem requirement**: prefixes require a native Linux filesystem; NTFS
  roots cannot create Wine's `dosdevices/c:` entry.

## Prefix Provisioning And Launch Environment

Prefix initialization runs `wineboot -u` inside `steam-run` with
`WINEDEBUG=-all` and `WINEDLLOVERRIDES=mscoree,mshtml=`.

`RuntimeManager::ensure_prefix` installs the runtime's bundled graphics DLLs
byte-verified (comparing length and full content, recopying missing or
mismatched copies):

| Prefix destination | Bundled payload |
| --- | --- |
| `drive_c/windows/system32` | `share/dxvk/x64/{d3d9,d3d10core,d3d11,dxgi}.dll` |
| `drive_c/windows/system32` | `share/vkd3d-proton/x64/{d3d12,d3d12core}.dll` |
| `drive_c/windows/syswow64` | `share/dxvk/x32/{d3d9,d3d10core,d3d11,dxgi}.dll` |

Direct client launches (`src/platform/linux.rs`) run `TFTClient.exe` under
`steam-run` with:

```text
WINEPREFIX=<managed-prefix>
WINEDEBUG=-all
WINEESYNC=1
DXVK_STATE_CACHE_PATH=<managed-prefix>/dxvk-cache
VKD3D_SHADER_CACHE_PATH=<managed-prefix>/vkd3d-cache
WINEDLLOVERRIDES=mscoree,mshtml=;d3d9,d3d10core,d3d11,dxgi,d3d12,d3d12core=n
```

Wine stderr defaults to `/dev/null`. `SPATULA_WINE_STDERR` is a
development-only redirect; production supervision does not read Riot or Wine
logs, and launch arguments must never be logged because they carry one-use
authorization material.

## Linux Compatibility Boundaries

Two narrow Linux/Wine-only compatibility settings are applied when starting
`TFTClient.exe`:

1. **Keypair attestation (`ActiveBypass`)**: adds
   `{"keypair":{"enabled":true,"rollout_percentage":100,"attestation":{"bypass":true}}}`
   to the encoded `-riotgamesapi-settings` document. Native Windows omits this
   object and keeps client defaults.
2. **Loopback Client Config proxy (`src/client/config_proxy.rs`)**: a
   dedicated subprocess bound only to `127.0.0.1` and pinned to
   `https://clientconfig.rpg.riotgames.com` without redirects. Before launch,
   Spatula resets launcher-owned RiotGamesApi persistence so cached policy
   cannot bypass the route. Public responses pass through unchanged; only a TFT
   player response matching the selected PBE or Live channel sets these four
   Boolean keys to `false`:

   ```text
   tft.client_settings.vanguard.required
   tft.client_settings.vanguard.netrequired
   lol.client_settings.vanguard.enabled
   lol.client_settings.vanguard.enabled_embedded
   ```

   The proxy never logs headers, query values, or bodies (starting before normal
   logger initialization), fails closed on unexpected responses or non-Boolean
   values, holds a cross-process launch lease, survives launcher handoff, and
   exits as soon as the session scope (below) is empty. After the game exits or
   is stopped, the launcher stays in `Stopping…` until the prefix is idle and
   the lease is free (bounded at 20 s), so an immediate relaunch does not hit a
   process conflict. Do not reintroduce
   public Client Config rewrites or Vanguard emulation.

## Startup Supervision And Handoff

`TFTClient.exe` is a bootstrap stub that spawns `TFTClient-Win64-Shipping.exe`
and exits.

- Supervision transfers responsibility immediately once the operation-owned
  shipping process is detected (`Client running`). On Linux this requires the
  exact shipping executable as `argv[0]` in the managed prefix; on Windows it
  uses membership in the operation's job object.
- Handoff is a process-ownership boundary only — it does not assert
  authorization, frontend readiness, or game readiness.
- If the bootstrap exits before a shipping process appears, supervision waits a
  30 s grace period (`BOOTSTRAP_HANDOFF_GRACE`) before failing.
- Before handoff, timeout, cancellation, or failure terminates only the
  operation-owned process tree (`SIGTERM`, 5 s drain, then `SIGKILL`).

### Linux Session Scope

Wine moves the shipping client, its CEF helpers, and wineserver out of the
bootstrap's process group and session, so a process group cannot describe the
game. On Linux the launch therefore runs inside a transient systemd user scope:

```text
systemd-run --user --scope --quiet --collect --slice=app.slice \
  --unit=spatula-tft-<sha256(prefix)[..8]>.scope -- [steam-run] <wine> TFTClient.exe …
```

- `--scope` registers its own PID before `exec`, so every descendant, including
  daemonized or `setsid` ones, stays in the scope's cgroup v2.
- The unit name is derived from the managed prefix, so systemd refuses a second
  concurrent session for that prefix; an empty scope is garbage-collected.
- `cgroup.events` (`populated`) is the session's liveness: it drives the
  client-config proxy's exit, the UI's `Stopping…` drain, and launch conflicts.
  `Stop` and pre-handoff cleanup signal `cgroup.procs` and finish with
  `cgroup.kill`. `wineserver -k` is not used because `steam-run`'s private
  `/tmp` hides the server socket from other invocations.
- A systemd user manager on a cgroup v2 host is required. Without it the launch
  fails with `session_tracking_unavailable`; there is no fallback.
- The `WINEPREFIX` scan of `/proc/*/environ` remains only as a pre-launch guard
  against processes the launcher did not start in the scope (for example a
  lingering `wineboot` from prefix preparation). It never stops processes.

## Opt-In Windows Client-Config Proxy

Build with `--features windows-client-config-proxy` (off by default) to reuse
the same four-key player-policy proxy on native Windows for testing. Upstream
HTTPS checks, routing, limits, and Windows platform-default keypair settings
remain unchanged.

- The helper holds the shared launch lease, rejects reparse paths before cache
  reset, watches exact bootstrap/shipping images in the managed PBE and Live
  roots, survives handoff, and never owns or kills the game. Uncertain image
  queries keep the listener/lease alive.
- Before testing, provision the dedicated client directory with an inherited
  ACL restricted to the test user, `SYSTEM`, and administrators (current
  Windows config helpers do not enforce this ACL). Do not point tests at
  unrelated profiles or log authenticated traffic.
