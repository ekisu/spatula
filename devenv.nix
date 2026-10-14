{ pkgs, ... }:

let
  # Reclaims the duplicated build/incremental variant dirs that the
  # cranelift + wild layout accumulates (every feature/profile/rustc
  # combination gets its own build/<pkg>/<hash>/ and incremental/<pkg>-<hash>/).
  # cargo-sweep cannot handle this layout: it only reads .fingerprint/ + deps/,
  # both absent here. Keeps the newest `SWEEP_KEEP` (default 2) variants per
  # package/target so recent builds stay warm.
  sweepScript = ''
    #!/usr/bin/env bash
    set -euo pipefail
    keep=''${SWEEP_KEEP:-2}
    dry=0
    [ "''${1:-}" = "--dry-run" ] && dry=1

    keep_newest() {
      local dir=$1 want=$2 is_dry=$3 mode=$4
      [ -d "$dir" ] || return 0
      find "$dir" -mindepth 1 -maxdepth 1 -type d -printf '%T@ %f\n' |
        sort -rn |
        while read -r _ name; do
          local key=$name
          if [ "$mode" = incremental ]; then
            key=''${name%-*}
          elif [ "$mode" = build ]; then
            key=$(basename "$dir")
          fi
          printf '%s\t%s\n' "$key" "$name"
        done |
        awk -v want="$want" '
          $1 != cur { cur = $1; c = 0 }
          { c++; if (c > want) print $2 }
        ' |
        while read -r name; do
          if [ "$is_dry" -eq 1 ]; then
            echo "would remove: $dir/$name"
          else
            echo "removing: $dir/$name"
            rm -rf "$dir/$name"
          fi
        done
    }

    for profile in debug release; do
      build_dir="target/$profile/build"
      if [ -d "$build_dir" ]; then
        for pkg in "$build_dir"/*/; do
          [ -d "$pkg" ] || continue
          keep_newest "$pkg" "$keep" "$dry" build
        done
      fi
      incremental_dir="target/$profile/incremental"
      [ -d "$incremental_dir" ] && keep_newest "$incremental_dir" "$keep" "$dry" incremental
    done
  '';
in
{
  languages.rust = {
    enable = true;
    channel = "nightly";
    components = [
      "cargo"
      "clippy"
      "rust-analyzer"
      "rust-src"
      "rustc"
      "rustfmt"
    ];
    cranelift = {
      enable = true;
      forceBuildScriptsLlvm = true;
      # SIMD-heavy crates (vello's AVX2 intrinsics are traps under cranelift).
      excludePackages = [ "fearless_simd" "vello_common" "vello_cpu" ];
    };
    wild.enable = true;
    # Parallelize the rustc frontend across 8 threads (nightly-only flag).
    rustflags = "-Zthreads=8";
  };

  packages = with pkgs; [
    cargo-binstall
    fontconfig
    glib-networking
    gsettings-desktop-schemas
    gtk3
    libxkbcommon
    mesa-demos
    openssl
    pkg-config
    vulkan-loader
    vulkan-tools
    webkitgtk_4_1
  ];

  env.OPENCODE_EXPERIMENTAL_CODE_MODE = "1";
  env.RUST_BACKTRACE = "1";
  env.LD_LIBRARY_PATH = "/run/opengl-driver/lib:${pkgs.lib.makeLibraryPath [ pkgs.libxkbcommon pkgs.vulkan-loader ]}";
  # WebKitGTK (wry) needs the GIO GnuTLS backend to load HTTPS pages.
  env.GIO_EXTRA_MODULES = pkgs.lib.concatMapStringsSep ":" (p: "${p}/lib/gio/modules") [
    pkgs.glib-networking
    pkgs.dconf.lib
    pkgs.gvfs
  ];

  scripts.dev.exec = ''
    ${pkgs.lib.optionalString pkgs.stdenv.isLinux ''
      # Keep Mesa and libc from the same nixpkgs revision. Host NixOS drivers
      # can require a newer libc than this reproducible development shell.
      if [ -z "''${VK_DRIVER_FILES:-}" ]; then
        drivers=( ${pkgs.mesa}/share/vulkan/icd.d/*.json )
        export VK_DRIVER_FILES=$(IFS=:; echo "''${drivers[*]}")
      fi
      # Host gaming overlays may also depend on a newer C++ runtime.
      export VK_LOADER_LAYERS_DISABLE="''${VK_LOADER_LAYERS_DISABLE:-~implicit~}"
      # WebKitGTK uses EGL/OpenGL, not the launcher's Vulkan renderer.
      # Keep its vendor library and DRI modules on the same Mesa/libc too.
      export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath [ pkgs.libglvnd ]}:''${LD_LIBRARY_PATH:-}"
      export __EGL_VENDOR_LIBRARY_FILENAMES="''${__EGL_VENDOR_LIBRARY_FILENAMES:-${pkgs.mesa}/share/glvnd/egl_vendor.d/50_mesa.json}"
      export LIBGL_DRIVERS_PATH="''${LIBGL_DRIVERS_PATH:-${pkgs.mesa}/lib/dri}"
      export GBM_BACKENDS_PATH="''${GBM_BACKENDS_PATH:-${pkgs.mesa}/lib/gbm}"
    ''}
    EGUI_INSPECTION=1 cargo run --features inspection -- "$@"
  '';

  scripts.check-fast.exec = ''
    cargo check --all-targets --features inspection
  '';

  scripts.lint.exec = ''
    cargo clippy --all-targets --features inspection -- -D warnings
  '';

  scripts.test-dev.exec = ''
    cargo test --features inspection && sweep
  '';

  scripts.sweep.exec = sweepScript;

  scripts.check.exec = ''
    set -euo pipefail
    cargo fmt --check
    cargo clippy --all-targets --features inspection -- -D warnings
    cargo test --features inspection
    sweep
  '';
}
