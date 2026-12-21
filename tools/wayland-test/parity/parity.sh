#!/bin/sh
# The ADR 0034 parity harness, from the Mac: runs the parity app under the
# headless sway in Docker once with TESSELA_RENDERER=gpui and once with gtk,
# then writes out/report.md. See ../README.md, "Paridade GPUI × GTK".
#
#   tools/wayland-test/parity/parity.sh [SECTIONS]     e.g. "B" or "A C"; default all
#
# Env: PX (box tolerance, 4), PARITY_BIN (tessela in the container,
# /target/debug/tessela), PARITY_CONTAINER (tparity), PARITY_IMAGE (tessela-gtk),
# RENDERERS ("gpui gtk"; gtk only reuses the last gpui run as reference).
set -e
cd "$(git rev-parse --show-toplevel)"
SECTIONS=${1:-${SECTIONS:-A B C D E F}}
C=${PARITY_CONTAINER:-tparity}
IMAGE=${PARITY_IMAGE:-tessela-gtk}
BIN=${PARITY_BIN:-/target/debug/tessela}
RENDERERS=${RENDERERS:-gpui gtk}
OUT=tools/wayland-test/parity/out

# colima's disk fills up: nothing here builds an image, but say so.
avail=$(colima ssh -- df -BM --output=avail /mnt/lima-colima 2>/dev/null | tail -1 | tr -dc 0-9)
[ -n "$avail" ] && [ "$avail" -lt 300 ] && echo "aviso: o disco do colima tem ${avail}M livres"

# A container of our own: the app is killed and restarted per section, so it
# must not be one another session drives (tgtk).
if ! docker ps --format '{{.Names}}' | grep -qx "$C"; then
  docker rm -f "$C" >/dev/null 2>&1 || true
  docker run -d --name "$C" -v tessela-target:/target -v tessela-cargo:/root/.cargo/registry \
    "$IMAGE" sleep infinity >/dev/null
fi
docker exec "$C" sh -c 'rm -rf /src/tools/wayland-test && mkdir -p /src/tools'
git ls-files -co --exclude-standard -z tools/wayland-test \
  | COPYFILE_DISABLE=1 tar --no-xattrs -cf - --null -T - | docker exec -i "$C" tar xf - -C /src
docker exec "$C" test -x "$BIN" || { echo "no $BIN in $C (build tessela with --features gpui first: the GPUI run is the reference)"; exit 1; }

# vptr with right and middle buttons (a few seconds; offline, from the shared registry).
docker exec "$C" sh -c 'cd /src/tools/wayland-test/vptr && cargo build -q --offline 2>&1 | tail -3'
if ! docker exec "$C" pgrep -x sway >/dev/null; then
  docker exec -d "$C" sh /src/tools/wayland-test/session.sh
  docker exec "$C" sh -c 'for i in $(seq 50); do [ -f /run/env ] && grep -q SWAYSOCK /run/env && break; sleep .1; done'
fi
docker exec "$C" sh -c 'pkill -x vptr; sh /src/tools/wayland-test/devices.sh'

docker exec "$C" sh -c "rm -rf /run/parity/gtk; [ '$RENDERERS' = gtk ] || rm -rf /run/parity"
for r in $RENDERERS; do
  docker exec -e PARITY_BIN="$BIN" "$C" python3 /src/tools/wayland-test/parity/runner.py \
    --renderer "$r" --sections "$SECTIONS" --out /run/parity --ref /run/parity/gpui
done
# Replace only the sections this run produced; the others stay for the report.
mkdir -p "$OUT"
for r in gpui gtk; do
    for s in $(docker exec "$C" sh -c "ls /run/parity/$r 2>/dev/null"); do
        rm -rf "${OUT:?}/$r/${s:?}"; mkdir -p "$OUT/$r"
        docker cp "$C:/run/parity/$r/$s" "$OUT/$r/$s"
    done
done
python3 tools/wayland-test/parity/report.py "$OUT" --px "${PX:-4}" > "$OUT/report.md"
echo "$OUT/report.md"
