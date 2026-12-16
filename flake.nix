{
  description = "Spatula TFT launcher";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    rust-overlay.url = "github:oxalica/rust-overlay";
    rust-overlay.inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs = { nixpkgs, rust-overlay, ... }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs {
        inherit system;
        overlays = [ rust-overlay.overlays.default ];
      };
      inherit (pkgs) lib;
      rust = pkgs.rust-bin.nightly."2026-08-07".minimal;
      platform = pkgs.makeRustPlatform { cargo = rust; rustc = rust; };
    in {
      packages.${system}.default = platform.buildRustPackage {
        SPATULA_WINE_SHELL = "${import ./packaging/wine-fhs.nix { inherit pkgs; }}/bin/spatula-wine";
        pname = "spatula";
        version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).package.version;
        src = lib.fileset.toSource {
          root = ./.;
          fileset = lib.fileset.unions [ ./Cargo.toml ./Cargo.lock ./LICENSE ./src ./assets ./packaging ];
        };
        cargoLock = {
          lockFile = ./Cargo.lock;
          outputHashes."rune-0.0.1" = "sha256-MFv+MOrgl5lX80kqBZSWmpx4GmmJwbZyCNw9f5jp2H8=";
        };
        # rune-text includes fonts from its sibling crate by relative path.
        # Cargo vendoring adds the version to each crate's directory name.
        postPatch = ''
          mkdir "$cargoDepsCopy/rune"
          ln -s ../rune-0.0.1/assets "$cargoDepsCopy/rune/assets"
        '';
        nativeBuildInputs = with pkgs; [
          pkg-config
          (wrapGAppsHook3.override { makeWrapper = makeShellWrapper; })
        ];
        buildInputs = with pkgs; [
          fontconfig glib-networking gsettings-desktop-schemas gtk3 openssl webkitgtk_4_1
        ];
        # The release workflow runs the offline suite once, outside the Nix sandbox.
        doCheck = false;
        preFixup = ''
          gappsWrapperArgs+=(
            --prefix LD_LIBRARY_PATH : "${lib.makeLibraryPath (with pkgs; [
              libxkbcommon vulkan-loader libX11 libXcursor libXi libXrandr
              libXrender libxcb wayland libglvnd mesa
            ])}"
            # A newer NixOS Mesa can require a newer libc than WebKitGTK.
            --run 'if [[ -e /run/opengl-driver/share/glvnd/egl_vendor.d/50_mesa.json && ! -e /run/opengl-driver/lib/libGLX_nvidia.so.0 ]]; then
              export __EGL_VENDOR_LIBRARY_FILENAMES="''${__EGL_VENDOR_LIBRARY_FILENAMES:-${pkgs.mesa}/share/glvnd/egl_vendor.d/50_mesa.json}"
              export LIBGL_DRIVERS_PATH="''${LIBGL_DRIVERS_PATH:-${pkgs.mesa}/lib/dri}"
              export GBM_BACKENDS_PATH="''${GBM_BACKENDS_PATH:-${pkgs.mesa}/lib/gbm}"
              export VK_DRIVER_FILES="''${VK_DRIVER_FILES:-${pkgs.mesa}/share/vulkan/icd.d}"
              export VK_LOADER_LAYERS_DISABLE="''${VK_LOADER_LAYERS_DISABLE:-~implicit~}"
            fi'
          )
        '';
        postInstall = ''
          install -Dm644 packaging/spatula.desktop "$out/share/applications/spatula.desktop"
          install -Dm644 assets/spatula-mark.svg "$out/share/icons/hicolor/scalable/apps/spatula.svg"
          install -Dm644 LICENSE "$out/share/licenses/spatula/LICENSE"
          install -Dm644 assets/PlusJakartaSans-OFL.txt "$out/share/licenses/spatula/PlusJakartaSans-OFL.txt"
        '';
        meta.license = lib.licenses.mit;
        meta.mainProgram = "spatula";
      };
    };
}
