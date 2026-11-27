//! Who is at the other end of a Unix socket, as the kernel says (docs/adr/0027):
//! the pid that connected, then the file that process runs. No request field
//! can say otherwise, which is what makes it worth asking.
//!
//! It is not a proof against the user's own processes. The pid is the one that
//! called `connect`, and a process that connects and then hands the socket to a
//! child, or execs another binary, keeps it. Among processes outside a sandbox
//! this tells the broker which installed app it is talking to; it does not stop
//! one of them from pretending (docs/adr/0024 says the same of the token).

use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

/// The pid that connected. `SO_PEERCRED` keeps it from the time of `connect`.
#[cfg(target_os = "linux")]
pub fn pid(conn: &UnixStream) -> Option<i32> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: a valid descriptor and a place of the size given.
    let r = unsafe { libc::getsockopt(conn.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast(), &raw mut len) };
    (r == 0 && cred.pid > 0).then_some(cred.pid)
}

/// The pid that connected, by `LOCAL_PEERPID`.
#[cfg(target_os = "macos")]
pub fn pid(conn: &UnixStream) -> Option<i32> {
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: a valid descriptor and a place of the size given.
    let r = unsafe { libc::getsockopt(conn.as_raw_fd(), libc::SOL_LOCAL, libc::LOCAL_PEERPID, (&raw mut pid).cast(), &raw mut len) };
    (r == 0 && pid > 0).then_some(pid)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn pid(_conn: &UnixStream) -> Option<i32> {
    None
}

/// The file `pid` runs, with its links followed. `None` when it is gone, or
/// was deleted or replaced since it started (`(deleted)` on Linux).
#[cfg(target_os = "linux")]
pub fn exe(pid: i32) -> Option<PathBuf> {
    let link = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    link.canonicalize().ok()
}

#[cfg(target_os = "macos")]
pub fn exe(pid: i32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: a buffer of the size given; the length written comes back.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    PathBuf::from(std::ffi::OsStr::from_bytes(&buf)).canonicalize().ok()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn exe(_pid: i32) -> Option<PathBuf> {
    None
}

/// The binary at the other end.
pub fn binary(conn: &UnixStream) -> Option<PathBuf> {
    exe(pid(conn)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_other_end_of_a_pair_is_this_process() {
        let (a, _b) = UnixStream::pair().unwrap();
        assert_eq!(pid(&a), Some(std::process::id() as i32));
        assert_eq!(binary(&a), std::env::current_exe().unwrap().canonicalize().ok());
    }

    #[test]
    fn a_pid_that_is_not_there_runs_nothing() {
        assert_eq!(exe(i32::MAX), None);
    }
}
