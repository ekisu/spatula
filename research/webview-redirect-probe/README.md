# Webview Redirect Probe

This isolated probe checks a narrow claim about Wry's navigation policy and
load events:

1. Whether the navigation handler can reject a callback navigation before the
   webview connects to the callback address (block/allow modes).
2. Whether a hidden webview that gets server-redirected to the callback stays
   hidden without revealing its window (`--hidden-auto`), and whether a hidden
   webview that loads a login page reveals its window only once that page
   finishes loading (`--hidden-login`).

The probe uses only synthetic values and a random unprivileged loopback port.
It creates an incognito webview and retains no cookies, credentials,
authorization codes, URLs, or browser data. It does not contact Riot services.

Run each case from the repository root:

```text
devenv shell -- nix-shell research/webview-redirect-probe/shell.nix --run \
  'env -u WAYLAND_DISPLAY GDK_BACKEND=x11 cargo run --manifest-path research/webview-redirect-probe/Cargo.toml'
devenv shell -- nix-shell research/webview-redirect-probe/shell.nix --run \
  'env -u WAYLAND_DISPLAY GDK_BACKEND=x11 cargo run --manifest-path research/webview-redirect-probe/Cargo.toml -- --allow'
devenv shell -- nix-shell research/webview-redirect-probe/shell.nix --run \
  'env -u WAYLAND_DISPLAY GDK_BACKEND=x11 cargo run --manifest-path research/webview-redirect-probe/Cargo.toml -- --hidden-auto'
devenv shell -- nix-shell research/webview-redirect-probe/shell.nix --run \
  'env -u WAYLAND_DISPLAY GDK_BACKEND=x11 cargo run --manifest-path research/webview-redirect-probe/Cargo.toml -- --hidden-login'
```

The blocked case passes only when the navigation handler observes the callback
and the canary listener observes no connection. The allowed positive control
passes only when both are observed.

The `--hidden-auto` case passes only when the callback is observed, no
connection reaches the callback address, and no page-load reveal fired — the
window stays hidden for the whole auto-login redirect. The `--hidden-login`
case passes only when the page-load reveal fired and no callback was observed;
it keeps the window mapped for the probe timeout so an X11 inspection can
confirm the window actually appeared.

On Linux this probe deliberately selects X11/XWayland. Wry 0.55.1 cannot attach
a child webview to a raw Wayland window, and its WebKitGTK event loop must be
pumped alongside winit.

Passing this probe does not establish that an embedded user-agent is suitable
for OAuth, that Riot permits one for `teamfighttactics-client`, or that the
authorization code and PKCE verifier work when handed to TFTClient.
