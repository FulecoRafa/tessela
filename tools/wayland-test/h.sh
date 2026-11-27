# Sourced: helpers to drive the field.
. /run/env
T=/target/debug/tessela
p() { echo "$*" > /run/vptr; sleep 0.15; }
tree() { $T devtools tree window --compact | grep -E 'Input|Label'; }
