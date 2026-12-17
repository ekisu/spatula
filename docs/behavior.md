# Launcher Behavior

## Status

This document records current launcher behavior and the remaining product gates.
Doop canvas `Spatula` (canvas ID `pxD9AG-fZH`) is authoritative for
presentation. This document is authoritative for interaction, state ownership,
and privacy behavior. The trusted updater mechanics remain authoritative in
`docs/updater-internals.md`.

Persisted configuration, install folder selection, local and authenticated install
inspection, transactional reconciliation, embedded authorization, display-only
account identity, managed Linux Wine preparation, direct launch, readiness
supervision, Settings root replacement, transactional account switching, and
log out are implemented.
Desktop sign-in selects PBE or region-bound Live from the Riot account. There
is no manual channel selector.
This does not promote live evidence: Windows execution, clean-machine support,
repeatable interactive login/MFA, and broader release-transition acceptance
remain incomplete.

## State Ownership

| State | Location | Contract |
| --- | --- | --- |
| User preferences | OS configuration directory | Strict, versioned, non-sensitive data root, locale, selected channel, and optional Live region |
| Install state | `<root>/installs/{pbe,live}/.tft-launcher-state.json` | Track-pinned updater ownership, release, selection, and generation metadata |
| Verification cache | `<root>/verification{,-live}.sqlite3` | Channel-isolated disposable optimization; never a trust input |
| Bundle work set | `<root>/cache/` and `<root>/cache/live/` | Channel-isolated transient reconcile ranges and partials |
| Account presentation | `<root>/account.json` | Account id, game name, and tagline only; display/reuse across startup |
| Login profile | `<root>/auth-profile/` | Opaque browser-owned cookie/storage profile |
| Pending login profile | `<root>/auth-profile.pending/` | Opaque profile staged by account switching; discarded on cancel or failure |
| Previous login profile | `<root>/auth-profile.previous/` | Opaque parked profile kept only during promotion for rollback and cleanup |
| Client state | `<root>/client/` | Opaque private client state |
| Wine state | `<root>/wine/` | Managed runtime, strict runtime state, and opaque generated prefix |
| Authorization material | Memory only | One-use code, PKCE verifier, authorization key, and launch settings |
| UI/operation state | Memory only | Typed bootstrap, channel, operation, progress, dialog, and cancellation state |

`account.json`, `auth-profile/`, client state, and the Wine prefix are restricted
to the current OS user where supported and excluded from diagnostics, support
output, logs, backup, and migration. Switching accounts opens a fresh pending
profile so the login page is shown even when the active profile has a saved
session. Only after the new account is validated, including any region decision,
does the launcher promote the pending profile, replace `account.json` and saved
channel preferences, and delete the replaced profile. Cancellation, timeout, or
failure discards only the pending profile and leaves the active profile,
`account.json`, preferences, and running launcher runtime unchanged. Log out
deletes `account.json` and all active, pending, and parked browser profiles as
whole directories after browser use has ended, returning to the signed-out
screen while leaving game installs, preferences, client state, and the Wine
prefix intact. Startup recovers interrupted promotions without inspecting
profile contents. Changing storage never copies or deletes the profile or
account record at the old root.

The account presentation record is the only approved launcher-readable identity
persistence. It contains no access/refresh token, password, cookie, auth code, or
PKCE verifier. The identity flow checks callback target, state, expected issuer,
audience, nonce, and required claims, but currently decodes rather than
cryptographically verifies the ID-token signature. The record is display
metadata, not a credential or proof of account ownership.

The browser engine may persist its profile for login reuse. Launcher code locates
and deletes the profile as a whole and consults only `ssid` cookie presence to
choose initial window visibility; it never exports, serializes, selectively edits,
backs up, or migrates profile contents.

## Startup And Configuration

On Linux and Windows, opening Spatula normally asks an existing desktop
instance to restore its window, including from the tray. A successful handoff
keeps the current account and operation state without another authentication.
If Rune cannot reach the existing instance, startup proceeds normally. Tooling
invocations and explicit environment configurations run independently.

Normal desktop startup loads versioned preferences from the OS configuration
directory. On Linux the file is `$XDG_CONFIG_HOME/spatula/preferences.json`
(normally `~/.config/spatula/preferences.json`). Windows uses the roaming
application-data directory. Malformed, unsupported, inaccessible or unsafe
preferences produce an actionable error.

On first run, Spatula prepares the default data root and saves preferences
atomically. On Linux this is `$XDG_DATA_HOME/spatula` (normally
`~/.local/share/spatula`). The user confirms the install folder after
signing in and selecting **Install**. Folder validation checks absolute Unicode
paths, existing component types and links, Riot-tree conflicts, and bounded
write/rename/delete access off the UI thread.

Preferences schema 2 retains the last detected channel and optional Live
region for configuration compatibility; neither these values nor the cached
account presentation authorize a desktop operation. Sign-in must confirm the
account via Riot `userinfo` before the desktop inspects the release or enables
installation and play. `PBE1` routes to PBE; a supported regional platform
routes to Live. Missing, conflicting, and unsupported values block setup.
A different Live region cannot take over a region-pinned installation.

Explicit environment mode is a read-only configuration source for development
and bounded experiments. It requires
`SPATULA_CONFIGURATION_SOURCE=environment` and `SPATULA_DATA_ROOT`; optional
locale and development capability variables are resolved once into the same
immutable runtime configuration used by persisted mode. Settings cannot edit an
environment-controlled root.

Settings root replacement validates and prepares a new independent runtime before
saving. Active operations prevent replacement. Failure before persistence leaves
the old runtime intact; success activates a generation-isolated runtime and
requires account confirmation at the destination. No installation, cache, browser profile,
`account.json`, client state, or Wine prefix is migrated.

## Installation State

After desktop account confirmation, the launcher inspects local ownership,
resolves the remote target, and checks the matching installation. A locally recorded
version is display metadata, not proof that content is current. Only comparison
and verification against the authenticated target may publish current/healthy.

The home action follows typed state:

- absent: Install opens the folder dialog; confirmation installs the game without launching it;
- current and healthy: Play;
- outdated: Update, then launch;
- damaged: Repair, then launch;
- interrupted: Resume repair;
- foreign: Choose folder;
- inspection in progress: Checking;
- network failure with owned state: retain the installed version while current
  status remains unknown.

PBE and Live support the complete reconcile/authenticate/launch route. Desktop
launch obtains a fresh one-use authorization code after reconciliation and checks
the resulting browser session against the confirmed account and track before
starting the client.
One configured locale is used for trusted target selection and client settings;
unsupported locale selection fails closed.

`Ensure`, `Repair`, and `Run` share one transactional reconcile engine.
Explicit Verify uses deep content verification. After reconciliation, `Run`
checks that the installation is current before preparing the runtime,
authorizing, launching, and supervising the client. Authorization rejection
is retried once with fresh one-use material.

## Authentication And Account Display

The embedded login runs in a dedicated subprocess and starts hidden. Missing
`ssid` reveals it immediately; a usable session redirects to the intercepted
callback without showing a window; a stale session reveals the window when Riot
renders the login page. Callback and page-load events drive this decision, not a
timer.

Launch authorization uses `teamfighttactics-client`, an authorization code, and
S256 PKCE. Desktop sign-in uses the `lol` identity flow and holds its access
token only in memory for the bounded Riot `userinfo` request. Its `sub` must
equal the ID-token subject; the platform claims must agree when both are
present. Successful desktop account setup refreshes the display-only
`account.json` and keeps the confirmed account and track in memory.

After launch authorization closes its browser, the desktop checks the resulting
session without prompting again. If it cannot confirm the same account and
track, the code is discarded and the user can sign in again. Tokens and raw
responses are never persisted.

The hidden-profile callback/window behavior is automated offline and was observed
live in bounded hidden/reveal runs. Separately, one managed launcher run was
observed reaching the shipping-process, Authorized, and Home readiness boundary.
That managed observation shows the client accepted launch authorization in that
run; it does not establish repeatable ordinary login, MFA, identity accuracy, or
cryptographic identity validation.

## Runtime And Client Handoff

On Linux, `Run` overlaps bounded Wine release discovery/acquisition with game
target resolution and reconciliation, then initializes the prefix and installs byte-verified
DXVK/VKD3D payloads. A missing runtime may be installed atomically. A runtime
classified `UpdateAvailable` or `Invalid` is currently refused: automatic runtime
replacement, prefix migration/recreation, repair, rollback, and runtime
generations remain future work. Windows uses native launch and must not create
Wine state.

Startup supervision hands off responsibility as soon as the operation-owned
shipping process is running. It does not wait for authorization, frontend, or
active-game log signals and does not read client logs. This is deliberately a
process handoff, not a claim that the frontend or game is ready. Until shipping
appears, bootstrap exit receives a bounded grace period and timeout or
cancellation still cleans up the owned process tree. Agents and tests must not
inspect or retain Riot/Wine logs, private client state, process arguments, or
authenticated traffic.

## Remaining Work

- Validate native Windows install, authorization, launch, and cleanup.
- Repeat the managed Linux authorization-to-Home run and exercise ordinary login
  and MFA through the embedded surface before promoting evidence beyond observed.
- Validate supported clean-machine host prerequisites and packaging.
- Retain a signed old-to-new PBE transition and broaden full-size crash injection.
- Design safe managed Wine runtime replacement before accepting
  `UpdateAvailable`; never open an existing prefix with a different runtime by
  default.
- Add cross-process browser-profile leasing or stronger orphan cleanup only if
  multi-instance support or observed failures justify the complexity.

Offline tests must remain independent of Riot services, accounts, installed
clients, and mutable Wine prefixes. Live checks remain explicit, opt-in,
cancellable, bounded, scoped to processes they start, and honest about the
evidence labels `hypothesis`, `observed`, `reproduced`, and `automated`.
