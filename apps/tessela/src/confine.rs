//! What keeps a confined app in (docs/adr/0024): Landlock, on Linux, through
//! the system calls themselves, because the crates do not know its newest right.
//!
//! A domain is a list of what may be done, and everything else of the kinds it
//! handles is refused to the process and to whatever it starts, for good. The
//! kernel says which kinds it knows (the ABI); what it does not know stays open,
//! and [`Statement`] says so.
//!
//! What a domain is given is read here, in one place. A runner reads the system,
//! its project and its fonts, writes only its own state, opens the GPU, and connects
//! to two things: its compositor and `services/` (outside.rs says who is there).
//! It executes nothing. Not the broker, `gated/`, the session bus or Hyprland's
//! socket: they have no rule, so connecting to them is `EACCES`.
//!
//! Landlock does not stop `stat`, `chmod`, `chown`, `readlink` or a walk through a
//! path, and acts only on what is opened after it: what was already open stays open.
//! Nor does it stop UDP, or sockets of any other family. A seccomp filter takes what
//! of that can be told by the call alone: see [`linux::filter`]. `stat` and the walk
//! stay: nothing runs without them, so names and sizes can still be seen.

// The rights and the rules are only used where there is a kernel to give them to.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::ffi::CStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::project::{Project, Trust};

const EXECUTE: u64 = 1 << 0;
const WRITE_FILE: u64 = 1 << 1;
const READ_FILE: u64 = 1 << 2;
const READ_DIR: u64 = 1 << 3;
const REMOVE_DIR: u64 = 1 << 4;
const REMOVE_FILE: u64 = 1 << 5;
const MAKE_DIR: u64 = 1 << 7;
const MAKE_REG: u64 = 1 << 8;
const MAKE_SOCK: u64 = 1 << 9;
const REFER: u64 = 1 << 13;
const TRUNCATE: u64 = 1 << 14;
const IOCTL_DEV: u64 = 1 << 15;
/// `LANDLOCK_ACCESS_FS_RESOLVE_UNIX`: connecting to a Unix socket by its path.
const RESOLVE_UNIX: u64 = 1 << 16;

const READ: u64 = READ_FILE | READ_DIR;
const RUN: u64 = READ | EXECUTE;
const WRITE: u64 = READ | WRITE_FILE | TRUNCATE | MAKE_REG | MAKE_DIR | REMOVE_FILE | REMOVE_DIR | REFER;
const DEVICE: u64 = READ | WRITE_FILE | IOCTL_DEV;
/// All that a rule on something other than a directory can hold.
const ON_A_FILE: u64 = EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE | IOCTL_DEV | RESOLVE_UNIX;

const NET_BIND_TCP: u64 = 1 << 0;
const NET_CONNECT_TCP: u64 = 1 << 1;
const SCOPE_ABSTRACT_UNIX: u64 = 1 << 0;
const SCOPE_SIGNAL: u64 = 1 << 1;

/// The rights a kernel of this ABI knows. It refuses a ruleset naming any other.
fn fs_rights(abi: u32) -> u64 {
    let mut rights = (1 << 13) - 1;
    for (since, right) in [(2, REFER), (3, TRUNCATE), (5, IOCTL_DEV), (9, RESOLVE_UNIX)] {
        if abi >= since {
            rights |= right;
        }
    }
    rights
}

fn net_rights(abi: u32) -> u64 {
    if abi >= 4 { NET_BIND_TCP | NET_CONNECT_TCP } else { 0 }
}

fn scopes(abi: u32) -> u64 {
    if abi >= 6 { SCOPE_ABSTRACT_UNIX | SCOPE_SIGNAL } else { 0 }
}

/// Whether this process is inside a domain: it does not try to start what must
/// run outside of one, which would be confined too.
static ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// What is enforced on this run, for the log and for `tessela devtools overview`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Statement {
    pub confined: bool,
    /// By what, or why not.
    pub how: String,
    pub enforced: Vec<String>,
    /// What stays open on this kernel, and what that means.
    pub open: Vec<String>,
}

impl Statement {
    fn none(how: String) -> Self {
        Self { confined: false, how, enforced: vec![], open: vec![] }
    }

    fn at(abi: u32) -> Self {
        let mut enforced = vec![
            "files read, written and executed".to_string(),
            "TCP connect and bind".to_string(),
            "abstract Unix sockets and signals to other processes".to_string(),
            "connecting to Unix sockets by path".to_string(),
        ];
        let mut open = vec![];
        let mut by = |abi_needed: u32, what: &'static str, otherwise: &'static str| {
            if abi >= abi_needed {
                enforced.push(what.to_string());
            } else {
                open.push(otherwise.to_string());
            }
        };
        by(
            if cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) { 0 } else { u32::MAX },
            "sockets other than Unix ones, chmod, chown, extended attributes, the kernel's keyrings, typing into a terminal, io_uring",
            "sockets other than Unix ones, chmod, chown, extended attributes, the kernel's keyrings, typing into a terminal and io_uring (no filter for this processor): UDP goes anywhere",
        );
        Self { confined: true, how: format!("Landlock ABI {abi}"), enforced, open }
    }

    /// One line, for a person.
    pub fn line(&self) -> String {
        let mut line = if self.confined {
            format!("confined by {}: {}", self.how, self.enforced.join(", "))
        } else {
            format!("NOT confined: {}", self.how)
        };
        if !self.open.is_empty() {
            line += &format!("; NOT enforced: {}", self.open.join("; "));
        }
        line
    }
}

/// The directories that hold the system: read by all, written by root, and they
/// are what a program needs to be a program. Whichever exist, on whichever distro.
/// `/run/opengl-driver` and `~/.nix-profile` lead into the store, and walking to
/// it is not restricted.
pub const SYSTEM: [&str; 13] = [
    "/usr",
    "/lib",
    "/lib32",
    "/lib64",
    "/bin",
    "/sbin",
    "/opt",
    "/etc",
    "/sys",
    "/nix/store",
    "/gnu/store",
    "/var/cache/fontconfig",
    "/var/lib/flatpak/exports/share",
];

/// Devices anything may open; none of them holds anything.
const HARMLESS: [&str; 4] = ["/dev/null", "/dev/zero", "/dev/urandom", "/dev/random"];

/// All of `/proc` lets it read the command line of every process, and so does all
/// of `/proc/self` for the machine's sockets, its `net` being theirs (and in `task`
/// again). Rules on what is under it hold while the kernel keeps those entries, so
/// they are kept open: by [`Ruleset`] for the runner, across exec for a provider.
const PROC: [&CStr; 19] = [
    c"/proc/self/auxv",
    c"/proc/self/cgroup",
    c"/proc/self/cmdline",
    c"/proc/self/comm",
    c"/proc/self/fd",
    c"/proc/self/fdinfo",
    c"/proc/self/limits",
    c"/proc/self/maps",
    c"/proc/self/mountinfo",
    c"/proc/self/stat",
    c"/proc/self/statm",
    c"/proc/self/status",
    c"/proc/cpuinfo",
    c"/proc/meminfo",
    c"/proc/loadavg",
    c"/proc/stat",
    c"/proc/uptime",
    c"/proc/version",
    c"/proc/sys/kernel/hostname",
];

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn home() -> PathBuf {
    env_path("HOME").unwrap_or_default()
}

/// Directories the environment names for libraries, icons and fonts, except for
/// any in the home, where anything may be, or holding it or the runtime directory.
/// What leads out of the home, like `~/.nix-profile/share`, counts for where it leads.
fn from_environment() -> Vec<PathBuf> {
    let home = home().canonicalize().unwrap_or_default();
    let runtime = env_path("XDG_RUNTIME_DIR").and_then(|d| d.canonicalize().ok()).unwrap_or_default();
    ["XDG_DATA_DIRS", "XDG_CONFIG_DIRS", "LD_LIBRARY_PATH"]
        .iter()
        .filter_map(|v| std::env::var_os(v))
        .flat_map(|v| std::env::split_paths(&v).collect::<Vec<_>>())
        .filter_map(|d| d.canonicalize().ok())
        .filter(|d| !d.starts_with(&home) && !home.starts_with(d) && !runtime.starts_with(d))
        .collect()
}

/// A user's fonts, icons and font settings: only those of the home.
fn user_looks() -> Vec<PathBuf> {
    let home = home();
    let config = env_path("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
    let data = env_path("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share"));
    vec![
        config.join("fontconfig"),
        home.join(".config/fontconfig"),
        data.join("fonts"),
        data.join("icons"),
        home.join(".local/share/fonts"),
        home.join(".local/share/icons"),
        home.join(".fonts"),
        home.join(".icons"),
    ]
}

/// What a plugin that is an app's own `[provider]` works with.
#[derive(Debug, Clone)]
pub struct PluginRules {
    pub root: PathBuf,
    pub data: PathBuf,
    pub gated: PathBuf,
}

/// What a sidecar's command may reach: see `Ruleset::for_command`.
#[derive(Debug, Clone)]
pub struct CommandRules {
    pub program: PathBuf,
    pub reads: Vec<PathBuf>,
    pub writes: Vec<PathBuf>,
    pub tmp: PathBuf,
    pub net: bool,
}

/// The first ABI that shuts what a confined app reaches by a socket's path: the
/// session bus, the compositor's IPC, other apps' providers. Below it, the app would
/// be called confined and could ask any of them to act for it.
const ABI_THAT_HOLDS: u32 = 9;

/// A confined app runs confined, or does not run: nobody reads a warning in a log,
/// and the default level is the one nobody chose.
fn holds(name: &str, found: Result<u32, String>) -> anyhow::Result<u32> {
    let why = match found {
        Ok(abi) if abi >= ABI_THAT_HOLDS => return Ok(abi),
        Ok(abi) => format!("this kernel has Landlock ABI {abi}"),
        Err(why) => why,
    };
    anyhow::bail!(
        "{name} is a confined app and cannot be confined here: {why}, and it takes ABI {ABI_THAT_HOLDS} to keep it from the session bus, the compositor and other apps' providers. Nothing was started: it needs a newer kernel, with Landlock enabled"
    )
}

/// A manifest that says `trusted` is how an app leaves all of this, and it is the
/// app that wrote it. Someone has to agree, once, for this app in this folder, before
/// anything of it runs. `system` needs no one: only what comes with Tessela can say it.
pub fn let_run(project: &Project) -> anyhow::Result<()> {
    use crate::broker::{self, Denial, RUN_TITLE, RUN_UNCONFINED, TESSELA};
    if project.trust != Trust::Trusted {
        return Ok(());
    }
    let (name, here) = (&project.name, project.root.display());
    let scope = broker::run_scope(&project.root);
    let decided = serde_json::json!({ "op": "decided", "app": name, "provider": TESSELA, "permission": RUN_UNCONFINED, "scope": scope });
    if broker::request(&decided).is_ok_and(|saved| saved["allow"].is_null()) {
        eprintln!("{name} asks to run without a sandbox, with access to all that is yours. Waiting for an answer, in Settings or by `tessela permissions pending`");
        for w in &project.widgets {
            for command in w.commands() {
                eprintln!("  its widget {} runs: {command}", w.name);
            }
        }
        for i in project.intents.iter().filter_map(|i| Some((&i.name, i.run.as_ref()?))) {
            eprintln!("  its intent {} runs: {}", i.0, i.1.join(" "));
        }
    }
    let question = broker::question(name, TESSELA, "run", RUN_UNCONFINED, RUN_TITLE, &scope);
    let verdict = broker::request(&question).map_or(Err(Denial::Broker), |reply| Denial::of_reply(&reply));
    match verdict {
        Ok(()) => Ok(()),
        Err(Denial::Kept) => anyhow::bail!(
            "{name} asks to run without a sandbox, and the answer kept is no. To be asked again: tessela permissions revoke {name} {TESSELA} {RUN_UNCONFINED} '{scope}'"
        ),
        Err(Denial::Person) => anyhow::bail!("{name} asks to run without a sandbox, and the answer was no"),
        Err(_) => anyhow::bail!(
            "{name} asks to run without a sandbox, and nobody could answer here. If you trust what is in {here}: tessela permissions approve '{here}'"
        ),
    }
}

/// What this run will be, and the domain to go into when it is time. `None`
/// when it will not be confined, and [`Statement`] says why.
pub fn prepare(project: &mut Project, services: &Path) -> anyhow::Result<(Statement, Option<Ruleset>)> {
    let trust = match project.trust {
        Trust::Confined => None,
        Trust::Trusted => Some("trusted"),
        Trust::System => Some("system"),
    };
    if let Some(trust) = trust {
        return Ok((Statement::none(format!("this app is {trust}")), None));
    }
    let abi = match available() {
        // No sandbox to go by yet on this platform: the statement says so, in the log and the overview.
        Err(why) if !cfg!(target_os = "linux") => return Ok((Statement::none(why), None)),
        found => holds(&project.name, found)?,
    };
    let rules = Ruleset::for_runner(project, services, abi)?;
    let root = project.root.clone();
    let data = project.data_dir();
    for plugin in project.plugins.values_mut() {
        // Set only on its own [provider]: the rest are official, and stay out.
        if let Some(gated) = plugin.services_dir.clone() {
            plugin.sandbox = Some(PluginRules { root: root.clone(), data: data.clone(), gated });
        }
    }
    Ok((Statement::at(abi), Some(rules)))
}

#[cfg(target_os = "linux")]
pub use linux::Ruleset;
#[cfg(not(target_os = "linux"))]
pub use other::Ruleset;

#[cfg(target_os = "linux")]
use linux::available;
#[cfg(not(target_os = "linux"))]
use other::available;

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io::Error;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;

    use super::*;

    const CREATE_RULESET_VERSION: libc::c_uint = 1;
    const RULE_PATH_BENEATH: libc::c_int = 1;

    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
        handled_access_net: u64,
        scoped: u64,
    }

    #[repr(C, packed)]
    struct PathBeneath {
        allowed_access: u64,
        parent_fd: i32,
    }

    /// The kernel's ABI, or why there is none to use.
    pub fn available() -> Result<u32, String> {
        // SAFETY: with this flag and no attributes, it only answers.
        let abi = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, std::ptr::null::<RulesetAttr>(), 0usize, CREATE_RULESET_VERSION) };
        if abi >= 1 {
            return Ok(abi as u32);
        }
        Err(match Error::last_os_error().raw_os_error() {
            Some(libc::ENOSYS) => "this kernel has no Landlock".to_string(),
            Some(libc::EOPNOTSUPP) => "Landlock is built into this kernel but not enabled (lsm=)".to_string(),
            _ => format!("Landlock cannot be used here: {}", Error::last_os_error()),
        })
    }

    /// A domain being described. Going in cannot be undone.
    pub struct Ruleset {
        fd: OwnedFd,
        abi: u32,
        /// See [`PROC`]: to keep the entries the rules are on.
        held: Vec<File>,
        /// Whether its programs may open a network socket: see [`filter`].
        net: bool,
        /// For the runner's caches, in its own state: its environment says so only
        /// when going in, so that what stays out does not hear of it.
        cache: Option<PathBuf>,
    }

    impl Ruleset {
        fn new(abi: u32) -> anyhow::Result<Self> {
            Self::with_net(abi, false)
        }

        /// With `net`, TCP is not handled, so it stays open.
        fn with_net(abi: u32, net: bool) -> anyhow::Result<Self> {
            // Here, since `restrict` may be running where nothing can be built.
            filter(net);
            let handled_net = if net { 0 } else { net_rights(abi) };
            let attr = RulesetAttr { handled_access_fs: fs_rights(abi), handled_access_net: handled_net, scoped: scopes(abi) };
            // SAFETY: a valid attribute of the size given.
            let fd = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, &raw const attr, size_of::<RulesetAttr>(), 0) };
            anyhow::ensure!(fd >= 0, "landlock_create_ruleset: {}", Error::last_os_error());
            // SAFETY: the kernel just gave it, and with O_CLOEXEC.
            Ok(Self { fd: unsafe { OwnedFd::from_raw_fd(fd as RawFd) }, abi, held: vec![], net, cache: None })
        }

        fn add(&self, file: &File, rights: u64) -> anyhow::Result<()> {
            let meta = file.metadata()?;
            let rights = rights & fs_rights(self.abi) & if meta.is_dir() { !0 } else { ON_A_FILE };
            // What this kernel does not know: it would refuse an empty rule.
            if rights == 0 {
                return Ok(());
            }
            let rule = PathBeneath { allowed_access: rights, parent_fd: file.as_raw_fd() };
            // SAFETY: a valid rule of the type given, on descriptors that are open.
            let added = unsafe { libc::syscall(libc::SYS_landlock_add_rule, self.fd.as_raw_fd(), RULE_PATH_BENEATH, &raw const rule, 0) };
            anyhow::ensure!(added == 0, "landlock_add_rule: {}", Error::last_os_error());
            Ok(())
        }

        fn open(path: &Path) -> Option<File> {
            File::options().read(true).custom_flags(libc::O_PATH).open(path).ok()
        }

        /// Beneath `path`. What is not there has no rule, so it stays refused.
        fn allow(&mut self, path: impl AsRef<Path>, rights: u64) -> anyhow::Result<()> {
            match Self::open(path.as_ref()) {
                Some(file) => self.add(&file, rights),
                None => Ok(()),
            }
        }

        pub(super) fn for_runner(project: &Project, services: &Path, abi: u32) -> anyhow::Result<Self> {
            let mut r = Self::new(abi)?;
            for dir in SYSTEM {
                r.allow(dir, READ)?;
            }
            for dir in from_environment().into_iter().chain(user_looks()) {
                r.allow(dir, READ)?;
            }
            for dir in std::iter::once(&project.root).chain(project.imports.values()) {
                let home = home().canonicalize().unwrap_or_default();
                anyhow::ensure!(!home.starts_with(dir), "{} would bring the whole home into the sandbox: a project needs its own folder", dir.display());
                r.allow(dir, READ)?;
            }
            r.allow(std::env::current_exe()?, READ_FILE)?;
            for entry in PROC {
                if let Some(file) = Self::open(Path::new(OsStr::from_bytes(entry.to_bytes()))) {
                    r.add(&file, READ)?;
                    r.held.push(file);
                }
            }

            // Its state alone: the data of its provider, beside it, stays with the provider.
            let state = project.state_file();
            let state = state.parent().expect("a state file is in a directory");
            std::fs::create_dir_all(state)?;
            r.allow(state, WRITE)?;
            r.cache = Some(state.join("cache"));

            for dev in HARMLESS {
                r.allow(dev, READ_FILE | WRITE_FILE)?;
            }
            r.allow("/dev/dri", DEVICE)?;
            for nvidia in std::fs::read_dir("/dev").into_iter().flatten().flatten() {
                if nvidia.file_name().to_string_lossy().starts_with("nvidia") {
                    r.allow(nvidia.path(), DEVICE)?;
                }
            }

            // Nothing else: not the runtime directory, whose sockets stay there.
            r.allow(services, RESOLVE_UNIX)?;
            let runtime = env_path("XDG_RUNTIME_DIR").unwrap_or_else(std::env::temp_dir);
            if let Some(wayland) = env_path("WAYLAND_DISPLAY") {
                r.allow(runtime.join(wayland), RESOLVE_UNIX)?;
            } else if let Some(display) = std::env::var("DISPLAY").ok().filter(|d| !d.is_empty()) {
                // With X11, anything connected reads the keyboard of everything else.
                log::warn!("this session is X11: a confined app can still see and type into the others");
                let number = display.split_once(':').map_or("0", |(_, d)| d.split('.').next().unwrap_or("0"));
                r.allow(format!("/tmp/.X11-unix/X{number}"), RESOLVE_UNIX)?;
                if let Some(auth) = env_path("XAUTHORITY") {
                    r.allow(auth, READ_FILE)?;
                }
            }
            Ok(r)
        }

        /// The domain of an app's own `[provider]`: what it needs in order to be
        /// a program, whichever language it is in, its data and its socket. Of `/proc`,
        /// what the runner has, from [`ForChild::enter`]: until the fork its `self` is
        /// someone else. So what it starts has only what is the same for anyone: a
        /// wrapper has to `exec` for the program to have its own.
        pub fn for_plugin(rules: &PluginRules, program: &Path) -> anyhow::Result<Self> {
            let mut r = Self::new(available().map_err(anyhow::Error::msg)?)?;
            for dir in SYSTEM {
                r.allow(dir, RUN)?;
            }
            for dir in from_environment() {
                r.allow(dir, RUN)?;
            }
            r.allow(&rules.root, RUN)?;
            r.allow(found(program), RUN)?;
            std::fs::create_dir_all(&rules.data)?;
            r.allow(&rules.data, WRITE)?;
            r.allow(&rules.gated, READ | MAKE_SOCK | REMOVE_FILE)?;
            for dev in HARMLESS {
                r.allow(dev, READ_FILE | WRITE_FILE)?;
            }
            Ok(r)
        }

        /// The domain of a sidecar's `command` source (docs/adr/0035): what a
        /// program needs to be one, the program, what the manifest says it reads
        /// and writes, a temporary folder of its own, and TCP only with `net`.
        /// Not the rest of the home, nor the runtime directory and its sockets.
        pub fn for_command(command: &CommandRules) -> anyhow::Result<Self> {
            let abi = available().map_err(anyhow::Error::msg)?;
            let mut r = Self::with_net(abi, command.net)?;
            for dir in SYSTEM {
                r.allow(dir, RUN)?;
            }
            for dir in from_environment() {
                r.allow(dir, RUN)?;
            }
            r.allow(found(&command.program), RUN)?;
            for dir in &command.reads {
                r.allow(dir, READ)?;
            }
            for dir in &command.writes {
                r.allow(dir, WRITE)?;
            }
            std::fs::create_dir_all(&command.tmp)?;
            r.allow(&command.tmp, WRITE)?;
            if command.net {
                // Where /etc/resolv.conf leads under systemd-resolved.
                r.allow("/run/systemd/resolve", READ)?;
            }
            for dev in HARMLESS {
                r.allow(dev, READ_FILE | WRITE_FILE)?;
            }
            Ok(r)
        }

        pub fn for_child(&self) -> ForChild {
            ForChild { ruleset: self.fd.as_raw_fd(), read: READ & fs_rights(self.abi), net: self.net }
        }

        /// This process goes in. Only with one thread: others would stay out.
        pub fn enter(mut self) -> anyhow::Result<()> {
            if let Some(cache) = self.cache.take() {
                // SAFETY: the caller's one thread is the only one.
                unsafe {
                    std::env::set_var("MESA_SHADER_CACHE_DIR", cache.join("mesa"));
                    std::env::set_var("__GL_SHADER_DISK_CACHE_PATH", cache.join("nvidia"));
                    std::env::set_var("XDG_CACHE_HOME", cache);
                }
            }
            restrict(self.fd.as_raw_fd(), self.net).map_err(|e| anyhow::anyhow!("entering the sandbox: {e}"))?;
            ACTIVE.store(true, Ordering::Relaxed);
            std::mem::forget(self.held);
            Ok(())
        }
    }

    /// What the child of a fork needs to go into a [`Ruleset`], which has to outlive it.
    #[derive(Clone, Copy)]
    pub struct ForChild {
        ruleset: RawFd,
        read: u64,
        net: bool,
    }

    impl ForChild {
        /// Only system calls, as this runs between fork and exec. The rules go on the
        /// ruleset of this spawn alone. The descriptors are not closed on exec, so
        /// that the entries last: they read nothing, and what closes them loses
        /// access to the entries, nothing else.
        pub fn enter(self) -> std::io::Result<()> {
            for entry in PROC {
                // SAFETY: a string that ends, and a stat for it to fill.
                unsafe {
                    let file = libc::open(entry.as_ptr(), libc::O_PATH);
                    if file < 0 {
                        continue;
                    }
                    let mut stat: libc::stat = std::mem::zeroed();
                    if libc::fstat(file, &raw mut stat) != 0 {
                        return Err(Error::last_os_error());
                    }
                    let is_dir = stat.st_mode & libc::S_IFMT == libc::S_IFDIR;
                    let rights = self.read & if is_dir { !0 } else { ON_A_FILE };
                    let rule = PathBeneath { allowed_access: rights, parent_fd: file };
                    if libc::syscall(libc::SYS_landlock_add_rule, self.ruleset, RULE_PATH_BENEATH, &raw const rule, 0) != 0 {
                        return Err(Error::last_os_error());
                    }
                }
            }
            restrict(self.ruleset, self.net)
        }
    }

    /// Where a program named by the command is, for a rule on it: it may be
    /// installed anywhere, say in a version manager's folder in the home.
    fn found(program: &Path) -> PathBuf {
        let path = std::env::var_os("PATH").unwrap_or_default();
        (program.components().count() == 1)
            .then(|| std::env::split_paths(&path).map(|d| d.join(program)).find(|p| p.is_file()))
            .flatten()
            .unwrap_or_else(|| program.to_path_buf())
    }

    /// Only system calls, once [`filter`] is built: this also runs between fork and exec.
    pub fn restrict(ruleset: RawFd, net: bool) -> std::io::Result<()> {
        let filter = filter(net);
        let program = libc::sock_fprog { len: filter.len() as u16, filter: filter.as_ptr().cast_mut() };
        // SAFETY: plain system calls, with a program that stays where it is.
        unsafe {
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(Error::last_os_error());
            }
            // chmod does nothing in here, so what it makes must be private to begin with.
            libc::umask(0o077);
            if !filter.is_empty() && libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &raw const program) != 0 {
                return Err(Error::last_os_error());
            }
            if libc::syscall(libc::SYS_landlock_restrict_self, ruleset, 0) != 0 {
                return Err(Error::last_os_error());
            }
        }
        Ok(())
    }

    #[cfg(target_arch = "x86_64")]
    const ARCH: u32 = 0xC000_003E;
    #[cfg(target_arch = "aarch64")]
    const ARCH: u32 = 0xC000_00B7;

    const NUMBER_AT: u32 = 0;
    const ARCH_AT: u32 = 4;
    const ARG0_AT: u32 = 16;
    const ARG1_AT: u32 = 24;

    fn load(at: u32) -> libc::sock_filter {
        libc::sock_filter { code: 0x20, jt: 0, jf: 0, k: at }
    }

    /// Goes on past `then` instructions if it is, past `or_else` if it is not.
    fn is(value: u32, then: u8, or_else: u8) -> libc::sock_filter {
        libc::sock_filter { code: 0x15, jt: then, jf: or_else, k: value }
    }

    fn allow() -> libc::sock_filter {
        libc::sock_filter { code: 0x06, jt: 0, jf: 0, k: libc::SECCOMP_RET_ALLOW }
    }

    fn fail(errno: i32) -> libc::sock_filter {
        libc::sock_filter { code: 0x06, jt: 0, jf: 0, k: libc::SECCOMP_RET_ERRNO | errno as u32 }
    }

    /// What Landlock does not handle and a call shows by itself:
    /// - a socket that is not a Unix one, since it handles TCP and only that: UDP
    ///   would go anywhere, netlink shows the machine. With `net` (a sidecar's
    ///   command that says so), IPv4 and IPv6 ones too, UDP with them, since
    ///   a name is looked up over it: TCP is then not handled either;
    /// - changing what a file allows, anywhere, which it says openly it does not stop.
    ///   `chmod` says it worked and does nothing: a program sets a mode on what it just
    ///   made, and there the umask already made it private. What it says of `chown` and
    ///   attributes is true, since nobody has a reason to use them here;
    /// - the kernel's keyrings: of the user, whatever the files say;
    /// - `TIOCSTI` and `TIOCLINUX`, which type into a terminal, and one it may have open;
    /// - io_uring, which does in the kernel what this filter would see done in a call.
    ///
    /// Elsewhere there is no filter; [`Statement`] says so.
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    fn filter(net: bool) -> &'static [libc::sock_filter] {
        static FILTERS: [std::sync::OnceLock<Vec<libc::sock_filter>>; 2] = [std::sync::OnceLock::new(), std::sync::OnceLock::new()];
        FILTERS[net as usize].get_or_init(|| {
            use libc::{EPERM, ENOSYS};
            let mut calls: Vec<(libc::c_long, i32)> = vec![
                (libc::SYS_fchmod, 0),
                (libc::SYS_fchmodat, 0),
                (FCHMODAT2, 0),
                (libc::SYS_fchown, EPERM),
                (libc::SYS_fchownat, EPERM),
                (libc::SYS_setxattr, EPERM),
                (libc::SYS_lsetxattr, EPERM),
                (libc::SYS_fsetxattr, EPERM),
                (SETXATTRAT, EPERM),
                (libc::SYS_removexattr, EPERM),
                (libc::SYS_lremovexattr, EPERM),
                (libc::SYS_fremovexattr, EPERM),
                (REMOVEXATTRAT, EPERM),
                (libc::SYS_keyctl, EPERM),
                (libc::SYS_add_key, EPERM),
                (libc::SYS_request_key, EPERM),
                (libc::SYS_io_uring_setup, ENOSYS),
                (libc::SYS_io_uring_enter, ENOSYS),
                (libc::SYS_io_uring_register, ENOSYS),
            ];
            // aarch64 was born without these.
            #[cfg(target_arch = "x86_64")]
            calls.extend([(libc::SYS_chmod, 0), (libc::SYS_chown, EPERM), (libc::SYS_lchown, EPERM)]);

            // Another architecture's numbers mean other calls.
            let mut f = vec![load(ARCH_AT), is(ARCH, 1, 0), fail(ENOSYS), load(NUMBER_AT)];
            #[cfg(target_arch = "x86_64")]
            f.extend([libc::sock_filter { code: 0x35, jt: 0, jf: 1, k: 0x4000_0000 }, fail(ENOSYS)]);
            for (call, errno) in calls {
                f.extend([is(call as u32, 0, 1), fail(errno)]);
            }
            let families: &[libc::c_int] = if net { &[libc::AF_UNIX, libc::AF_INET, libc::AF_INET6] } else { &[libc::AF_UNIX] };
            let n = families.len() as u8;
            f.extend([is(libc::SYS_socket as u32, 1, 0), is(libc::SYS_socketpair as u32, 0, n + 3), load(ARG0_AT)]);
            for (i, family) in (0..).zip(families) {
                // Past the other families and the refusal, to the allowing.
                f.push(is(*family as u32, n - i, 0));
            }
            f.extend([
                fail(libc::EACCES),
                allow(),
                is(libc::SYS_ioctl as u32, 0, 5),
                load(ARG1_AT),
                is(libc::TIOCSTI as u32, 2, 0),
                is(libc::TIOCLINUX as u32, 1, 0),
                allow(),
                fail(EPERM),
                allow(),
            ]);
            f
        })
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    fn filter(_: bool) -> &'static [libc::sock_filter] {
        &[]
    }

    // Newer than some kernels and C libraries: the numbers are the same on both.
    const FCHMODAT2: libc::c_long = 452;
    const SETXATTRAT: libc::c_long = 463;
    const REMOVEXATTRAT: libc::c_long = 466;

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_filter_fits_its_program_and_ends_by_allowing() {
            for net in [false, true] {
                let f = filter(net);
                if cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
                    assert!(f.len() < u16::MAX as usize);
                    assert_eq!(f.last().unwrap().k, libc::SECCOMP_RET_ALLOW);
                }
            }
            if cfg!(any(target_arch = "x86_64", target_arch = "aarch64")) {
                assert_eq!(filter(true).len(), filter(false).len() + 2, "IPv4 and IPv6 with net");
            }
        }
    }
}

/// Only the types: on these platforms [`prepare`] never gets to a ruleset.
#[cfg(not(target_os = "linux"))]
mod other {
    use super::*;

    pub fn available() -> Result<u32, String> {
        Err("this platform has no sandbox for it yet".to_string())
    }

    pub struct Ruleset;

    impl Ruleset {
        pub(super) fn for_runner(_: &Project, _: &Path, _: u32) -> anyhow::Result<Self> {
            anyhow::bail!("no sandbox on this platform")
        }

        pub fn for_plugin(_: &PluginRules, _: &Path) -> anyhow::Result<Self> {
            anyhow::bail!("no sandbox on this platform")
        }

        pub fn for_command(_: &CommandRules) -> anyhow::Result<Self> {
            anyhow::bail!("no sandbox on this platform")
        }

        pub fn enter(self) -> anyhow::Result<()> {
            anyhow::bail!("no sandbox on this platform")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kernel_is_asked_only_for_what_it_knows() {
        assert_eq!(fs_rights(1), (1 << 13) - 1);
        assert_eq!(fs_rights(1) & (REFER | TRUNCATE | IOCTL_DEV | RESOLVE_UNIX), 0);
        assert_eq!(fs_rights(2) & REFER, REFER);
        assert_eq!(fs_rights(4) & IOCTL_DEV, 0);
        assert_eq!(fs_rights(8) & RESOLVE_UNIX, 0);
        assert_eq!(fs_rights(9) & RESOLVE_UNIX, RESOLVE_UNIX);
        assert_eq!(net_rights(3), 0);
        assert_eq!(net_rights(4), NET_BIND_TCP | NET_CONNECT_TCP);
        assert_eq!(scopes(5), 0);
        assert_eq!(scopes(6), SCOPE_ABSTRACT_UNIX | SCOPE_SIGNAL);
    }

    #[test]
    fn rights_of_a_file_are_a_subset_of_those_of_a_directory() {
        assert_eq!(ON_A_FILE & !fs_rights(9), 0);
        assert_eq!(ON_A_FILE & (READ_DIR | MAKE_REG | REFER), 0);
    }

    #[test]
    fn the_statement_says_what_is_enforced() {
        let full = Statement::at(9);
        assert!(full.confined && full.open.is_empty(), "{full:?}");
        assert!(full.line().starts_with("confined by Landlock ABI 9"));
        assert!(full.enforced.iter().any(|e| e.contains("Unix sockets by path")), "{full:?}");

        let none = Statement::none("this kernel has no Landlock".into());
        assert_eq!(none.line(), "NOT confined: this kernel has no Landlock");
    }

    #[test]
    fn a_kernel_that_cannot_hold_an_app_does_not_run_it() {
        assert_eq!(holds("p", Ok(9)).unwrap(), 9);
        assert_eq!(holds("p", Ok(10)).unwrap(), 10);
        let old = holds("p", Ok(8)).unwrap_err().to_string();
        assert!(old.contains("Landlock ABI 8") && old.contains("Nothing was started"), "{old}");
        let none = holds("p", Err("this kernel has no Landlock".into())).unwrap_err().to_string();
        assert!(none.contains("no Landlock"), "{none}");
    }

    #[test]
    fn what_the_environment_names_never_brings_the_home() {
        // Whatever this environment holds, the filter's rule: at the home or near, out.
        let home = home().canonicalize().unwrap_or_default();
        for dir in from_environment() {
            assert!(!home.starts_with(&dir) && !dir.starts_with(&home), "{}", dir.display());
        }
    }
}
