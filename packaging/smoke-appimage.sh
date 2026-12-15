#!/usr/bin/env bash
# Run in a fresh desktop test container, with no GTK 3 or WebKitGTK installed.
set -euo pipefail
[[ -f /.dockerenv && -d /dist ]] || { echo "Run inside the release test container" >&2; exit 2; }

case "$1" in
  ubuntu)
    export DEBIAN_FRONTEND=noninteractive
    apt-get update
    apt-get install -y --no-install-recommends xvfb xauth xdotool dbus-x11 \
      mesa-vulkan-drivers libvulkan1 libgl1-mesa-dri libgl1 libegl1 \
      fonts-dejavu-core ca-certificates xkb-data
    ;;
  fedora)
    dnf -y --setopt=install_weak_deps=False install xorg-x11-server-Xvfb xauth \
      xdotool dbus-x11 mesa-vulkan-drivers vulkan-loader mesa-dri-drivers \
      libglvnd-glx libglvnd-egl dejavu-sans-fonts xkeyboard-config
    ;;
  *) exit 2 ;;
esac

if ldconfig -p | grep -E 'lib(gtk-3|webkit2gtk-4\.1)\.so'; then
  echo "Unexpected host GTK or WebKit library" >&2
  exit 1
fi
image=(/dist/*.AppImage)
"${image[0]}" --appimage-extract-and-run --help | grep -i '^usage:'
# A real, visible window catches missing Vulkan and dynamically loaded X11 libs.
xvfb-run -a dbus-run-session -- bash -eu -s -- "${image[0]}" <<'CHECK'
  "$1" --appimage-extract-and-run &
  pid=$!
  trap "kill $pid 2>/dev/null || true" EXIT
  timeout 30 xdotool search --sync --onlyvisible --name Spatula getwindowgeometry
  kill -0 "$pid"
CHECK
