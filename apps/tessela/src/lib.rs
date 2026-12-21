//! The runner: runs a project (a directory with `tessela.toml`). The
//! `tessela` binary is this library's [`main`]; `tessela-framework` exposes
//! it to other executables.
//!
//! ```text
//! tessela run <project> [--dev | --nested[=WxH@SCALE]] [--devtools] [--name NAME] [--widget NAME] [--headless [--seconds N]]
//! tessela run <project> --confine-check   (tries, from inside its sandbox, what it should not manage)
//! tessela provider <name>   (started by the runner: an official provider)
//! tessela broker            (started on demand: permissions, see broker.rs)
//! tessela bridge            (started on demand: the system's buses, see bridge.rs)
//! tessela gate <project>    (started by the runner: see gate.rs)
//! tessela open [--action NAME] <app> [ARGS...]   (an installed app with [native]: its binary, given a connection to the broker)
//! tessela wrap <desktop-id | flatpak-id | program | path.AppImage> [--name NAME] [--shadow-desktop]   (writes a sidecar, docs/adr/0035)
//! tessela unwrap <name>   (removes one, and its copy of the desktop entry)
//! tessela catalog [refresh|install ID|update|dismiss ID|add NAME URL KEY|remove NAME]   (reviewed sidecars for what is installed, docs/adr/0035)
//! tessela permissions list|trace|pending|decide ID once|always|deny|approve DIR|revoke APP PROVIDER PERM [SCOPE]   (no SCOPE: all of them)
//! tessela settings list|set SPACE KEY JSON|reset SPACE KEY [--system]
//! tessela devtools [--project NAME] <command>     (see devtools.rs)
//! ```
//!
//! `--dev` places surfaces next to the desktop's own bar instead of over it:
//! nothing reserves space and everything sits below (or beside) that bar.
//! `--nested` renders into a headless sway of its own (see nested.rs), for
//! previews and screenshots without a screen.
//!
//! Logs go to stderr; `TESSELA_LOG=debug` for more, `TESSELA_LOG=warn` for less.
//! Other crates (GPUI, zbus...) only log warnings. An app the system started has
//! no terminal: its stderr is `stderr.log` in its runtime directory.
//!
//! `TESSELA_DEVTOOLS=1` is `--devtools` for this run and for what it starts;
//! `TESSELA_HEADLESS=1` likewise for `--headless`.

mod bridge;
mod broker;
mod catalog;
mod confine;
#[cfg(target_os = "linux")]
mod confine_check;
mod devtools;
#[cfg(feature = "gtk")]
mod devtools_gtk;
#[cfg(any(feature = "gpui", feature = "gtk"))]
mod devtools_link;
#[cfg(any(feature = "gpui", feature = "gtk"))]
mod devtools_model;
#[cfg(feature = "gpui")]
mod devtools_ui;
mod intents;
mod nested;
mod gate;
mod native;
mod outside;
mod peer;
mod plugins;
mod project;
mod providers;
mod settings;
mod sidecar;
mod widgets;
mod vault;
mod wrap;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::Context;
use tessela::desktop::Desktop;
use tessela::host::{App, Headless};
use tessela::state::SharedState;
use tessela::timer::Timers;
use tessela::unix::UnixServices;

use crate::devtools::Devtools;
use crate::plugins::Plugins;
use crate::project::Project;

const USAGE: &str = "\
tessela run <project> [--dev | --nested[=WxH@SCALE]] [--devtools] [--name NAME] [--headless [--seconds N]]
tessela run <project> --confine-check   (tries, from inside its sandbox, what it should not manage)
tessela provider <name>   (started by the runner: an official provider)
tessela broker            (started on demand: permissions)
tessela bridge            (started on demand: notifications and tray on the system's buses)
tessela gate <project>    (started by the runner: what stands before a declared provider)
tessela open [--action NAME] <app> [ARGS...]   (an installed app with [native]: its binary, holding a connection to the broker)
tessela wrap <desktop-id | flatpak-id | program | path.AppImage> [--name NAME] [--shadow-desktop]   (writes a sidecar, docs/adr/0035)
tessela unwrap <name>   (removes one, and its copy of the desktop entry)
tessela catalog [refresh|install ID|update|dismiss ID|add NAME URL KEY|remove NAME]   (reviewed sidecars for what is installed, docs/adr/0035)
tessela permissions list|trace|pending|decide ID once|always|deny|approve DIR|revoke APP PROVIDER PERM [SCOPE]   (no SCOPE: all of them)
tessela settings list|set SPACE KEY JSON|reset SPACE KEY [--system]
tessela devtools [--project NAME] <command>   (tessela devtools --help)

TESSELA_DEVTOOLS=1 is --devtools for a run and for every app it starts; TESSELA_HEADLESS=1 likewise.
An app started by the system writes its stderr to stderr.log in its runtime directory.";

/// Set when running with --devtools: log lines also go to its console.
static DEVTOOLS: OnceLock<Arc<Devtools>> = OnceLock::new();

struct Logger {
    level: log::LevelFilter,
}

impl log::Log for Logger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        let target = m.target();
        let ours = target.starts_with("tessela") || target.starts_with("marathon");
        // zbus warns whenever a name is owned without serving objects, which
        // is what a StatusNotifierHost does by spec; its errors still show.
        let others = if target.starts_with("zbus") {
            log::LevelFilter::Error
        } else {
            log::LevelFilter::Warn
        };
        m.level() <= if ours { self.level } else { others }
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            eprintln!("{:<5} {}", r.level(), r.args());
            // Guest logs reach the devtools console through the probe already.
            if let Some(d) = DEVTOOLS.get()
                && r.target() != "tessela::guest"
            {
                d.host_log(r.level(), &r.args().to_string());
            }
            outside::to_console(r.level(), &r.args().to_string());
        }
    }
    fn flush(&self) {}
}

fn init_log() {
    let level = match std::env::var("TESSELA_LOG").as_deref() {
        Ok("debug") => log::LevelFilter::Debug,
        Ok("warn") => log::LevelFilter::Warn,
        Ok("error") => log::LevelFilter::Error,
        _ => log::LevelFilter::Info,
    };
    let _ = log::set_boxed_logger(Box::new(Logger { level }));
    log::set_max_level(log::LevelFilter::Debug);
}

struct RunArgs {
    project: PathBuf,
    dev: bool,
    /// Render into a headless sway: `WxH@SCALE`.
    nested: Option<String>,
    devtools: bool,
    headless: bool,
    seconds: Option<f64>,
    /// Run under another name (its own sockets and state): a development
    /// copy beside the installed one.
    name: Option<String>,
    /// Run one of the project's widgets for whoever started this (widgets.rs).
    widget: Option<String>,
    /// Started to receive this intent (intents.rs): it is on its way.
    for_intent: Option<String>,
    /// Try, from inside the sandbox, what it should not manage (confine_check.rs).
    confine_check: bool,
    /// Nothing was asked of this run on its command line. A session's environment
    /// does not count: everything in it would stop opening what is already open.
    plain: bool,
}

fn run_args(mut it: impl Iterator<Item = String>) -> anyhow::Result<RunArgs> {
    let mut a = RunArgs {
        project: PathBuf::new(),
        dev: false,
        nested: None,
        devtools: false,
        headless: false,
        seconds: None,
        name: None,
        widget: None,
        for_intent: None,
        confine_check: false,
        plain: false,
    };
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--dev" => a.dev = true,
            "--devtools" => a.devtools = true,
            "--nested" => a.nested = Some("1920x1080@1.25".into()),
            s if s.starts_with("--nested=") => a.nested = Some(s["--nested=".len()..].to_string()),
            "--headless" => a.headless = true,
            "--confine-check" => a.confine_check = true,
            "--widget" => a.widget = Some(it.next().context("--widget needs a name")?),
            "--name" => a.name = Some(it.next().context("--name needs a name")?),
            "--for-intent" => a.for_intent = Some(it.next().context("--for-intent needs a name")?),
            "--seconds" => {
                a.seconds = Some(it.next().context("--seconds needs a number")?.parse()?)
            }
            s if !s.starts_with('-') && a.project.as_os_str().is_empty() => a.project = s.into(),
            other => anyhow::bail!("unknown argument {other}\n{USAGE}"),
        }
    }
    anyhow::ensure!(!a.project.as_os_str().is_empty(), "which project?\n{USAGE}");
    a.plain = !a.dev && !a.devtools && !a.headless && !a.confine_check && a.nested.is_none() && a.for_intent.is_none();
    // A whole session: what the runner starts inherits it, and nobody passes
    // flags to an app that started for an intent.
    a.devtools |= std::env::var("TESSELA_DEVTOOLS").as_deref() == Ok("1");
    a.headless |= std::env::var("TESSELA_HEADLESS").as_deref() == Ok("1");
    anyhow::ensure!(a.seconds.is_none() || a.headless, "--seconds only counts with --headless: a window stays until it is closed");
    Ok(a)
}

fn theme_tokens(tokens: &HashMap<String, String>) -> HashMap<String, u32> {
    tokens
        .iter()
        .filter_map(|(k, v)| {
            let [r, g, b, _] = tessela::view::styled::parse_hex(v)?;
            Some((k.clone(), (r as u32) << 16 | (g as u32) << 8 | b as u32))
        })
        .collect()
}

/// A run looks at the path it is given and nowhere else, and that is not what someone
/// who typed an app's name expects. So what was there to find, and how to get at it.
fn no_project_at(path: &std::path::Path) -> String {
    let installed = Project::installed();
    let named = |p: &&Project| path.as_os_str() == p.name.as_str();
    let found = match installed.iter().find(named) {
        Some(app) => format!("{} is installed: tessela run {}", app.name, app.root.display()),
        None => {
            let names: Vec<&str> = installed.iter().map(|p| p.name.as_str()).collect();
            let names = if names.is_empty() { "none".to_string() } else { names.join(", ") };
            format!("no installed app has that name either (in the system's, TESSELA_APPS or XDG_DATA_HOME/tessela/apps): {names}")
        }
    };
    format!("no project at {}\n`tessela run` takes a project's directory, not an app's name; {found}", path.display())
}

fn run(args: RunArgs) -> anyhow::Result<()> {
    anyhow::ensure!(args.project.exists(), "{}", no_project_at(&args.project));
    let mut project = Project::load(&args.project)?;
    if let Some(name) = &args.name {
        project.rename(name)?;
    }
    project.check_identity()?;
    if let Some(widget) = &args.widget {
        project.only_widget(widget)?;
    }
    anyhow::ensure!(
        !project.surfaces.is_empty() || project.native.is_none(),
        "{} draws its own windows: tessela open {}",
        project.name,
        project.name
    );
    project.add_providers()?;
    let runtime = project.runtime_dir();
    let services = runtime.join("services");
    // Found at bind time, in a provider, it says only "path must be shorter than SUN_LEN".
    let sun_path = if cfg!(target_os = "macos") { 104 } else { 108 };
    let longest = services.join("permissions.sock");
    anyhow::ensure!(
        longest.as_os_str().len() < sun_path,
        "{} does not fit a Unix socket ({sun_path} bytes): shorten XDG_RUNTIME_DIR or the app's name",
        longest.display()
    );
    std::fs::create_dir_all(&services)?;
    // Widgets stay out: each host showing one starts its own run of it.
    let _instance = match &args.widget {
        Some(_) => None,
        None => match one_instance(&runtime)? {
            Ok(held) => Some(held),
            Err(running) => return hand_over(&project, &args, &running),
        },
    };
    // Before any thread starts: it changes this process's environment.
    let _nested = match &args.nested {
        Some(spec) => {
            let n = nested::start(&runtime, spec)?;
            // SAFETY: no other thread exists yet.
            unsafe {
                std::env::set_var("WAYLAND_DISPLAY", &n.display);
                std::env::remove_var("DISPLAY");
            }
            Some(n)
        }
        None => None,
    };
    // Without one GPUI runs headless, without an error: an app nobody sees.
    let display = |v| std::env::var_os(v).is_some_and(|d| !d.is_empty());
    anyhow::ensure!(
        cfg!(target_os = "macos")
            || args.headless
            || args.widget.is_some()
            || args.confine_check
            || display("WAYLAND_DISPLAY")
            || display("DISPLAY"),
        "no display: WAYLAND_DISPLAY and DISPLAY are unset (--nested brings its own, --headless needs none)"
    );
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700))?;
        std::fs::set_permissions(&services, std::fs::Permissions::from_mode(0o700))?;
    }
    log::info!(
        "{}: {} surfaces ({}), {} plugins, services in {}",
        project.name,
        project.surfaces.len(),
        project
            .surfaces
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(", "),
        project.plugins.len(),
        services.display()
    );

    for dir in project.plugins.values().filter_map(|p| p.services_dir.as_ref()) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let (statement, sandbox) = confine::prepare(&mut project, &services)?;
    if project.trust != project::Trust::Confined {
        log::debug!("{}: {}", project.name, statement.line());
    } else if statement.confined && statement.open.is_empty() {
        log::info!("{}: {}", project.name, statement.line());
    } else {
        log::warn!("{}: {}", project.name, statement.line());
    }

    if args.confine_check && sandbox.is_none() {
        println!("{}", statement.line());
        std::process::exit(2);
    }

    let mut manifest = Project::load(&args.project)?;
    confine::let_run(&manifest)?;
    manifest.name = project.name.clone();
    let offers = intents::Intents::new(manifest, args.for_intent.clone());
    let raises = offers.raises();

    // Nobody looks at these, and for them a broker would stay behind after the run.
    let follows_setting = !args.headless && !args.confine_check;
    // In a sandbox the plugins are what stays out of it (outside.rs). Until going
    // in, this stays one thread.
    let (plugins, relay) = if sandbox.is_some() {
        let wants = outside::Wants { console: args.devtools, setting: follows_setting };
        (None, Some(Arc::new(outside::start(&project, &offers, &services, wants)?)))
    } else {
        project.keep_stderr_log_short();
        (Some(Arc::new(Plugins::start(&project.plugins, &project.root, &services))), None)
    };
    // A signal during the wait below has to stop what was just started. In a
    // sandbox the half outside sees to that, and here it would be a second thread.
    let early = plugins.is_some().then(|| Arc::new(SharedState::with_store(project.state_file())));
    if let Some(state) = &early {
        end_of_run(state.clone(), plugins.clone());
    }
    // Give plugins a moment to create their sockets before the first render:
    // the declared ones are waited for (up to 3 s), the others get 300 ms.
    if !project.plugins.is_empty() {
        let started = std::time::Instant::now();
        let declared: Vec<String> = project
            .plugins
            .values()
            .filter(|p| p.services_dir.is_none())
            .flat_map(|p| p.services.iter().cloned())
            .collect();
        let missing = plugins::wait_for_services(&declared, &services, Duration::from_secs(3));
        if !missing.is_empty() {
            log::warn!("services not up after 3 s: {}", missing.join(", "));
        }
        if project.plugins.values().any(|p| p.services.is_empty()) {
            std::thread::sleep(Duration::from_millis(300).saturating_sub(started.elapsed()));
        }
    }

    // Made here: inside, the runtime directory cannot be written.
    let intents_socket = args.widget.is_none().then(|| intents::Intents::bind(runtime.join("intents.sock"))).transpose()?;
    let devtools_socket = args.devtools.then(|| Devtools::bind(runtime.join("devtools.sock"))).transpose()?;
    #[cfg(target_os = "linux")]
    let check = (args.confine_check && relay.is_some()).then(|| confine_check::Targets::gather(&project, &services, relay.as_ref().map_or(0, |r| r.outside)));
    if let Some(sandbox) = sandbox {
        sandbox.enter()?;
    }
    if let Some(relay) = &relay {
        relay.listen()?;
        offers.deliver_through(relay.clone());
        #[cfg(target_os = "linux")]
        if let Some(check) = &check {
            confine_check::run(check, &statement, relay);
        }
    }
    if let Some(socket) = intents_socket {
        offers.serve(socket)?;
    }

    let desktop = Arc::new(Desktop::new());
    if let Some(relay) = &relay {
        desktop.context.scheme_from(relay.scheme());
    }
    let state = early.unwrap_or_else(|| {
        let state = Arc::new(SharedState::with_store(project.state_file()));
        end_of_run(state.clone(), None);
        state
    });
    let mut builder = App::builder()
        .engines(tessela::engines())
        .module(UnixServices::new([services.clone()]))
        .module(Timers::new())
        .shared_module(state.clone())
        .shared_module(offers.clone())
        .health(Arc::new(move |surface, error| offers.surface_fares(surface, error)))
        .module(widgets::Widgets::default());
    let devtools = args.devtools.then(|| {
        let d = Devtools::new();
        d.attach(devtools::Sources {
            project: project.name.clone(),
            state: state.clone(),
            desktop: desktop.clone(),
            plugins: match (&plugins, &relay) {
                (Some(plugins), _) => {
                    let plugins = plugins.clone();
                    Arc::new(move || plugins.status())
                }
                (None, Some(relay)) => {
                    let relay = relay.clone();
                    Arc::new(move || relay.plugins())
                }
                (None, None) => Arc::new(Default::default),
            },
            confinement: statement.clone(),
            screen: args.nested.as_deref().and_then(nested::logical_size),
        });
        let _ = DEVTOOLS.set(d.clone());
        d
    });
    if let (Some(d), Some(socket)) = (&devtools, devtools_socket) {
        d.serve(socket)?;
        builder = builder.probe(d.clone());
    }
    for m in desktop.modules() {
        builder = builder.shared_module(m);
    }
    for entry in project.entries() {
        builder = builder.entry(entry);
    }
    let app = builder.build()?;

    // In a sandbox the broker is out of reach: what stayed out follows the
    // setting, and what it tells is already the chosen scheme.
    if relay.is_none() && follows_setting {
        follow_scheme_setting(desktop.context.clone());
    }
    let result = if args.widget.is_some() {
        app.run(widgets::Remote)
    } else if args.headless {
        let mut r = Headless::new();
        if let Some(s) = args.seconds {
            r = r.for_duration(Duration::from_secs_f64(s));
        }
        app.run(r)
    } else if gtk_wanted() {
        run_gtk(app, &project, &desktop, args.dev, raises, devtools)
    } else {
        run_gpui(app, &project, &desktop, args.dev, devtools, raises)
    };
    if let Some(plugins) = plugins {
        plugins.stop();
    }
    result
}

/// A run can end without coming back from `app.run`: to a signal, and on the Mac
/// always (quitting goes through `exit`). What it still has to do goes here.
static ENDING: OnceLock<(Arc<SharedState>, Option<Arc<Plugins>>)> = OnceLock::new();

extern "C" fn finish() {
    if let Some((state, plugins)) = ENDING.get() {
        state.flush();
        if let Some(plugins) = plugins {
            plugins.stop();
        }
    }
}

/// The write end, for the handler: all it may do is hand the signal over.
static SIGNALS: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

extern "C" fn on_signal(sig: libc::c_int) {
    use std::sync::atomic::Ordering;
    let byte = sig as u8;
    // SAFETY: write is async-signal-safe; a failure leaves the signal unanswered.
    unsafe {
        libc::write(SIGNALS.load(Ordering::Relaxed), (&raw const byte).cast(), 1);
    }
}

/// Have `finish` run at `exit` and on SIGTERM and SIGINT. After those the signal
/// is raised again, so the process still dies of it, as whoever sent it expects.
fn end_of_run(state: Arc<SharedState>, plugins: Option<Arc<Plugins>>) {
    use std::io::Read;
    use std::os::fd::IntoRawFd;
    let _ = ENDING.set((state, plugins));
    // SAFETY: `finish` is a plain function that lives as long as the process.
    unsafe {
        libc::atexit(finish);
    }
    let Ok((mut heard, tell)) = std::os::unix::net::UnixStream::pair() else {
        return;
    };
    SIGNALS.store(tell.into_raw_fd(), std::sync::atomic::Ordering::Relaxed);
    let spawned = std::thread::Builder::new().name("signals".into()).spawn(move || {
        let mut byte = [0u8];
        if heard.read_exact(&mut byte).is_ok() {
            let sig = libc::c_int::from(byte[0]);
            // SAFETY: plain calls. Default first: a second signal ends a stuck `finish`.
            unsafe { libc::signal(sig, libc::SIG_DFL) };
            finish();
            unsafe { libc::raise(sig) };
        }
    });
    if spawned.is_err() {
        return;
    }
    for sig in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: the handler only writes to a descriptor that is never closed.
        unsafe {
            // What started this asked for it to be ignored (nohup, `&` in a script).
            if libc::signal(sig, on_signal as *const () as libc::sighandler_t) == libc::SIG_IGN {
                libc::signal(sig, libc::SIG_IGN);
            }
        }
    }
}

/// One run per identity: its sockets are found by name, so a second one would
/// take them from the first. Held for the life of the process (the kernel lets
/// go at any death, so what a crash leaves behind is still cleaned up by the
/// next run). `Err` says who holds it.
fn one_instance(runtime: &std::path::Path) -> anyhow::Result<Result<std::fs::File, String>> {
    use std::io::{Read, Seek, Write};
    use std::os::fd::AsRawFd;
    // Not truncated by opening: that would erase the pid of the one holding it.
    let mut lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(runtime.join("instance.lock"))?;
    let fd = lock.as_raw_fd();
    // SAFETY: a valid descriptor, kept open for as long as the lock is wanted.
    let take = || unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } == 0;
    let mut taken = take();
    if !taken {
        let mut pid = String::new();
        lock.read_to_string(&mut pid)?;
        let pid = pid.trim().to_string();
        // With its runner gone, all that holds it is the run's plugins stopping (outside.rs).
        // Waited for, not refused: that run is over, as whoever is restarting it knows.
        let until = std::time::Instant::now() + plugins::STOPPING * 2;
        while !taken && is_gone(&pid) && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
            taken = take();
        }
        if !taken {
            return Ok(Err(pid));
        }
    }
    lock.set_len(0)?;
    lock.rewind()?;
    write!(lock, "{}", std::process::id())?;
    Ok(Ok(lock))
}

fn is_gone(pid: &str) -> bool {
    // SAFETY: signal 0 only asks whether it is there.
    pid.parse().is_ok_and(|pid: i32| unsafe { libc::kill(pid, 0) } != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH))
}

/// A second run of a running app: it opens the first one's window if the app
/// offers that and nothing more specific was asked of this run, else it says
/// what to do. One started for an intent has nothing to do: whoever started it is
/// delivering, and now finds the first.
fn hand_over(project: &Project, args: &RunArgs, running: &str) -> anyhow::Result<()> {
    let name = &project.name;
    if args.for_intent.is_some() {
        log::info!("{name}: already running (pid {running}), the intent goes there");
        return Ok(());
    }
    let empty = serde_json::json!({});
    let open = project.intents.iter().find(|i| i.name == "open" && i.check(&empty).is_ok());
    if args.plain && open.is_some() {
        intents::deliver_when_up(project, "open", &empty)
            .map_err(|e| anyhow::anyhow!("{name} is already running (pid {running}) and did not open: {e}"))?;
        log::info!("{name}: already running (pid {running}), asked it to open");
        return Ok(());
    }
    anyhow::bail!("{name} is already running (pid {running}); stop it first, or give this one its own identity with --name")
}

#[cfg(feature = "gpui")]
fn run_gpui(
    app: tessela::host::App,
    project: &Project,
    desktop: &Arc<Desktop>,
    dev: bool,
    devtools: Option<Arc<Devtools>>,
    raises: crossbeam_channel::Receiver<()>,
) -> anyhow::Result<()> {
    use tessela::gpui::{Shell, Theme};
    let images = Arc::new(desktop.images(Some(project.root.clone())));
    let mut shell = Shell::new(project.name.clone());
    shell.font = project.font.clone();
    shell.theme = Theme {
        dark: theme_tokens(&project.theme.dark),
        light: theme_tokens(&project.theme.light),
    };
    shell.images = Arc::new(move |src| images.resolve(src));
    shell.dev_placement = dev;
    shell.scheme = Some(desktop.context.color_scheme());
    shell.raise = Some(raises);
    shell.inspector = devtools.map(|d| tessela::gpui::Inspector(d));
    app.run(shell)
}

/// The GTK renderer (docs/spikes/gtk4-renderer.md): the renderer of a
/// build without `gpui`, else picked with `TESSELA_RENDERER=gtk`.
fn gtk_wanted() -> bool {
    cfg!(feature = "gtk")
        && (!cfg!(feature = "gpui") || std::env::var("TESSELA_RENDERER").as_deref() == Ok("gtk"))
}

#[cfg(feature = "gtk")]
fn run_gtk(
    app: tessela::host::App,
    project: &Project,
    desktop: &Arc<Desktop>,
    dev: bool,
    raises: crossbeam_channel::Receiver<()>,
    devtools: Option<Arc<Devtools>>,
) -> anyhow::Result<()> {
    use tessela::gtk::{Shell, Theme};
    let mut shell = Shell::new(project.name.clone());
    shell.font = project.font.clone();
    shell.theme = Theme {
        dark: theme_tokens(&project.theme.dark),
        light: theme_tokens(&project.theme.light),
    };
    shell.dev_placement = dev;
    shell.scheme = Some(desktop.context.color_scheme());
    let images = Arc::new(desktop.images(Some(project.root.clone())));
    shell.images = Arc::new(move |src| images.resolve(src));
    shell.raise = Some(raises);
    shell.inspector = devtools.map(|d| tessela::host::inspect::Inspector(d));
    app.run(shell)
}

#[cfg(not(feature = "gtk"))]
fn run_gtk(
    _: tessela::host::App,
    _: &Project,
    _: &Arc<Desktop>,
    _: bool,
    _: crossbeam_channel::Receiver<()>,
    _: Option<Arc<Devtools>>,
) -> anyhow::Result<()> {
    unreachable!("gtk_wanted is false without the feature")
}

/// The desktop's `colorScheme` setting goes over what the system says, for the
/// shell and for `ctx.colorScheme()` alike.
fn follow_scheme_setting(context: Arc<tessela::desktop::Context>) {
    let watch = broker::watching(serde_json::json!({ "op": "settings-watch", "app": "" }), move |s| {
        context.choose_scheme(s["global"]["colorScheme"].as_str().filter(|v| *v != "auto").map(str::to_string));
    });
    if let Err(e) = watch {
        log::warn!("settings: {e}");
    }
}

#[cfg(not(feature = "gpui"))]
fn run_gpui(
    _: tessela::host::App,
    _: &Project,
    _: &Arc<Desktop>,
    _: bool,
    _: Option<Arc<Devtools>>,
    _: crossbeam_channel::Receiver<()>,
) -> anyhow::Result<()> {
    anyhow::bail!("built without the `gpui` feature; use --headless")
}

/// The whole command line, without the program name: what `tessela` runs,
/// and what `tessela-framework` runs for an app's executable.
pub fn main(args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    init_log();
    let args: Vec<String> = args.collect();
    let (command, rest) = args.split_first().map_or((None, &[][..]), |(c, rest)| (Some(c.as_str()), rest));
    // Not a mistake, and not a reason to start anything. `run` takes its flags in
    // any order; elsewhere what follows is data, so only the first word counts,
    // and devtools has a usage of its own.
    let help = |a: &String| a == "-h" || a == "--help";
    let asked = match command {
        Some("devtools") => false,
        Some("run") => rest.iter().any(help),
        _ => rest.first().is_some_and(help),
    };
    if asked {
        println!("{USAGE}");
        return Ok(());
    }
    let mut args = rest.iter().cloned();
    match command {
        Some("run") => run(run_args(args)?),
        Some("provider") => providers::run(args.next().as_deref().unwrap_or_default()),
        Some("broker") => broker::run(),
        Some("bridge") => bridge::run(),
        Some("open") => native::open(args),
        Some("wrap") => wrap::wrap(args),
        Some("unwrap") => wrap::unwrap(args),
        Some("catalog") => catalog::client(args),
        Some("gate") => gate::run(std::path::Path::new(&args.next().unwrap_or_default())),
        Some("permissions") => broker::client(args),
        Some("settings") => broker::settings_client(args),
        Some("devtools") => {
            // Piped into `head`: exit quietly instead of panicking. (Only
            // here: the runner must survive writes to closed sockets.)
            // SAFETY: restoring the default disposition of one signal.
            unsafe {
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
            }
            devtools::client(args)
        }
        Some("-h" | "--help") | None => {
            println!("{USAGE}");
            Ok(())
        }
        Some(other) => anyhow::bail!("unknown command {other}\n{USAGE}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_run_finds_the_first_holding_on() {
        let dir = std::env::temp_dir().join(format!("tessela-instance-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = one_instance(&dir).unwrap().unwrap();
        assert_eq!(one_instance(&dir).unwrap().unwrap_err(), std::process::id().to_string());
        assert!(one_instance(&dir).unwrap().is_err(), "asking does not take it either");
        drop(first);
        assert!(one_instance(&dir).unwrap().is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
