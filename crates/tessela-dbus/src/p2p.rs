//! Two connected peers over a socketpair, no bus daemon: what the tests use
//! to run the real client code against an interface of their own (and the
//! real servers against a client of their own).
//!
//! A peer-to-peer connection has no bus, so whatever a client sends to
//! `org.freedesktop.DBus` reaches the other peer: serve [`FakeBus`] there to
//! answer it.

use std::collections::HashMap;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

use zbus::connection::Builder;
use zbus::fdo::{RequestNameFlags, RequestNameReply};
use zbus::{Connection, Guid, interface};

/// What the serving side of a [`pair`] serves: interfaces added to its builder.
pub type Serve = Box<dyn FnOnce(Builder<'static>) -> zbus::Result<Builder<'static>>>;

/// `(serving, other)`: two connected peers; the first serves what `serve`
/// adds to its builder.
///
/// Interfaces go on the builder, never through `object_server().at` after
/// the connection is up: zbus starts dispatching to the object server
/// lazily, and a call that arrives before it does is lost (about 1 in 500
/// here). The same goes for the bridge on a real bus.
pub async fn pair(serve: Serve) -> zbus::Result<(Connection, Connection)> {
    let (a, b) = UnixStream::pair()?;
    let serving = serve(
        Builder::async_io_unix_stream(a)
            .server(Guid::generate())?
            .p2p(),
    )?
    .build();
    let other = Builder::async_io_unix_stream(b).p2p().build();
    let (serving, other) = futures_lite::future::zip(serving, other).await;
    Ok((serving?, other?))
}

/// A [`pair`] where the serving side serves nothing.
pub fn nothing() -> Serve {
    Box::new(Ok)
}

/// What a [`FakeBus`] knows and what it was asked.
#[derive(Default)]
pub struct BusState {
    /// Names `ListNames` answers.
    pub names: Vec<String>,
    /// Well-known name → its owner's unique name.
    pub owners: HashMap<String, String>,
    /// Unique name → pid.
    pub pids: HashMap<String, u32>,
    /// What `RequestName` answers (1 primary owner, 3 exists).
    pub request_reply: u32,
    /// Every `RequestName`: the name and the raw flags.
    pub requested: Vec<(String, u32)>,
}

/// A stand-in for the bus's own `org.freedesktop.DBus`, served by the peer.
#[derive(Clone, Default)]
pub struct FakeBus(pub Arc<Mutex<BusState>>);

#[interface(name = "org.freedesktop.DBus")]
impl FakeBus {
    fn list_names(&self) -> Vec<String> {
        self.0.lock().unwrap().names.clone()
    }

    fn get_name_owner(&self, name: String) -> zbus::fdo::Result<String> {
        let s = self.0.lock().unwrap();
        s.owners
            .get(&name)
            .cloned()
            .ok_or_else(|| zbus::fdo::Error::NameHasNoOwner(name))
    }

    #[zbus(name = "GetConnectionUnixProcessID")]
    fn get_connection_unix_process_id(&self, name: String) -> zbus::fdo::Result<u32> {
        let s = self.0.lock().unwrap();
        s.pids
            .get(&name)
            .copied()
            .ok_or_else(|| zbus::fdo::Error::NameHasNoOwner(name))
    }

    fn request_name(&self, name: String, flags: u32) -> u32 {
        let mut s = self.0.lock().unwrap();
        s.requested.push((name, flags));
        if s.request_reply == 0 {
            1
        } else {
            s.request_reply
        }
    }

    fn release_name(&self, _name: String) -> u32 {
        1
    }
}

impl FakeBus {
    pub fn state(&self) -> std::sync::MutexGuard<'_, BusState> {
        self.0.lock().unwrap()
    }
}

/// The reply a [`FakeBus`] gives, as zbus names it.
pub fn reply(r: RequestNameReply) -> u32 {
    r as u32
}

/// The flags a [`FakeBus`] recorded, as zbus names them.
pub fn flags(raw: u32) -> enumflags2::BitFlags<RequestNameFlags> {
    enumflags2::BitFlags::from_bits_truncate(raw)
}
