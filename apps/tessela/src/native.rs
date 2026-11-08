//! `tessela open <app>`: an installed app with a binary of its own
//! (docs/adr/0027), started by Tessela. The broker is told first, by this
//! binary, which it can tell is its own; the connection it answers on is
//! the app's, inherited across `exec` as `TESSELA_BROKER_FD=<fd>:<pid>`. The app
//! (`tessela_service::platform`) finds it there and asks `who` it is.

use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::Command;

use anyhow::Context;

use crate::project::Project;

pub fn open(mut args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let name = args.next().context("which app? tessela open <app> [ARGS...]")?;
    let installed = Project::installed();
    let app = installed.into_iter().find(|p| p.name == name).with_context(|| format!("no installed app is called '{name}'"))?;
    let native = app.native.as_ref().with_context(|| format!("{name} has no [native] binary: tessela run {}", app.root.display()))?;
    // As for `tessela run`: someone agrees once, for this app in this folder.
    crate::confine::let_run(&app)?;
    let (conn, greeting) = crate::broker::adopt(&name).map_err(anyhow::Error::msg)?;
    log::info!("open: {name} is {greeting}");
    let fd = conn.as_raw_fd();
    // SAFETY: fcntl on a descriptor this process owns.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        anyhow::ensure!(flags >= 0 && libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == 0, "cannot hand the connection on");
    }
    let err = Command::new(&native.binary)
        .args(&native.args)
        .args(args)
        // With the pid that will run it (exec keeps it): a child of the app,
        // which does not have the descriptor, does not take this for its own.
        .env("TESSELA_BROKER_FD", format!("{fd}:{}", std::process::id()))
        .env("TESSELA_APP", &app.name)
        .env_remove("TESSELA_SERVICES_DIR")
        .env_remove("MARATHON_SERVICES_DIR")
        .exec();
    Err(err).with_context(|| format!("starting {}", native.binary.display()))
}
