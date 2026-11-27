#!/bin/sh
# Packages for the harness in a Fedora VM (run as root). The source goes to /src: see README.md.
set -e
dnf -y install gcc gcc-c++ clang pkgconf-pkg-config cmake git curl \
  wayland-devel wayland-protocols-devel libxkbcommon-devel libxkbcommon-x11-devel libX11-devel libxcb-devel zlib-devel \
  vulkan-loader-devel mesa-vulkan-drivers mesa-dri-drivers fontconfig-devel freetype-devel openssl-devel \
  alsa-lib-devel dbus-devel libzstd-devel \
  sway wtype grim wl-clipboard dejavu-sans-fonts google-noto-sans-cjk-fonts jq procps-ng \
  fcitx5 fcitx5-chinese-addons dbus-x11 glibc-langpack-en
[ -x /root/.cargo/bin/cargo ] || curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
mkdir -p /target
