#!/usr/bin/env bash
set -euo pipefail

# GitHub release assets form a flat binary cache. Only ship the application;
# its runtime dependencies are already served by cache.nixos.org.
out=$1
cache=$2
hash=${out##*/}
hash=${hash%%-*}
mkdir -p "$cache"
key=$(mktemp)
trap 'rm -f "$key"' EXIT
printf '%s\n' "${SIGNING_KEY:?missing signing key}" > "$key"
unset SIGNING_KEY
nix store sign --key-file "$key" "$out"
sig=$(nix path-info --json "$out" | jq -er '.[].signatures[] | select(startswith("spatula.ekisu-1:"))')
printf 'StoreDir: /nix/store\n' > "$cache/nix-cache-info"
file="$cache/$hash.nar.zst"
nix-store --dump "$out" | zstd -q -o "$file"
refs=$(nix-store -q --references "$out" | sed 's|^/nix/store/||' | LC_ALL=C sort | paste -sd ' ')
cat > "$cache/$hash.narinfo" <<INFO
StorePath: $out
URL: $hash.nar.zst
Compression: zstd
FileHash: sha256:$(nix hash file --type sha256 --base32 "$file")
FileSize: $(stat -c %s "$file")
NarHash: $(nix-store -q --hash "$out")
NarSize: $(nix-store -q --size "$out")
References: $refs
Sig: $sig
INFO
