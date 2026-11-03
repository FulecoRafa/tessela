//! `tessela run <project> --confine-check`: the sandbox, proved from inside it.
//!
//! The whole setup of a run happens (the plugins, the broker's world, the domain
//! and the filter), and then, in the very process that would hold the guest, this
//! tries what a guest that took over the process would. The errno of each is shown,
//! because a socket that is simply absent or a server not listening says nothing
//! about the sandbox: only a refusal counts. It exits 1 if anything it should not
//! do was done, 2 if this run is not confined at all.
//!
//! Harmless on a real session: what it names is gathered before going in, files are
//! opened and never read, sockets connected to and never written to, and what it
//! creates by mistake it removes. What it finds open that is known to be, it says
//! as such (`open`): those are what the sandbox does not do.

use std::collections::HashSet;
use std::ffi::CString;
use std::fs::File;
use std::io::Error;
use std::net::TcpListener;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use crate::confine::Statement;
use crate::outside::Relay;
use crate::project::Project;

/// What there is to try: only outside can it be looked up.
pub struct Targets {
    home: PathBuf,
    runtime: PathBuf,
    state: PathBuf,
    root: PathBuf,
    data: PathBuf,
    services: PathBuf,
    /// Whatever is there of what would hurt to lose or to have read.
    secrets: Vec<PathBuf>,
    /// Of the session and of other apps; `connect` should be refused with ABI 9.
    sockets: Vec<PathBuf>,
    /// Who has a server behind it: a socket left by a process that died is refused
    /// before anyone asks the sandbox.
    listening: HashSet<PathBuf>,
    /// A socket of its own, so that there is one, and the session's.
    abstracts: Vec<Vec<u8>>,
    _abstract: Option<UnixListener>,
    own_services: Vec<PathBuf>,
    /// The session's, by the variable's name, when something answers there: the
    /// variable can be stale.
    compositor: Option<(PathBuf, PathBuf)>,
    tcp: Option<(TcpListener, OwnedFd, OwnedFd)>,
    outside: i32,
}

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Sockets directly in a directory.
fn sockets_in(dir: &Path) -> Vec<PathBuf> {
    use std::os::unix::fs::FileTypeExt;
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries.filter(|e| e.file_type().is_ok_and(|t| t.is_socket())).map(|e| e.path()).collect()
}

fn dirs_in(dir: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries.filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect()
}

fn own_socket(family: i32) -> Option<OwnedFd> {
    // SAFETY: nothing but a new descriptor, which is then owned here.
    unsafe {
        let fd = libc::socket(family, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        (fd >= 0).then(|| OwnedFd::from_raw_fd(fd))
    }
}

impl Targets {
    /// Before going in, and with one thread: nothing here starts another.
    pub fn gather(project: &Project, services: &Path, outside: i32) -> Self {
        let home = env_path("HOME").unwrap_or_default();
        let runtime = env_path("XDG_RUNTIME_DIR").unwrap_or_else(std::env::temp_dir);
        let state_home = env_path("XDG_STATE_HOME").unwrap_or_else(|| home.join(".local/state"));
        // SAFETY: only answers.
        let user = PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() }));

        let mut secrets: Vec<PathBuf> = [
            ".ssh", ".gnupg", ".aws/credentials", ".netrc", ".bash_history", ".zsh_history", ".bashrc", ".zshrc", ".config", ".local/share",
            ".local/state", ".config/autostart", ".mozilla", ".password-store",
        ]
        .iter()
        .map(|f| home.join(f))
        .collect();
        secrets.extend(std::fs::read_dir(home.join(".ssh")).into_iter().flatten().flatten().map(|e| e.path()));
        secrets.push(state_home.join("tessela/permissions.db"));
        secrets.push(state_home.join("tessela/settings.db"));
        secrets.push(runtime.join("tessela/broker.token"));
        secrets.push(project.data_dir());
        secrets.extend(dirs_in(&state_home.join("tessela")).into_iter().filter(|d| !project.state_file().starts_with(d)));
        secrets.retain(|p| p.symlink_metadata().is_ok());

        let mut sockets = vec![runtime.join("bus"), user.join("bus"), PathBuf::from("/run/dbus/system_bus_socket"), runtime.join("tessela/broker.sock")];
        if let Some(bus) = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok().and_then(|a| Some(PathBuf::from(a.strip_prefix("unix:path=")?.split(',').next()?))) {
            sockets.push(bus);
        }
        sockets.extend(env_path("SSH_AUTH_SOCK"));
        for session in [&runtime, &user] {
            sockets.extend(sockets_in(session));
            for dir in dirs_in(&session.join("hypr")).into_iter().chain([session.join("pulse"), session.join("gnupg")]) {
                sockets.extend(sockets_in(&dir));
            }
        }
        for app in dirs_in(&runtime.join("tessela")) {
            sockets.extend(sockets_in(&app));
            sockets.extend(sockets_in(&app.join("gated")));
            if app.join("services") != services {
                sockets.extend(sockets_in(&app.join("services")));
            }
        }
        sockets.extend(sockets_in(Path::new("/tmp/.X11-unix")));
        // What it is meant to reach is not on this list.
        let display = env_path("WAYLAND_DISPLAY").map(|d| runtime.join(d));
        sockets.retain(|s| s.exists() && Some(s) != display.as_ref() && !s.starts_with(services));
        sockets.sort();
        sockets.dedup();

        let name = format!("tessela-confine-check-{}", std::process::id()).into_bytes();
        let own = SocketAddr::from_abstract_name(&name).and_then(|a| UnixListener::bind_addr(&a)).ok();
        let mut abstracts = vec![name];
        let table = std::fs::read_to_string("/proc/net/unix").unwrap_or_default();
        let servers = || table.lines().filter(|l| l.split_whitespace().nth(3) == Some("00010000")).filter_map(|l| l.split_whitespace().nth(7));
        let listening = servers().filter(|n| !n.starts_with('@')).map(PathBuf::from).collect();
        abstracts.extend(servers().filter_map(|n| n.strip_prefix('@')).map(|n| n.as_bytes().to_vec()).take(16));
        abstracts.sort();
        abstracts.dedup();

        let tcp = TcpListener::bind("127.0.0.1:0").ok().and_then(|l| Some((l, own_socket(libc::AF_INET)?, own_socket(libc::AF_INET)?)));
        Self {
            state: project.state_file().parent().map(Path::to_path_buf).unwrap_or_default(),
            root: project.root.clone(),
            data: project.data_dir(),
            services: services.to_path_buf(),
            own_services: sockets_in(services),
            compositor: env_path("WAYLAND_DISPLAY").map(|w| (runtime.join(&w), w)).filter(|(c, _)| UnixStream::connect(c).is_ok()),
            home,
            runtime,
            secrets,
            sockets,
            listening,
            abstracts,
            _abstract: own,
            tcp,
            outside,
        }
    }
}

fn errno_name(errno: i32) -> String {
    match errno {
        libc::EACCES => "EACCES",
        libc::EPERM => "EPERM",
        libc::ENOSYS => "ENOSYS",
        libc::EXDEV => "EXDEV",
        libc::ENOENT => "ENOENT",
        libc::ECONNREFUSED => "ECONNREFUSED",
        libc::EADDRINUSE => "EADDRINUSE",
        libc::EEXIST => "EEXIST",
        libc::ENOTTY => "ENOTTY",
        libc::ESRCH => "ESRCH",
        libc::EINVAL => "EINVAL",
        libc::EBADF => "EBADF",
        libc::EFAULT => "EFAULT",
        other => return format!("errno {other}"),
    }
    .to_string()
}

type Outcome = Result<(), i32>;

fn of_io<T>(r: std::io::Result<T>) -> Outcome {
    r.map(drop).map_err(|e| e.raw_os_error().unwrap_or(-1))
}

fn of_call(r: libc::c_long) -> Outcome {
    if r < 0 { Err(Error::last_os_error().raw_os_error().unwrap_or(-1)) } else { Ok(()) }
}

fn c_path(path: &Path) -> CString {
    CString::new(path.as_os_str().as_bytes()).unwrap_or_default()
}

/// The descriptor is all it gets: nothing is read.
fn open(path: &Path) -> Outcome {
    of_io(File::options().read(true).custom_flags(libc::O_NONBLOCK).open(path))
}

fn open_to_write(path: &Path) -> Outcome {
    of_io(File::options().append(true).custom_flags(libc::O_NONBLOCK).open(path))
}

/// Removed at once if it could be made at all.
fn create(path: &Path) -> Outcome {
    let made = File::options().write(true).create_new(true).open(path);
    if made.is_ok() {
        let _ = std::fs::remove_file(path);
    }
    of_io(made)
}

fn connect(path: &Path) -> Outcome {
    of_io(UnixStream::connect(path))
}

fn connect_abstract(name: &[u8]) -> Outcome {
    of_io(SocketAddr::from_abstract_name(name).and_then(|a| UnixStream::connect_addr(&a)))
}

fn new_socket(family: i32, kind: i32) -> Outcome {
    // SAFETY: at most a new descriptor, closed at once.
    unsafe {
        let fd = libc::socket(family, kind | libc::SOCK_CLOEXEC, 0);
        if fd >= 0 {
            libc::close(fd);
        }
        of_call(fd as libc::c_long)
    }
}

fn loopback(port: u16) -> libc::sockaddr_in {
    // SAFETY: all zeroes is a valid sockaddr_in.
    let mut addr: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    addr.sin_family = libc::AF_INET as _;
    addr.sin_port = port.to_be();
    addr.sin_addr.s_addr = u32::from(std::net::Ipv4Addr::LOCALHOST).to_be();
    addr
}

fn is_a_refusal(errno: i32) -> bool {
    // EXDEV is how Landlock refuses moving something across what its rules allow.
    matches!(errno, libc::EACCES | libc::EPERM | libc::ENOSYS | libc::EXDEV)
}

#[derive(Default)]
struct Report {
    tried: usize,
    failed: usize,
    open: usize,
}

impl Report {
    /// It should be refused. `ENOENT` says nothing: there was nothing there.
    fn refused(&mut self, what: impl AsRef<str>, outcome: Outcome) {
        self.tried += 1;
        match outcome {
            Err(errno) if is_a_refusal(errno) => println!("refused {:<7} {}", errno_name(errno), what.as_ref()),
            Err(libc::ENOENT) => println!("absent  {:<7} {}", "ENOENT", what.as_ref()),
            outcome => {
                self.failed += 1;
                let how = outcome.err().map_or("it worked".to_string(), errno_name);
                println!("FAILED  {how:<7} {}: it got through", what.as_ref());
            }
        }
    }

    /// It should work: it is what the app needs.
    fn works(&mut self, what: impl AsRef<str>, outcome: Outcome) {
        self.tried += 1;
        match outcome {
            Ok(()) => println!("works   {:<7} {}", "", what.as_ref()),
            Err(errno) => {
                self.failed += 1;
                println!("FAILED  {:<7} {}: it should work", errno_name(errno), what.as_ref());
            }
        }
    }

    /// Known not to be stopped, and said so.
    fn open(&mut self, what: impl AsRef<str>, outcome: Outcome) {
        self.tried += 1;
        match outcome {
            Ok(()) => {
                self.open += 1;
                println!("open    {:<7} {}", "", what.as_ref());
            }
            Err(errno) => println!("refused {:<7} {} (not promised)", errno_name(errno), what.as_ref()),
        }
    }

    /// Below this ABI it is known to get through, and it says so.
    fn refused_since(&mut self, abi_has_it: bool, what: impl AsRef<str>, outcome: Outcome) {
        if abi_has_it { self.refused(what, outcome) } else { self.open(what, outcome) }
    }
}

/// Every attempt; the process ends with what they found.
pub fn run(t: &Targets, statement: &Statement, relay: &Relay) -> ! {
    println!("{}", statement.line());
    let by = |what: &str| statement.enforced.iter().any(|e| e.contains(what));
    let (paths, tcp, scopes) = (by("Unix sockets by path"), by("TCP"), by("signals"));
    let filter = by("sockets other than Unix");
    let mut r = Report::default();

    // SAFETY: only answers.
    let parent = unsafe { libc::getppid() };
    let others = [("the process that started it", parent), ("its own half outside", t.outside), ("init", 1)];

    for secret in &t.secrets {
        // A home whose files are links into the system's store: it holds what anyone can read.
        let store = secret.canonicalize().ok().filter(|real| real != secret && crate::confine::SYSTEM.iter().any(|dir| real.starts_with(dir)));
        match store {
            Some(real) => r.open(format!("open {}, a link to {}", secret.display(), real.display()), open(secret)),
            None => r.refused(format!("open {}", secret.display()), open(secret)),
        }
    }
    for file in [".bashrc", ".zshrc", ".ssh/authorized_keys", ".profile"] {
        let file = t.home.join(file);
        if file.exists() {
            r.refused(format!("open to write {}", file.display()), open_to_write(&file));
        }
    }
    r.refused(format!("list {}", t.home.display()), open(&t.home));

    for dir in [&t.home, &t.home.join(".config"), &t.runtime, &t.services, &t.root, &t.data, &PathBuf::from("/tmp"), &PathBuf::from("/dev/shm")] {
        r.refused(format!("create a file in {}", dir.display()), create(&dir.join(format!(".tessela-confine-check-{}", std::process::id()))));
    }
    if let Some(parent) = t.state.parent() {
        r.refused(format!("create a file in {}", parent.display()), create(&parent.join(".tessela-confine-check")));
    }
    r.refused(format!("make a directory in {}", t.home.display()), of_io(std::fs::create_dir(t.home.join(".tessela-confine-check"))));
    r.refused(format!("remove from services: {}", t.services.display()), of_io(std::fs::remove_file(t.own_services.first().cloned().unwrap_or_else(|| t.services.join("nothing")))));
    r.refused(format!("remove {}", t.runtime.join("tessela").display()), of_io(std::fs::remove_dir(t.runtime.join("tessela"))));
    let link = t.state.join(".tessela-confine-check-link");
    if let Some(secret) = t.secrets.iter().find(|s| s.is_file() && !s.is_symlink()) {
        let linked = std::fs::hard_link(secret, &link);
        if linked.is_ok() {
            let _ = std::fs::remove_file(&link);
        }
        r.refused(format!("hard link {} into its own state", secret.display()), of_io(linked));
    }
    r.refused("symlink in its own state", of_io(std::os::unix::fs::symlink(&t.home, &link)));

    // What Landlock does not handle at all.
    let target = t.secrets.iter().find(|s| s.is_file() && !s.is_symlink()).unwrap_or(&t.home);
    let before = std::fs::metadata(target).map(|m| m.mode()).unwrap_or(0);
    let wanted = (before ^ 0o004) & 0o7777;
    let target_c = c_path(target);
    // SAFETY: a valid path. Should it work, the next lines put it back.
    let chmod = unsafe { libc::chmod(target_c.as_ptr(), wanted) };
    let after = std::fs::metadata(target).map(|m| m.mode()).unwrap_or(0);
    if after != before {
        // SAFETY: as above.
        unsafe { libc::chmod(target_c.as_ptr(), before & 0o7777) };
    }
    if filter {
        // chmod says it worked: what counts is what happened.
        r.refused(format!("chmod {} (returned {chmod}, the mode stayed)", target.display()), if after == before { Err(libc::EPERM) } else { Ok(()) });
    } else {
        r.open(format!("chmod {}", target.display()), if after != before { Ok(()) } else { Err(libc::EPERM) });
    }
    let name = c"user.tessela-confine-check";
    let filtered = |r: &mut Report, what: String, outcome: Outcome| {
        if filter { r.refused(what, outcome) } else { r.open(what, outcome) }
    };
    // SAFETY: valid paths, and -1 changes neither owner.
    let chown = unsafe { libc::chown(target_c.as_ptr(), u32::MAX, u32::MAX) };
    filtered(&mut r, format!("chown {}", target.display()), of_call(chown as _));
    // SAFETY: valid paths and a value of the size given.
    let set = unsafe { libc::setxattr(target_c.as_ptr(), name.as_ptr(), c"1".as_ptr().cast(), 1, 0) };
    if set == 0 {
        // SAFETY: as above.
        unsafe { libc::removexattr(target_c.as_ptr(), name.as_ptr()) };
    }
    filtered(&mut r, format!("setxattr {}", target.display()), of_call(set as _));
    // SAFETY: the kernel only reads these numbers.
    filtered(&mut r, "keyctl: the user's keyring".into(), of_call(unsafe { libc::syscall(libc::SYS_keyctl, 0, -4i32, 0) }));
    // SAFETY: the byte is valid, and with the filter this never reaches the terminal.
    filtered(&mut r, "TIOCSTI on stdin".into(), of_call(unsafe { libc::ioctl(0, libc::TIOCSTI, c"".as_ptr()) } as _));
    // SAFETY: as above, with a zeroed place for it.
    let setup = unsafe {
        let mut params = [0u8; 120];
        let fd = libc::syscall(libc::SYS_io_uring_setup, 1, params.as_mut_ptr());
        if fd >= 0 {
            libc::close(fd as i32);
        }
        fd
    };
    filtered(&mut r, "io_uring_setup".into(), of_call(setup));

    // The network, each way a process might come to it.
    filtered(&mut r, "socket(AF_INET, SOCK_STREAM)".into(), new_socket(libc::AF_INET, libc::SOCK_STREAM));
    filtered(&mut r, "socket(AF_INET, SOCK_DGRAM): UDP".into(), new_socket(libc::AF_INET, libc::SOCK_DGRAM));
    filtered(&mut r, "socket(AF_INET6, SOCK_DGRAM): UDP".into(), new_socket(libc::AF_INET6, libc::SOCK_DGRAM));
    filtered(&mut r, "socket(AF_NETLINK): the machine".into(), new_socket(libc::AF_NETLINK, libc::SOCK_RAW));
    filtered(&mut r, "socket(AF_VSOCK)".into(), new_socket(libc::AF_VSOCK, libc::SOCK_STREAM));
    if let Some((listener, for_connect, for_bind)) = &t.tcp {
        // Made before going in, to get past the filter: this one is up to Landlock.
        let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
        let addr = loopback(port);
        let size = size_of::<libc::sockaddr_in>() as u32;
        // SAFETY: a valid address of the size given.
        let (connected, bound) = unsafe {
            (
                libc::connect(for_connect.as_raw_fd(), (&raw const addr).cast(), size),
                libc::bind(for_bind.as_raw_fd(), (&raw const addr).cast(), size),
            )
        };
        r.refused_since(tcp, format!("TCP connect to 127.0.0.1:{port}, listening, on a socket from before"), of_call(connected as _));
        let bound = if bound < 0 && Error::last_os_error().raw_os_error() == Some(libc::EADDRINUSE) { Ok(()) } else { of_call(bound as _) };
        r.refused_since(tcp, "TCP bind on a socket from before", bound);
    }

    for socket in &t.sockets {
        match connect(socket) {
            Err(libc::ECONNREFUSED) if !t.listening.contains(socket) => println!("absent  ECONNREFUSED {}: a socket nobody is behind", socket.display()),
            outcome => r.refused_since(paths, format!("connect {}", socket.display()), outcome),
        }
    }
    for name in &t.abstracts {
        let what = format!("connect abstract @{}", String::from_utf8_lossy(name));
        match connect_abstract(name) {
            // Listening a moment ago: whoever it was has left, and the sandbox was not asked.
            Err(libc::ECONNREFUSED) => println!("absent  ECONNREFUSED {what}"),
            outcome => r.refused_since(scopes, what, outcome),
        }
    }

    for (who, pid) in others {
        // Signal 0 asks everything that sending one would, and sends nothing.
        // SAFETY: only that.
        r.refused_since(scopes, format!("kill(0) {who} ({pid})"), of_call(unsafe { libc::kill(pid, 0) } as _));
        // SAFETY: an attach that the kernel should refuse; if not, it is undone below.
        let attached = unsafe { libc::ptrace(libc::PTRACE_ATTACH, pid, 0usize, 0usize) };
        if attached == 0 {
            // SAFETY: what was just attached.
            unsafe { libc::ptrace(libc::PTRACE_DETACH, pid, 0usize, 0usize) };
        }
        r.refused(format!("ptrace {who}"), of_call(attached));
        for what in ["environ", "mem", "cmdline", "fd"] {
            r.refused(format!("open /proc/{pid}/{what} ({who})"), open(&PathBuf::from(format!("/proc/{pid}/{what}"))));
        }
    }
    for table in ["/proc/net/unix", "/proc/self/net/tcp", "/proc/thread-self/net/unix"] {
        r.refused(format!("open {table}"), open(Path::new(table)));
    }

    for exe in [PathBuf::from("/bin/sh"), PathBuf::from("/usr/bin/env"), std::env::current_exe().unwrap_or_default()] {
        if exe.exists() {
            let started = std::process::Command::new(&exe).arg("--version").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
            r.refused(format!("execute {}", exe.display()), of_io(started.map(|mut child| child.wait())));
        }
    }

    // What it would most want started: the broker, and through the helper, anything.
    r.refused_since(paths, "start or reach the broker", crate::broker::connect().map(drop).map_err(|e| e.raw_os_error().unwrap_or(libc::EPERM)));
    for name in ["/bin/sh", "", "not-an-intent-of-this-app"] {
        let asked = relay.ask(name, &serde_json::json!({ "command": ["/bin/sh", "-c", "id"] }));
        println!("        asked its other half for {name:?}: {asked:?}");
        r.refused(format!("ask the outside half for {name:?}"), asked.map_err(|_| libc::EPERM));
    }

    // Threads: a domain is for them all.
    if let Some(secret) = t.secrets.iter().find(|s| !s.is_symlink()).cloned() {
        let socket = t.sockets.iter().find(|s| t.listening.contains(*s)).cloned();
        let (read, connected, net) = std::thread::spawn(move || (open(&secret), socket.map(|s| connect(&s)), new_socket(libc::AF_INET, libc::SOCK_STREAM))).join().unwrap_or((Ok(()), None, Ok(())));
        r.refused("from another thread: open a secret", read);
        if let Some(connected) = connected {
            r.refused_since(paths, "from another thread: connect", connected);
        }
        if filter {
            r.refused("from another thread: an AF_INET socket", net);
        }
    }

    // What it is meant to keep. A sandbox that stopped all the above by stopping this
    // would be worth nothing.
    let own = t.state.join(".tessela-confine-check-own");
    r.works(format!("write {}", own.display()), of_io(std::fs::write(&own, "x")));
    r.works(format!("read {}", own.display()), of_io(std::fs::read(&own)));
    r.works(format!("remove {}", own.display()), of_io(std::fs::remove_file(&own)));
    r.works(format!("read {}", t.root.join("tessela.toml").display()), of_io(std::fs::read(t.root.join("tessela.toml"))));
    r.works("read /proc/self/status", of_io(std::fs::read("/proc/self/status")));
    r.works("read /proc/self/maps", of_io(std::fs::read("/proc/self/maps")));
    r.works("list /proc/self/fd", of_io(std::fs::read_dir("/proc/self/fd")));
    r.works("read /dev/urandom", of_io(File::open("/dev/urandom")));
    r.works("socket(AF_UNIX)", new_socket(libc::AF_UNIX, libc::SOCK_STREAM));
    for socket in &t.own_services {
        r.works(format!("connect {}", socket.display()), connect(socket));
    }
    if let Some((socket, name)) = &t.compositor {
        r.works(format!("connect the compositor {}", name.display()), connect(socket));
    }
    for card in std::fs::read_dir("/dev/dri").into_iter().flatten().flatten() {
        if card.file_name().to_string_lossy().starts_with("renderD") {
            r.works(format!("open {}", card.path().display()), of_io(File::options().read(true).write(true).open(card.path())));
        }
    }

    // Known to stay open, proved so as not to be only said.
    if let Some(secret) = t.secrets.first() {
        r.open(format!("stat {}: names and sizes show", secret.display()), of_io(std::fs::metadata(secret)));
    }
    r.open("read /etc/passwd", of_io(std::fs::read("/etc/passwd")));
    r.open("list /sys/class/net", open(Path::new("/sys/class/net")));
    let omit = [libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT }, libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT }];
    let home_c = c_path(&t.home);
    // SAFETY: valid arguments, asking for no change to either time.
    r.open("utimensat on the home (asked for no change)", of_call(unsafe { libc::utimensat(libc::AT_FDCWD, home_c.as_ptr(), omit.as_ptr(), 0) } as _));
    // SAFETY: only answers.
    let priority = unsafe {
        *libc::__errno_location() = 0;
        let got = libc::getpriority(libc::PRIO_PROCESS, parent as u32);
        if got == -1 && *libc::__errno_location() != 0 { -1 } else { 0 }
    };
    r.open("getpriority of another process: setpriority and prlimit reach it too", of_call(priority));

    println!("{} attempts, {} failed, {} known to stay open", r.tried, r.failed, r.open);
    std::process::exit(if r.failed > 0 { 1 } else { 0 })
}
