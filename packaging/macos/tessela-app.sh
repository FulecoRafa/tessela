#!/usr/bin/env bash
# Builds Tessela.app: Tessela.framework (the runner, crates/tessela-framework)
# and an executable that is the `tessela` command. Apps made with app.sh
# use the framework from it. See README.md.
#
#   packaging/macos/tessela-app.sh [--out DIR]       (default: target/macos)
#
# CODESIGN_IDENTITY: a Developer ID to sign with (hardened runtime);
# unset, ad-hoc (runs on this Mac only).
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
out="$root/target/macos"
[[ "${1:-}" == "--out" ]] && out="$2"

cargo build --release --manifest-path "$root/Cargo.toml" -p tessela-framework
version="$(cargo metadata --manifest-path "$root/Cargo.toml" --no-deps --format-version 1 |
    python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "tessela-framework"))')"

app="$out/Tessela.app"
rm -rf "$app"
fw="$app/Contents/Frameworks/Tessela.framework"
mkdir -p "$fw/Versions/A/Resources" "$app/Contents/MacOS"

# The framework: Versions/A holds the library, the top level links to it.
cp "$root/target/release/libtessela_framework.dylib" "$fw/Versions/A/Tessela"
install_name_tool -id @rpath/Tessela.framework/Versions/A/Tessela "$fw/Versions/A/Tessela"
ln -s A "$fw/Versions/Current"
ln -s Versions/Current/Tessela "$fw/Tessela"
ln -s Versions/Current/Resources "$fw/Resources"
cat > "$fw/Versions/A/Resources/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleExecutable</key><string>Tessela</string>
  <key>CFBundleIdentifier</key><string>io.github.fuleco.Tessela.framework</string>
  <key>CFBundleName</key><string>Tessela</string>
  <key>CFBundlePackageType</key><string>FMWK</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
</dict></plist>
EOF

# The executable: the stub every app uses; app.sh copies it from here.
cc -O2 -Wall -Wextra -mmacosx-version-min=11.0 -o "$app/Contents/MacOS/tessela" "$here/stub.c"
strip "$app/Contents/MacOS/tessela"
cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleExecutable</key><string>tessela</string>
  <key>CFBundleIdentifier</key><string>io.github.fuleco.Tessela</string>
  <key>CFBundleName</key><string>Tessela</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSBackgroundOnly</key><true/>
</dict></plist>
EOF

"$here/sign.sh" "$fw/Versions/A"
"$here/sign.sh" "$app"
echo "$app ($(du -sh "$app" | cut -f1))"
