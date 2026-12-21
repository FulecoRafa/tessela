//! `tessela open [--action NAME] <app>`: an installed app with `[native]`,
//! started by Tessela. `--action` is one of the `[Desktop Action]`s of the
//! entry a sidecar is for (docs/adr/0035): the registry offers them as its own.
//!
//! A sidecar's program (docs/adr/0035: a desktop entry, a Flatpak, a command
//! in `PATH`) is only started, in the scope below. An app with a binary of
//! its own (docs/adr/0027) is also introduced. The broker is told first, by this
//! binary, which it can tell is its own; the connection it answers on is
//! the app's, inherited across `exec` as `TESSELA_BROKER_FD=<fd>:<pid>`. The app
//! (`tessela_service::platform`) finds it there and asks `who` it is.
//!
//! Before the `exec`, this process moves into a scope of its own in the user's
//! systemd, `app-tessela-<id>-<pid>.scope` (docs/adr/0035): the app and
//! whatever it starts are known as this app, as desktops know theirs.

use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::Command;

use anyhow::Context;

use crate::project::{Launch, NativeConfig, Project};

pub fn open(mut args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    const USAGE: &str = "which app? tessela open [--action NAME] <app> [ARGS...]";
    let mut name = args.next().context(USAGE)?;
    let mut action = None;
    if name == "--action" {
        action = Some(args.next().context("--action NAME: which of the entry's actions?")?);
        name = args.next().context(USAGE)?;
    }
    let installed = Project::installed();
    let app = installed.into_iter().find(|p| p.name == name).with_context(|| format!("no installed app is called '{name}'"))?;
    let native = app.native.as_ref().with_context(|| format!("{name} has no [native]: tessela run {}", app.root.display()))?;
    // As for `tessela run`: someone agrees once, for this app in this folder.
    crate::confine::let_run(&app)?;
    if let (Some(a), Launch::Binary(_) | Launch::Command(..)) = (&action, native.launch()) {
        anyhow::bail!("{name} has no desktop entry, so no action '{a}'");
    }
    let Launch::Binary(binary) = native.launch() else {
        let argv = sidecar_argv(native, action.as_deref(), args.collect())?;
        log::info!("open: {name} is {}", argv.join(" "));
        in_scope(app.desktop_id());
        let err = Command::new(&argv[0])
            .args(&argv[1..])
            .env_remove("TESSELA_SERVICES_DIR")
            .env_remove("MARATHON_SERVICES_DIR")
            .env_remove("TESSELA_BROKER_FD")
            .env_remove("LD_LIBRARY_PATH")
            .exec();
        return Err(err).with_context(|| format!("starting {}", argv[0]));
    };
    let (conn, greeting) = crate::broker::adopt(&name).map_err(anyhow::Error::msg)?;
    log::info!("open: {name} is {greeting}");
    in_scope(app.desktop_id());
    let fd = conn.as_raw_fd();
    // SAFETY: fcntl on a descriptor this process owns.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        anyhow::ensure!(flags >= 0 && libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == 0, "cannot hand the connection on");
    }
    let err = Command::new(binary)
        .args(&native.args)
        .args(args)
        // With the pid that will run it (exec keeps it): a child of the app,
        // which does not have the descriptor, does not take this for its own.
        .env("TESSELA_BROKER_FD", format!("{fd}:{}", std::process::id()))
        .env("TESSELA_APP", &app.name)
        .env_remove("TESSELA_SERVICES_DIR")
        .env_remove("MARATHON_SERVICES_DIR")
        .exec();
    Err(err).with_context(|| format!("starting {}", binary.display()))
}

/// What a sidecar's program is started with: no connection, since it would
/// not know what to do with one, and a Flatpak would carry it into its sandbox.
/// For a desktop entry, `given` are files or URLs to open; else arguments.
fn sidecar_argv(native: &NativeConfig, action: Option<&str>, given: Vec<String>) -> anyhow::Result<Vec<String>> {
    let from_entry = |id: &str| -> anyhow::Result<Vec<String>> {
        let entries = tessela::desktop::scan();
        let entry = tessela::desktop::lookup(&entries, id).with_context(|| format!("no desktop entry '{id}' is installed"))?;
        // The copy `tessela wrap --shadow-desktop` wrote starts this very sidecar.
        let beneath = if entry.sidecar.is_empty() { None } else { tessela::desktop::original(&entry.id) };
        let entry = match &beneath {
            Some(original) => original,
            None if !entry.sidecar.is_empty() => anyhow::bail!("{id}: only a copy that starts {} is left, not the app's own entry", entry.sidecar),
            None => entry,
        };
        let argv = entry.command(action, &given).map_err(anyhow::Error::msg)?;
        if entry.terminal { tessela::desktop::in_terminal(&argv).map_err(anyhow::Error::msg) } else { Ok(argv) }
    };
    let argv = match native.launch() {
        Launch::Binary(_) => unreachable!("a binary of its own is not a sidecar's"),
        Launch::Desktop(id) => from_entry(id)?,
        // An action is in the entry the Flatpak exports, whose Exec runs it.
        Launch::Flatpak(id) if action.is_some() => from_entry(id)?,
        Launch::Flatpak(id) => ["flatpak", "run", id].into_iter().map(String::from).chain(native.args.iter().cloned()).chain(given).collect(),
        Launch::Command(program, terminal) => {
            let found = tessela::desktop::find_program(program).with_context(|| format!("'{program}' is not installed: nothing in PATH has that name"))?;
            let argv: Vec<String> = std::iter::once(found.to_string_lossy().into_owned()).chain(native.args.iter().cloned()).chain(given).collect();
            if terminal { tessela::desktop::in_terminal(&argv).map_err(anyhow::Error::msg)? } else { argv }
        }
    };
    Ok(argv)
}

/// Into `app-tessela-<id>-<pid>.scope`, waiting at most a moment: without it
/// the app still runs, known by its executable.
fn in_scope(app_id: &str) {
    if !cfg!(target_os = "linux") {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let id = app_id.to_string();
    let pid = std::process::id();
    std::thread::spawn(move || {
        let _ = tx.send(tessela_dbus::zbus::block_on(tessela_dbus::origin::start_scope(&id, pid)));
    });
    match rx.recv_timeout(std::time::Duration::from_secs(3)) {
        Ok(Ok(Some(unit))) => log::info!("open: in {unit}"),
        Ok(Ok(None)) => log::info!("open: no systemd to put {app_id} in a scope"),
        Ok(Err(e)) => log::warn!("open: no scope for {app_id}: {e}"),
        Err(_) => log::warn!("open: systemd did not answer; {app_id} runs without a scope"),
    }
}
