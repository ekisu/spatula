# Embedded Webview Authentication Findings

## Question

Could Spatula avoid the privileged `http://localhost/redirect` listener by
opening Riot authentication in an embedded webview and intercepting the
redirect, similar to AGGL?

## Conclusion

The redirect-interception mechanism works. Project review selected embedded
authentication as the product direction despite the native OAuth standard's
recommendation against it, primarily to avoid a privileged port-80 listener.

- **Automated offline:** Wry 0.55.1 on Linux/X11 invoked its navigation policy
  handler for a synthetic callback and, when the handler rejected navigation,
  made no connection to the canary loopback listener.
- **Automated offline:** The positive control allowed the same navigation and
  the canary observed the connection. This establishes that the blocked result
  was caused by navigation policy rather than a broken test page or listener.
- **Source-verified:** AGGL uses a page-load callback, not navigation policy, so
  AGGL does not establish pre-network interception. It also uses Riot's `lol`
  client and an implicit token flow rather than `teamfighttactics-client` with
  authorization code and S256 PKCE.
- **Standards constraint:** RFC 8252 (BCP 212) requires native OAuth clients to
  use an external user-agent and says they must not use embedded user-agents.
  The host application can inspect credentials, page content, cookies, and
  broader authentication state.
- **Architecture constraint:** The launcher runs on a winit window that is
  compatible with a Wry child on Windows and Linux/X11. Wry 0.55.1 cannot attach
  a child webview to the main window on Linux/Wayland, and the main application
  does not expose the event-loop lifecycle needed to integrate WebKitGTK
  cleanly.

Spatula pursues a dedicated embedded login surface with a persistent,
browser-engine-owned profile for login reuse. Launcher code may locate and
delete the profile as a whole, and it reads one piece of decision data from it:
whether a Riot session cookie (`ssid`) is present for `auth.riotgames.com`.
That presence check drives whether the login window is shown (see "Login window
visibility" below). Cookie contents are never persisted, exported, copied, or
edited by launcher code. This knowingly trades standards conformance and
additional credential-bearing local state for an unprivileged callback
interception path and cross-launch login reuse. This callback/window evidence is
separate from the later observed managed run that reached the client's Authorized
and Home signals.

The profile is isolated from launcher configuration, updater state, diagnostics,
support archives, backup, and migration. A clear-sign-in-data action destroys
the entire profile after browser processes release it. This design does not
claim that WebKitGTK encrypts its profile at rest; on Linux, OS-user file
permissions are part of the accepted local-security trade-off.

The approved account presentation feature is separate from the opaque profile.
The dedicated auth flow may read account id (`sub`), game name, and tagline and
persist exactly those fields in `<data-root>/account.json` for display across
launcher startup. That current-user-only record is deleted with Clear sign-in
data and excluded from diagnostics, support output, logs, backup, and migration.
It may not contain access/refresh tokens, passwords, cookies, auth codes, or PKCE
verifiers. The current implementation checks issuer, audience, nonce, and required
claims but does not cryptographically verify the ID-token signature; it must not
be presented as validated proof of account ownership.

## Login window visibility

The broker subprocess creates its login window hidden and reveals it only when
the user actually has to authenticate:

1. On start it reads the persistent profile's cookies for
   `https://auth.riotgames.com` (Wry's `cookies_for_url`). If the Riot SSO
   session cookie `ssid` is absent, the window is revealed immediately: a fresh
   profile always needs interactive login.
2. If `ssid` is present, the window stays hidden. A usable session makes
   `auth.riotgames.com/authorize` redirect straight to the
   `http://localhost/redirect` callback, which the navigation policy handler
   intercepts before any page finishes loading. The flow completes with no
   window ever appearing.
3. If the stored `ssid` is stale or revoked, Riot renders the login form instead
   of redirecting. The webview's page-load-completed event then reveals the
   window so the user can sign in again.

The reveal decision is event-driven, not timer-based: an auto-login never
finishes a content page load, while a rendered login form always does. No
fallback depends on a wall clock.

## Probe

The retained probe is in `research/webview-redirect-probe`. It uses:

- Wry 0.55.1, matching the version pinned by the launcher.
- Winit 0.30.13 for a small standalone event loop.
- An incognito webview, because this probe tests interception and window
  visibility rather than login reuse.
- Synthetic `code` and `state` values only.
- A random unprivileged IPv4 loopback port.
- A bounded five-second run.

It runs four cases. The first two check callback interception:

- `block` (default) - a callback navigation is rejected by the navigation
  handler before the webview connects.
- `allow` - the positive control lets the same navigation through.

The last two check the hidden-window visibility decision:

- `hidden-auto` - a hidden webview is server-redirected to the callback. It must
  stay hidden: callback observed, no connection to the callback address, and no
  page-load reveal.
- `hidden-login` - a hidden webview loads a static login page. It must reveal
  itself when that page finishes loading: page-load reveal fired, no callback.

The interception runs produced:

```text
mode=block callback_observed=true connection_observed=false result=pass
mode=allow callback_observed=true connection_observed=true result=pass
```

The hidden-window runs produced:

```text
mode=hidden-auto callback_observed=true connection_observed=false reveal_called=false result=pass
mode=hidden-login callback_observed=false connection_observed=false reveal_called=true result=pass
```

An X11 inspection confirmed that `hidden-auto` never maps a window while
`hidden-login` maps one after the reveal. This validates Wry/WebKitGTK
navigation cancellation and the page-load-driven reveal on the tested Linux/X11
path. It does not validate port 80 specifically, but the policy decision occurs
on the complete destination URL before WebKitGTK chooses whether to use the
request. Port choice does not alter that callback boundary.

## Why AGGL Is Not Validation

AGGL's tracked login implementation in `src/pages/login.rs`:

- Requests `client_id=lol` with `response_type=token id_token`.
- Uses no PKCE and no OAuth state.
- Handles `with_on_page_load_handler`, which runs after navigation has begun.
- Accepts any parsed URL whose host is `localhost`, rather than the exact
  redirect URI.
- Prints the token-bearing callback URL.
- Copies webview cookies and persists tokens and cookies as plaintext.

It demonstrates that a Riot page and redirect URL can appear in Wry for a
different client flow. None of its credential handling should be carried into
Spatula.

## Native Renderer Constraints

The launcher window is a winit window whose raw-window-handle implementation is
accepted by Wry's `build_as_child` API, so a child webview could coexist with
the GPU-rendered surface on supported platforms.

That compatibility is not uniformly portable:

- Windows can host a Wry/WebView2 child.
- Linux/X11 can host a Wry/WebKitGTK child, with manual bounds and GTK event-loop
  pumping.
- Linux/Wayland cannot use Wry's raw-window child path. Wry requires a GTK
  container, which the main winit window does not expose.
- The main application offers no public `about_to_wait` or custom
  application-handler hook. The probe owns its event loop; production code
  would require a framework extension, wrapper, or separate process/window.

These costs require a platform-owned login surface rather than coupling Wry to
the main application window. Spatula runs the embedded login in a re-executed
subprocess with its own winit event loop, keeping the launcher UI framework
independent of the browser host.

## Live Test Status

The live window-visibility behavior was validated on the Linux test host with
bounded, opt-in runs:

- **Hidden path:** the broker child pointed at the production profile's
  persistent session. The window never appeared; the navigation handler captured
  the `http://localhost/redirect` callback and the child exited successfully.
- **Reveal path:** the broker child pointed at a disposable fresh profile. The
  window appeared immediately (the `ssid` presence check revealed it), and the
  run was terminated after confirming the window.

The one-use authorization code from the live hidden-path run was observed but
not persisted, printed, or retained. This run validates hidden-profile callback
interception and visibility only. Separately, a managed launcher run was observed
reaching the shipping-process, Authorized, and Home readiness boundary, showing
that TFTClient accepted launch authorization in that run. The complete ordinary
login/MFA experience and repeatability remain explicit live acceptance
requirements.

No credential or cookie contents, account data, authenticated traffic, Riot
logs, or installed-client private state were read or retained during this
validation. The only profile data consulted was the presence of the Riot session
cookie used to decide window visibility; the one-use callback code was observed
and discarded.

## References

- RFC 8252, especially sections 4, 6, and 8.12:
  <https://www.rfc-editor.org/rfc/rfc8252>
- `docs/linux-wine-launch-findings.md`
- `docs/STRUCTURE.md`
- `research/webview-redirect-probe/README.md`
