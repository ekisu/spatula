#!/usr/bin/env bash
# Run from the repository root on Ubuntu 24.04.
set -euo pipefail

version=${1:?expected a version}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
app=$work/AppDir
image="Spatula-$version-x86_64.AppImage"

# Use an executable-local search path so host programs never inherit our libraries.
SPATULA_APPIMAGE=1 cargo rustc --locked --release --bin spatula -- \
  -C "link-arg=-Wl,--disable-new-dtags,-rpath,\$ORIGIN/../lib"
install -Dm755 target/release/spatula "$app/usr/bin/spatula"
bash packaging/bundle-webkit.sh "$app/usr" "$work"
install -Dm644 packaging/spatula.desktop "$app/usr/share/applications/spatula.desktop"
install -Dm644 assets/spatula-mark.svg "$app/usr/share/icons/hicolor/scalable/apps/spatula.svg"
install -Dm644 LICENSE "$app/usr/share/licenses/spatula/LICENSE"
install -Dm644 assets/PlusJakartaSans-OFL.txt "$app/usr/share/licenses/spatula/PlusJakartaSans-OFL.txt"
ln -s usr/bin/spatula "$app/AppRun"
ln -s usr/share/applications/spatula.desktop "$app/spatula.desktop"
ln -s usr/share/icons/hicolor/scalable/apps/spatula.svg "$app/spatula.svg"
ln -s spatula.svg "$app/.DirIcon"
desktop-file-validate "$app/spatula.desktop"

curl -fsSL --retry 3 -o "$work/runtime" \
  https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64
echo "2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d  $work/runtime" | sha256sum -c -
mksquashfs "$app" "$work/root.squashfs" -noappend -all-root -comp zstd
mkdir -p dist
cat "$work/runtime" "$work/root.squashfs" > "dist/$image"
chmod +x "dist/$image"
cd dist
"./$image" --appimage-extract-and-run --help | grep -i '^usage:'
sha256sum "$image" > SHA256SUMS
