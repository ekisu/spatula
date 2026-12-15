#!/usr/bin/env bash
# Bundle the Ubuntu 24.04 WebKitGTK stack with its matching subprocesses.
set -euo pipefail
usr=${1:?expected AppDir/usr}
work=${2:?expected build directory}
lib=/usr/lib/x86_64-linux-gnu
helpers=$usr/webkit/lib/x86_64-linux-gnu/webkit2gtk-4.1

# Ubuntu 24.04's bwrap predates read-only overlays.
curl -fsSL --retry 3 -o "$work/bwrap.tar.xz" \
  https://github.com/containers/bubblewrap/releases/download/v0.13.1/bubblewrap-0.13.1.tar.xz
echo "0e85c8702248b8dd64144f594147553650cdd0e4c951690345faace79c217c4d  $work/bwrap.tar.xz" | sha256sum -c -
tar -xf "$work/bwrap.tar.xz" -C "$work"
meson setup "$work/build" "$work/bubblewrap-0.13.1" --buildtype=release \
  -Dtests=false -Dman=disabled -Dbash_completion=disabled -Dselinux=disabled
ninja -C "$work/build" bwrap
install -Dm644 "$work/bubblewrap-0.13.1/LICENSE" "$usr/share/licenses/bubblewrap/LICENSE"
install -Dm755 -t "$usr/webkit/bin" "$work/build/bwrap" /usr/bin/xdg-dbus-proxy
install -Dm755 -t "$helpers" "$lib"/webkit2gtk-4.1/WebKit*Process
cp -r "$lib/webkit2gtk-4.1/injected-bundle" "$helpers/"
install -Dm755 packaging/spatula-webkit "$usr/bin/spatula-webkit"
install -Dm644 "$lib/gio/modules/libgiognutls.so" "$usr/lib/gio/modules/libgiognutls.so"
install -Dm644 /etc/fonts/fonts.conf "$usr/share/fonts.conf"
install -Dm644 -t "$usr/share/glib-2.0/schemas" /usr/share/glib-2.0/schemas/gschemas.compiled

# Include transitive ELF dependencies and the libraries loaded at runtime.
# Keep glibc, the GPU stack and the driver's C++ runtime on the host.
extra=("$lib/libxkbcommon-x11.so.0" "$lib/libGLESv2.so.2")
ldd "$usr/bin/spatula" "$helpers"/WebKit*Process "$helpers"/injected-bundle/*.so \
  "$usr"/webkit/bin/* "$usr"/lib/gio/modules/*.so "${extra[@]}" > "$work/ldd"
if grep 'not found' "$work/ldd"; then exit 1; fi
{
  awk '/=> \// {print $3}' "$work/ldd"
  printf '%s\n' "${extra[@]}"
} | sort -u | while read -r path; do
  case "${path##*/}" in
    libc.so.*|libpthread.so.*|libm.so.*|libdl.so.*|librt.so.*|libresolv.so.*|\
    libstdc++.so.*|libgcc_s.so.*|libdrm.so.*|libgbm.so.*|libEGL.so.*|libGL.so.*|libGLX.so.*|libGLdispatch.so.*|\
    libwayland-client.so.*|libxcb.so.*|libX11.so.*) continue ;;
  esac
  cp -L "$path" "$usr/lib/"
  realpath "$path"
done > "$work/bundled"

# Include the distribution copyright notices alongside the bundled libraries.
realpath /usr/bin/xdg-dbus-proxy "$lib/gio/modules/libgiognutls.so" /etc/fonts/fonts.conf >> "$work/bundled"
xargs dpkg-query -S < "$work/bundled" | cut -d: -f1 | sort -u | while read -r package; do
  install -Dm644 "/usr/share/doc/$package/copyright" "$usr/share/licenses/$package/copyright"
done
