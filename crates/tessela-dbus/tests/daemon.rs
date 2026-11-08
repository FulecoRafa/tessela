//! Against a real `dbus-daemon`, when one is on the PATH (Homebrew's on
//! macOS): a program that already owns a name keeps it. Skipped otherwise.

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use futures_lite::FutureExt;
use tessela_dbus::names::{self, Claim};
use tessela_dbus::notifications;
use zbus::fdo::{DBusProxy, RequestNameFlags, RequestNameReply};
use zbus::names::WellKnownName;
use zbus::{Connection, connection};

struct Daemon {
    child: Child,
    dir: std::path::PathBuf,
    address: String,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill(); // this child only, by its pid
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn daemon(test: &str) -> Option<Daemon> {
    let found = Command::new("dbus-daemon")
        .arg("--version")
        .stdout(Stdio::null())
        .status();
    if !found.is_ok_and(|s| s.success()) {
        eprintln!("dbus-daemon not on PATH: skipped");
        return None;
    }
    // Short: a socket path has to fit in sun_path.
    let dir = std::path::PathBuf::from(format!("/tmp/tessela-dbus-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("bus");
    let config = dir.join("bus.conf");
    std::fs::write(
        &config,
        format!(
            r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*"/>
    <allow receive_sender="*"/>
    <allow own="*"/>
  </policy>
</busconfig>"#,
            socket.display()
        ),
    )
    .unwrap();
    let child = Command::new("dbus-daemon")
        .arg(format!("--config-file={}", config.display()))
        .arg("--nofork")
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !socket.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "dbus-daemon did not listen"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    Some(Daemon {
        child,
        dir,
        address: format!("unix:path={}", socket.display()),
    })
}

async fn connect(address: &str) -> Connection {
    connection::Builder::address(address)
        .unwrap()
        .build()
        .await
        .unwrap()
}

fn run<T>(f: impl Future<Output = T>) -> T {
    async_io::block_on(f.or(async {
        async_io::Timer::after(Duration::from_secs(10)).await;
        panic!("timed out");
    }))
}

#[test]
fn a_running_daemon_keeps_its_name() {
    let Some(bus) = daemon("keeps") else { return };
    run(async {
        // A "mako": owns the name the way a notification daemon does.
        let mako = connect(&bus.address).await;
        mako.request_name(notifications::NAME).await.unwrap();

        let ours = connect(&bus.address).await;
        let Claim::Taken(Some(owner)) = names::claim(&ours, notifications::NAME).await.unwrap()
        else {
            panic!("tessela took a name that was taken")
        };
        assert_eq!(owner.unique, mako.unique_name().unwrap().as_str());

        let dbus = DBusProxy::new(&ours).await.unwrap();
        let name = WellKnownName::try_from(notifications::NAME).unwrap();
        assert_eq!(
            dbus.get_name_owner(name.clone().into())
                .await
                .unwrap()
                .as_str(),
            mako.unique_name().unwrap().as_str(),
            "mako still has it"
        );
        let queued: Vec<_> = dbus.list_queued_owners(name).await.unwrap();
        assert_eq!(queued.len(), 1, "and tessela is not waiting in line for it");
    });
}

#[test]
fn a_name_tessela_holds_can_be_taken_back() {
    let Some(bus) = daemon("taken") else { return };
    run(async {
        let ours = connect(&bus.address).await;
        assert_eq!(
            names::claim(&ours, notifications::NAME).await.unwrap(),
            Claim::Owned
        );

        let lost = names::lost(&ours, notifications::NAME);
        let take = async {
            async_io::Timer::after(Duration::from_millis(200)).await;
            let mako = connect(&bus.address).await;
            let dbus = DBusProxy::new(&mako).await.unwrap();
            let reply = dbus
                .request_name(
                    WellKnownName::try_from(notifications::NAME).unwrap(),
                    RequestNameFlags::ReplaceExisting.into(),
                )
                .await
                .unwrap();
            assert_eq!(
                reply,
                RequestNameReply::PrimaryOwner,
                "tessela lets the user's daemon have it"
            );
            async_io::Timer::after(Duration::from_secs(5)).await;
            panic!("tessela did not notice it lost the name");
        };
        lost.or(take).await.unwrap();
    });
}
