# macOS app bundles

Every app built on tessela needs an executable of its own in
`<App>.app/Contents/MacOS` (its name, icon and bundle id in the Dock and
in Cmd-Tab). Copying the runner into each one would add 14 MB per app.
Instead the runner is a framework installed once, in `Tessela.app`, and
each app's executable is a 51 KB stub that calls it:

```text
/Applications/Tessela.app/
  Contents/MacOS/tessela                     the stub: with no project, `tessela`
  Contents/Frameworks/Tessela.framework/
    Versions/A/Tessela                       crates/tessela-framework, 14 MB
/Applications/Farol.app/                     4.9 MB (its core and kit, no runner)
  Contents/MacOS/Farol                       the same stub
  Contents/Helpers/farol                     plugins that are executables
  Contents/Resources/project/                tessela.toml, src, kit
```

- `tessela-app.sh` builds `Tessela.app` into `target/macos`.
- `app.sh --name Farol --id io.github.fuleco.Farol --project DIR
  --helper core/target/release/farol` makes `Farol.app` from a prepared
  project directory (farol's `packaging/macos/farol-app.sh` prepares one
  and calls it). Executables go in `Contents/Helpers`, where codesign
  expects nested code, and the project runs them as `../../Helpers/<name>`.
- `stub.c` is the executable. It opens the framework from `$TESSELA_FRAMEWORK`,
  else the app's own `Contents/Frameworks`, else `/Applications/Tessela.app`,
  else `~/Applications/Tessela.app`, checks `tessela_abi_version()` and calls
  `tessela_main` with `run <Resources/project> <arguments>`.
- `sign.sh` signs (below).

`tessela` on the PATH is a symlink to the stub:
`ln -s /Applications/Tessela.app/Contents/MacOS/tessela /usr/local/bin/tessela`.

## Signing

Notarization needs the hardened runtime, and the hardened runtime's
library validation loads a framework only when it is signed by the same
team as the executable. So sign `Tessela.app` and every app with the same
Developer ID: `CODESIGN_IDENTITY="Developer ID Application: ..."` for both
scripts. Without it they sign ad-hoc and without the hardened runtime,
which runs on the Mac that built it (an ad-hoc signature has no team, so
with the runtime on, dyld refuses the framework: "different Team IDs").

An app from another developer cannot use this `Tessela.app` without
`com.apple.security.cs.disable-library-validation`; it should embed the
framework in its own `Contents/Frameworks` instead, which the stub looks at first.

## Compatibility

Only two C functions cross the boundary (`crates/tessela-framework`), so
the stub and the framework need not come from the same compiler. When one
of them changes, bump `ABI_VERSION` in both: an app then says to update
Tessela.app instead of crashing. What else must stay compatible is the
project format, as with the `tessela` binary.

## Notifications

`tessela bridge` (docs/adr/0029) puts a tessela app's notifications in
macOS's list through UserNotifications, which needs a bundle id: it is
started from `Tessela.app/Contents/MacOS/tessela` when that is installed
(`/Applications` or `~/Applications`), so they show as Tessela's with the
app's name as the subtitle. A bare `tessela` from `cargo build` keeps them
in tessela only, and its `status` says so. macOS asks the user once.

## Verified

macOS 27 (arm64), ad-hoc: `Tessela.app` (13 MB) runs as `tessela --help`,
also through a symlink; a stub without a framework prints where it looked.
farol's `Farol.app` (4.9 MB: a 4.6 MB core, a 52 KB stub) runs `--headless`
and opens the launcher with its core started from `Contents/Helpers`, the
runner process at 46 MB resident. Tessela.app was in
`target/macos`, found with `TESSELA_FRAMEWORK`. Not verified: a Developer
ID signature and notarization (no certificate on that machine).
