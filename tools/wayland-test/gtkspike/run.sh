#!/bin/sh
# Inside the container (after session.sh and devices.sh): run gtkspike as a
# system app under one renderer and screenshot the screen.
#   run.sh gtk|gpui    → /run/shot-<renderer>.png, log in /run/app-<renderer>.log
# The `parity` window holds one row per layout/style case: compare the two
# shots. For light/dark, start ../portal.py first (kill -USR1 toggles it).
# T may name another build; its process name is what pkill stops.
. /run/env
R=${1:-gtk}; T=${T:-/target/debug/tessela}
pkill -x "$(basename $T)"; sleep 1
pkill -f "wtype -M shift -m shift -s" || true
nohup wtype -M shift -m shift -s 360000000 > /dev/null 2>&1 &
sleep 0.5
rm -rf /run/sysapps; mkdir -p /run/sysapps; cp -R /src/tools/wayland-test/gtkspike /run/sysapps/gtkspike
sed -i 's/^trust = .*/trust = "system"/' /run/sysapps/gtkspike/tessela.toml
ENVR=; [ "$R" = gtk ] && ENVR="TESSELA_RENDERER=gtk"
cd /src; env $ENVR RUST_LOG=info TESSELA_SYSTEM_APPS=/run/sysapps nohup $T run /run/sysapps/gtkspike > /run/app-$R.log 2>&1 &
sleep 6
grim /run/shot-$R.png
grep -E "WARN|ERROR|panicked|first frame" /run/app-$R.log | grep -v "EGL\|GENERAL" | head -20
