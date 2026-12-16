{ pkgs }:
pkgs.buildFHSEnv {
  name = "spatula-wine";
  # The managed runtime uses WoW64 with 64-bit Unix libraries only.
  targetPkgs = p: with p; [
    alsa-lib dbus fontconfig freetype gnutls libGL libpulseaudio libusb1 udev
    libX11 libXcomposite libXcursor libXext libXfixes libXi libXinerama
    libXrandr libXrender libXxf86vm libxcb libxkbcommon mesa
    ffmpeg_6-headless.lib glib gst_all_1.gstreamer gst_all_1.gst-plugins-base
    vulkan-loader wayland zlib
  ];
  runScript = "sh";
}
