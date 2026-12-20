# Development

Prerequisites: Nix with flakes enabled and [devenv](https://devenv.sh/).

```bash
devenv shell
dev
```

Run the following commands inside the devenv shell. Use `nix build` and
`./result/bin/spatula` to check the release package from a checkout.

On Linux, `dev` defaults to the shell's pinned Mesa Vulkan, EGL, GLX, DRI, and GBM
drivers and disables implicit host Vulkan layers to avoid host/shell libc and
C++ runtime mismatches, including in the WebKitGTK login window. Explicit
`VK_DRIVER_FILES`, `__EGL_VENDOR_LIBRARY_FILENAMES`, `LIBGL_DRIVERS_PATH`,
`GBM_BACKENDS_PATH`, and `VK_LOADER_LAYERS_DISABLE` values override these defaults;
proprietary NVIDIA users should select their compatible NVIDIA drivers instead.

Run the complete local quality gate with:

```bash
check
```

Rust follows the nightly channel resolved by devenv. Rune is pinned to an
explicit Git revision in `Cargo.toml`; the app renders in Rune's native GPU
window rather than a system webview.

## Diagnostics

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

## Configuration

Development environments can opt into an explicit read-only adapter:

- `SPATULA_CONFIGURATION_SOURCE=environment`
- `SPATULA_DATA_ROOT`
- optional `SPATULA_LOCALE` (defaults to `en_US`)
- optional `SPATULA_EVIDENCE_LOG`

Legacy independent managed, cache, profile, and prefix roots are not read. In
environment mode Settings reports that configuration is externally controlled.
Missing or partial explicit configuration fails closed instead of creating an
empty operation service.

Multiple launcher instances may use separate `SPATULA_DATA_ROOT` directories
while reusing one managed installation parent with `SPATULA_INSTALL_ROOT`.
Keep each instance's authentication profile, client state, Wine prefix, and
launch lease separate; only the large `installs/` tree is intended to be shared.

See [launcher behavior](behavior.md) for storage, authentication and session details.

## Product boundaries

Spatula owns install, update, verify, repair, browser-login handoff, process
launch, startup supervision, and actionable status/errors. It does not emulate Riot
Client Services or LeagueClient, and it does not own parties, matchmaking, ready
checks, social features, game allocation, match startup, gameplay, or
post-frontend automation.

## Publishing a release

1. Set the package version in `Cargo.toml`, update `Cargo.lock` with
   `check-fast`, and commit both. Keep the Rust nightly in the release workflow,
   `flake.nix`, and `devenv.lock`'s `rust-overlay` input in sync. When updating
   Rune, refresh its source hash in `flake.nix` and remove `[patch.crates-io]`
   entries for any workspace vendor crates Rune has retired.
2. To rehearse, run **Actions → Linux release → Run workflow** on the desired
   branch. This runs offline tests, builds both packages and checks their
   `--help` output. Download the AppImage from the workflow artifacts for
   desktop testing. Manual runs never publish.
3. Push a tag matching the manifest version exactly (e.g. `v0.1.0` or
   `v0.2.0-rc.1`) on the release commit. The Nix job pushes the tested package to the public
   `spatula` Cachix cache with the cache-scoped `CACHIX_AUTH_TOKEN` repository
   secret. After the build and desktop checks pass, Actions
   creates a GitHub release with generated notes, the AppImage, SHA-256
   checksum and tagged Nix command. Versions with a suffix are prereleases.
   The publish job uses the built-in GitHub token with `contents: write`.

### Testing the AppImage

On Ubuntu 24.04 with the [release workflow](../.github/workflows/release.yml)
dependencies and nightly toolchain, run `bash packaging/appimage.sh 0.1.0`.
The script builds the binary with a relative library search path. Only the
browser subprocess uses a private mount namespace to expose bundled WebKitGTK
helpers at their fixed paths. On Ubuntu with AppArmor user namespace restrictions,
the wrapper first checks that the broker can run with the system libraries
and helpers. The browser's library settings do not propagate to Wine.
On Fedora the browser sees the system CA bundle at the path expected by
Ubuntu's GnuTLS. The mapping is read-only and private to the browser.

To repeat the release checks from the repository root:

```sh
docker run --rm -i -v "$PWD/dist:/dist:ro" ubuntu:24.04 \
  bash -s -- ubuntu < packaging/smoke-appimage.sh
docker run --rm -i -v "$PWD/dist:/dist:ro" registry.fedoraproject.org/fedora:44 \
  bash -s -- fedora < packaging/smoke-appimage.sh
```

Each check starts with a fresh container, installs a virtual display and
software graphics drivers, verifies GTK 3 and WebKitGTK are absent from
the system, and waits for a visible launcher window. This tests startup
without FUSE. It does not sign in or launch a game.

For a desktop check, boot the official Ubuntu Desktop or Fedora Workstation
Live image, run the executable AppImage directly, and choose **Sign in with
Riot**. Verify the username and password fields render over HTTPS, then close
the window. This caught namespace and certificate path issues that the
container checks missed. The form rendered on Ubuntu Desktop 24.04.4 and
Fedora Workstation 44 without installing extra packages.

## Reference

- [Architecture and vocabulary](../CONTEXT.md)
- [Launcher behavior and platform support](behavior.md)
- [Linux runtime and launch](runtime-and-launch.md)
- [Updater and verification](updater-internals.md)
- [Clean install benchmarks](benchmarks/optimizations.md) and [PBE update benchmarks](benchmarks/real-pbe-update.md)
