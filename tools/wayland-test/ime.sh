#!/bin/sh
# fcitx5 with pinyin, talking to the app through sway's input-method-v2.
# Then `fcitx5-remote -o` turns it on and `-c` off; `fcitx5-remote` prints the state.
. /run/env
mkdir -p ~/.config/fcitx5
cat > ~/.config/fcitx5/profile <<'P'
[Groups/0]
Name=Default
Default Layout=us
DefaultIM=pinyin

[Groups/0/Items/0]
Name=keyboard-us
Layout=

[Groups/0/Items/1]
Name=pinyin
Layout=

[GroupOrder]
0=Default
P
pkill -x fcitx5 || true
nohup fcitx5 > /run/fcitx5.log 2>&1 &
sleep 3; fcitx5-remote -s pinyin; fcitx5-remote -n
