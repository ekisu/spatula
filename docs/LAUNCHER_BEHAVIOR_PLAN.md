# Launcher Behavior

## Status

This document records current launcher behavior and the remaining product gates.
Penpot file `Spatula` (file ID `6f06cb60-262a-804c-8008-6b0ab3f27209`) is
authoritative for presentation. This document is authoritative for interaction,
state ownership, and privacy behavior. The trusted updater mechanics remain
authoritative in `docs/updater-internals.md`.

Persisted configuration, storage onboarding, local and authenticated install
inspection, transactional reconciliation, embedded authorization, display-only
account identity, managed Linux Wine preparation, direct launch, readiness
supervision, Settings root replacement, and clear-sign-in-data are implemented.
Account-derived Live-region confirmation and isolated Live install management
are also implemented, including region-bound Live launch.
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
| Client state | `<root>/client/` | Opaque private client state |
| Wine state | `<root>/wine/` | Managed runtime, strict runtime state, and opaque generated prefix |
| Authorization material | Memory only | One-use code, PKCE verifier, authorization key, and launch settings |
| UI/operation state | Memory only | Typed bootstrap, channel, operation, progress, dialog, and cancellation state |

`account.json`, `auth-profile/`, client state, and the Wine prefix are restricted
to the current OS user where supported and excluded from diagnostics, support
output, logs, backup, and migration. Clear sign-in data deletes both
`account.json` and the complete browser profile after browser use has ended.
Changing storage never copies or deletes either item at the old root.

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

Normal desktop startup loads strict schema-versioned preferences from the OS
configuration directory. Missing preferences enter storage onboarding; malformed,
unsupported, inaccessible, or unsafe preferences enter an actionable error state.
The launcher does not replace bootstrap failure with an empty operation service.

Onboarding validates an absolute Unicode data root, existing component types and
links, Riot-tree conflicts, and bounded write/rename/delete access off the UI
thread. Finishing setup saves preferences atomically and enters the home screen;
it does not install, authenticate, or launch automatically.

Preferences schema 2 persists the selected channel and optional Live region;
schema 1 migrates to PBE. Live without a supported region is malformed. A
persisted Live selection is inspectable at startup but must be reconfirmed from
the authenticated account once per desktop process before install, update, or
repair.

Explicit environment mode is a read-only configuration source for CLI,
development, and bounded experiments. It requires
`SPATULA_CONFIGURATION_SOURCE=environment` and `SPATULA_DATA_ROOT`; optional
locale and development capability variables are resolved once into the same
immutable runtime configuration used by persisted mode. Settings cannot edit an
environment-controlled root.

Settings root replacement validates and prepares a new independent runtime before
saving. Active operations prevent replacement. Failure before persistence leaves
the old runtime intact; success activates a generation-isolated runtime and starts
inspection of the destination. No installation, cache, browser profile,
`account.json`, client state, or Wine prefix is migrated.

## Installation State

Startup first performs local-only inspection of launcher ownership state, then an
authenticated remote target resolution and health inspection. A locally recorded
version is display metadata, not proof that content is current. Only comparison
and verification against the authenticated target may publish current/healthy.

The home action follows typed state:

- absent: Install and play;
- current and healthy: Play;
- outdated: Update and play;
- damaged: Repair and play or actionable recovery;
- interrupted, foreign, or untrusted: blocked with specific guidance;
- inspection in progress: Checking;
- network failure with owned state: retain the installed version while current
  status remains unknown.

PBE and Live support the complete reconcile/authenticate/launch route. Live
install, update, verify, repair, and launch require account confirmation and use
region-bound RiotGamesApi settings. CLI Live operations also require an explicit
`--region` and refuse it unless a fresh authenticated account probe returns the
same region.
One configured locale is used for trusted target selection and client settings;
unsupported locale selection fails closed.

`Ensure`, `Repair`, and `Update` are intents over one transactional reconcile
engine. Explicit Verify uses deep content verification. `Run` resolves and
reconciles the current target, prepares runtime, authorizes, launches, and
supervises. `Launch` requires an already-current install. Authorization rejection
is retried once with fresh one-use material.

## Authentication And Account Display

The embedded login runs in a dedicated subprocess and starts hidden. Missing
`ssid` reveals it immediately; a usable session redirects to the intercepted
callback without showing a window; a stale session reveals the window when Riot
renders the login page. Callback and page-load events drive this decision, not a
timer.

Launch authorization uses `teamfighttactics-client`, an authorization code, and
S256 PKCE. The separate display identity read uses the dedicated profile and the
`lol` implicit-flow claims only to obtain account id, game name, and tagline.
After launch authorization closes its browser, this optional presentation flow
overlaps client startup. It is joined before retrying authorization or completing
the operation, so browser-profile use stays exclusive and failures remain
non-fatal. Sign In still finishes the identity read before completing.
Successful identity reads refresh `account.json`; startup may display the stored
record before another auth operation runs. Profile existence alone never means an
account is connected.

Live setup additionally uses the implicit flow's access token only in memory for
the bounded Riot `userinfo` request. Its `sub` must equal the validated ID-token
subject and its active platform must agree with the ID-token platform. Only then
is a supported region presented for confirmation and `account.json` refreshed;
tokens and raw responses are never persisted.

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
