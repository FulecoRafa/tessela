#!/bin/sh
# Virtual devices that stay connected, so the seat keeps its keyboard and pointer.
. /run/env
rm -f /run/vptr; mkfifo /run/vptr
nohup sh -c '/target/debug/vptr 1280 720 0<>/run/vptr' > /run/vptr.log 2>&1 &
# Its Shift press uploads a keymap: a seat with none makes GPUI panic on focus.
# app.sh starts it again before each run: a transient wtype that has gone leaves no keymap.
nohup wtype -M shift -m shift -s 360000000 > /dev/null 2>&1 &
