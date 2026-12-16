{ pkgs, ... }:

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
      # SIMD-heavy crates whose AVX2/PCLMUL intrinsics trap under cranelift.
      excludePackages = [ "crc32fast" ];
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

  env.SPATULA_WINE_SHELL = "${import ./packaging/wine-fhs.nix { inherit pkgs; }}/bin/spatula-wine";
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
      export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath [ pkgs.libglvnd pkgs.mesa ]}:''${LD_LIBRARY_PATH:-}"
      export __EGL_VENDOR_LIBRARY_FILENAMES="''${__EGL_VENDOR_LIBRARY_FILENAMES:-${pkgs.mesa}/share/glvnd/egl_vendor.d/50_mesa.json}"
      export LIBGL_DRIVERS_PATH="''${LIBGL_DRIVERS_PATH:-${pkgs.mesa}/lib/dri}"
      export GBM_BACKENDS_PATH="''${GBM_BACKENDS_PATH:-${pkgs.mesa}/lib/gbm}"
    ''}
    cargo run --features inspection -- "$@"
  '';

  scripts.check-fast.exec = ''
    cargo check --all-targets --features inspection
  '';

  scripts.lint.exec = ''
    cargo clippy --all-targets --features inspection -- -D warnings
  '';

  scripts.test-dev.exec = ''
    cargo test --features inspection
  '';

  scripts.check.exec = ''
    set -euo pipefail
    cargo fmt --check
    cargo clippy --all-targets --features inspection -- -D warnings
    cargo test --features inspection
  '';
}
