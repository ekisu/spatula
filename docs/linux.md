# Running Spatula on Linux

[Download and first launch](../README.md#linux-releases) · [Build from source](development.md)

## AppImage

The x86-64 AppImage is built on Ubuntu 24.04. It includes GTK 3, WebKitGTK 4.1
and the GLib TLS backend. Use a desktop with working Vulkan and OpenGL drivers.

### Check the download

Download `SHA256SUMS` and the AppImage from the **same** [release](https://github.com/ekisu/spatula/releases).
In the directory containing both files, run:

```sh
sha256sum -c SHA256SUMS
```

The filename should be followed by `OK`. If the check fails, download both files again before running the launcher.

### Sign-in window won’t open

The embedded browser uses X11 (XWayland on Wayland desktops). The bundled
WebKit helpers need unprivileged user namespaces and read-only OverlayFS mounts.
On Ubuntu desktops where AppArmor restricts these namespaces, Spatula uses
the system WebKitGTK 4.1 stack for sign-in when available. Ubuntu Desktop
24.04.4 includes it by default. There is no need to disable AppArmor.

### FUSE is unavailable

From a directory containing just one Spatula AppImage, run:

```sh
./Spatula-*-x86_64.AppImage --appimage-extract-and-run
```

## Nix and NixOS

`nix run github:ekisu/spatula` builds the default branch. To use a specific release,
append its tag, for example `nix run github:ekisu/spatula/v0.1.0`.
On NixOS, add `steam-run` to your system packages so Spatula can run its managed Wine binaries.

### Install a prebuilt release

After the **Nix binary cache** workflow finishes, each release serves its own
signed cache. To install without compiling, run the following as a trusted Nix
user (or have your administrator configure the cache and public key):

```sh
tag=v0.1.0
nix profile add "github:ekisu/spatula/$tag" \
  --extra-substituters "https://github.com/ekisu/spatula/releases/download/$tag" \
  --extra-trusted-public-keys 'spatula.ekisu-1:+OpB1ERPX6G78NUWvLi3WEamUs2jju6bPtshKdQ+3QI=' \
  --max-jobs 0
```

Launch `spatula` from the terminal or your desktop application menu.
The cache settings apply only to this command. If the cache is still being
published, wait for the `.narinfo` and `.nar.zst` files to appear on the release.

## Game installation

- **Choosing a folder:** use a writable directory outside any existing Riot installation.
  Choose a native Linux filesystem such as ext4 or Btrfs. Wine needs filenames that NTFS cannot store.
- **Changing folders:** go to **Settings → Install folder → Change**. Spatula leaves the old files in place
  and does not copy them to the new location.
- **Wrong region:** select **Switch account** from the account menu. Live installations are tied to a region.
  If prompted, choose a separate folder for a different region.
- **Damaged files:** open the menu next to **Play** and select **Repair installation**.
- **Game won’t start:** check that `systemctl --user status` can reach your user session and
  `stat -fc %T /sys/fs/cgroup` prints `cgroup2fs`. Spatula uses both to manage the game process.

See [Wine and launch](runtime-and-launch.md) for details about the managed runtime.
