FROM debian:trixie
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
  build-essential clang pkg-config curl git ca-certificates cmake \
  libwayland-dev wayland-protocols libxkbcommon-dev libxkbcommon-x11-dev libx11-xcb-dev libxcb1-dev libx11-dev zlib1g-dev \
  libvulkan-dev mesa-vulkan-drivers libgl1-mesa-dri libegl1 libfontconfig-dev libfreetype-dev libssl-dev \
  libasound2-dev libdbus-1-dev libzstd-dev \
  sway wtype grim wl-clipboard fonts-dejavu-core fonts-noto-cjk locales libx11-data jq procps \
  fcitx5 fcitx5-chinese-addons dbus dbus-x11 \
  && rm -rf /var/lib/apt/lists/*
RUN sed -i 's/# en_US.UTF-8/en_US.UTF-8/' /etc/locale.gen && locale-gen
ENV LANG=en_US.UTF-8 LC_ALL=en_US.UTF-8
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
ENV PATH=/root/.cargo/bin:$PATH CARGO_TARGET_DIR=/target
WORKDIR /src
