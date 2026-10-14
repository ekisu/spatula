# Opt-in Windows client-config proxy test

Build with `--features windows-client-config-proxy` to reuse the existing Linux
client-config proxy on native Windows. The feature is off by default. It changes
only the same four TFT player-policy keys; the upstream HTTPS checks, routing,
limits and Windows platform-default keypair settings stay unchanged.

The helper holds the shared client launch lease, rejects reparse paths before
cache reset and watches exact bootstrap/shipping images in the managed PBE and
Live installation roots. It survives launcher handoff. It never owns or kills
the game. Uncertain native image queries keep its listener/lease alive rather
than assuming the client has exited.

Before testing, provision the dedicated client directory with an inherited ACL
limited to the test user, SYSTEM and administrators. Current Windows config
helpers do not enforce that ACL. Do not point this test at unrelated profiles or
installations. Do not log authenticated proxy requests or responses.

## Native comparison, 2026-10-13

- Windows 10 19045 / Intel HD5500. Official Vanguard uninstall completed and the
  machine rebooted; both services and the driver were absent.
- Same signed TFT shipping SHA256:
  `3beec201b8f0858814984c8ba30d6700e9fa2f820f845f64173d493fb9002de7`.
- Original launcher: authenticated, rendered Home with blocking VAN-83.
- Opt-in proxy candidate: authenticated, rendered Home without that dialog;
  remained running for over ten minutes and a normal click opened Settings.
  No matchmaking or gameplay was tested.
- No keypair/attestation override, fake Vanguard status, TLS weakening, new
  policy keys, matchmaking or gameplay action was used.

Feature-on and default-off Windows builds passed. Windows proxy tests: 12 passed
including explicit privileged reparse test; settings tests: 6 passed. Linux
proxy/settings tests: 8/6 passed. Native offline helper checks confirmed HTTP405
for POST, exclusive lease contention and survival after its parent exited.

This is a native startup comparison, not a Wine fix or a promise that gameplay
works without Vanguard. The Wine startup goal remains unresolved. Disable the
feature or use the retained original launcher to return to the normal Windows
client-config route; preserve the original cache/ACL rollback separately.
