#!/usr/bin/env bash
# Signs a bundle (or a framework version) for tessela-app.sh and app.sh.
#
# With CODESIGN_IDENTITY (a Developer ID): the hardened runtime, which
# notarization requires. Its library validation then loads only a
# framework signed by the same team, so sign Tessela.app and every app
# with the same identity. Unset: ad-hoc, without the hardened runtime
# (an ad-hoc signature has no team, so validation would refuse the framework).
set -euo pipefail
if [[ -n "${CODESIGN_IDENTITY:-}" ]]; then
    codesign --force --timestamp --options runtime --sign "$CODESIGN_IDENTITY" "$1"
else
    codesign --force --sign - "$1"
fi
