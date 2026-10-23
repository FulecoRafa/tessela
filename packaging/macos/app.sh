#!/usr/bin/env bash
# Makes <Name>.app from a tessela project: the stub from Tessela.app as its
# executable and the project in Contents/Resources/project. The runner is
# not copied; the app uses Tessela.framework from Tessela.app (README.md).
#
#   packaging/macos/app.sh --name NAME --id BUNDLE_ID --project DIR
#                          [--helper FILE]... [--icon FILE.icns] [--agent] [--out DIR]
#
# DIR is copied as it is, so prepare it first: paths in tessela.toml inside
# it (the kit too), nothing else. Plugins that are executables go in with
# --helper, into Contents/Helpers (where macOS expects code; the project
# runs them as "../../Helpers/<name>"). --agent: no Dock icon
# or menu bar (LSUIElement), for launchers and panels. Needs Tessela.app
# from tessela-app.sh in --out (default: target/macos). Signed like it
# (sign.sh, CODESIGN_IDENTITY).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
out="$(cd "$here/../.." && pwd)/target/macos"
name="" id="" project="" icon="" agent=""
helpers=()
while [[ $# -gt 0 ]]; do
    case "$1" in
        --name) name="$2"; shift 2 ;;
        --id) id="$2"; shift 2 ;;
        --project) project="$2"; shift 2 ;;
        --helper) helpers+=("$2"); shift 2 ;;
        --icon) icon="$2"; shift 2 ;;
        --agent) agent="<key>LSUIElement</key><true/>"; shift ;;
        --out) out="$2"; shift 2 ;;
        *) echo "app.sh: unknown argument $1" >&2; exit 2 ;;
    esac
done
[[ -n "$name" && -n "$id" && -f "$project/tessela.toml" ]] ||
    { echo "app.sh: needs --name, --id and --project (a directory with tessela.toml)" >&2; exit 2; }
stub="$out/Tessela.app/Contents/MacOS/tessela"
[[ -x "$stub" ]] || { echo "app.sh: no $stub; run tessela-app.sh first" >&2; exit 1; }

app="$out/$name.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$stub" "$app/Contents/MacOS/$name"
ditto "$project" "$app/Contents/Resources/project"
if [[ ${#helpers[@]} -gt 0 ]]; then
    mkdir -p "$app/Contents/Helpers"
    for h in "${helpers[@]}"; do
        cp "$h" "$app/Contents/Helpers/"
        "$here/sign.sh" "$app/Contents/Helpers/$(basename "$h")"
    done
fi
iconkey=""
if [[ -n "$icon" ]]; then
    cp "$icon" "$app/Contents/Resources/$name.icns"
    iconkey="<key>CFBundleIconFile</key><string>$name</string>"
fi
cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleExecutable</key><string>$name</string>
  <key>CFBundleIdentifier</key><string>$id</string>
  <key>CFBundleName</key><string>$name</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>NSHighResolutionCapable</key><true/>
  $iconkey
  $agent
</dict></plist>
EOF

if find "$app/Contents/Resources" -type f -perm -u+x -exec file -b {} + 2>/dev/null | grep -q Mach-O; then
    echo "app.sh: a Mach-O in the project; pass it with --helper instead" >&2
    exit 1
fi
"$here/sign.sh" "$app"
echo "$app ($(du -sh "$app" | cut -f1))"
