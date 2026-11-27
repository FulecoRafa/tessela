#!/bin/sh
# (Re)start the field test app. Extra env goes in the arguments, e.g. WAYLAND_DEBUG=1.
# TRUST=system runs a copy of it as a system app: for kernels below Landlock ABI 9
# (colima's), where a confined app is refused.
. /run/env
T=/target/debug/tessela
pkill -x tessela; sleep 1
# A new client gets the keymap of the seat's current keyboard, and a transient
# wtype that has gone leaves none: GPUI then panics on focus. Bring the
# persistent keyboard back first, with a key so that it is the current one.
pkill -f "wtype -M shift -m shift -s" || true
nohup wtype -M shift -m shift -s 360000000 > /dev/null 2>&1 &
sleep 0.5
APP=/src/tools/wayland-test/fieldtest; DIRS=
if [ "$TRUST" = system ]; then
  rm -rf /run/sysapps; mkdir -p /run/sysapps; cp -R $APP /run/sysapps/fieldtest
  sed -i 's/^trust = .*/trust = "system"/' /run/sysapps/fieldtest/tessela.toml
  APP=/run/sysapps/fieldtest; DIRS=/run/sysapps
fi
cd /src; env "$@" ${DIRS:+TESSELA_SYSTEM_APPS=$DIRS} nohup $T run $APP --devtools > /run/app.log 2>&1 &
for i in $(seq 40); do $T devtools tree window --compact >/dev/null 2>&1 && break; sleep .25; done
sleep 1.5  # devtools answers before the window is mapped: a click now goes nowhere
grep -E "confined|panicked|Error" /run/app.log | grep -v "GENERAL\|EGL" || true
