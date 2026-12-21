# The harness image plus GTK 4, gtk4-layer-shell and AT-SPI, for the GTK
# renderer spike: docker build -t tessela-gtk tools/wayland-test/gtkspike
# (after building tessela-wl from tools/wayland-test).
FROM tessela-wl
RUN apt-get update && apt-get install -y --no-install-recommends \
  libgtk-4-dev libgtk4-layer-shell-dev at-spi2-core gir1.2-atspi-2.0 python3-gi time \
  && rm -rf /var/lib/apt/lists/*
