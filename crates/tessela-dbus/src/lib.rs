//! The D-Bus side of tessela's system providers (docs/adr/0029).
//!
//! Clients of what Linux desktops already serve ([`mpris`], [`upower`],
//! [`network`]) and the servers tessela offers in return
//! ([`notifications`], [`watcher`]), with the rule every server here follows:
//! a bus name is claimed only when nobody owns it ([`names`]).
//!
//! Everything is async on `async-io`, the runtime of `tessela-service`, and
//! takes a [`zbus::Connection`]: a session bus in the providers, one end of a
//! [`p2p::pair`] in the tests. Nothing here picks a backend or knows about
//! permissions; the providers do.

pub mod caller;
pub mod item;
pub mod launcher_entry;
pub mod mpris;
pub mod names;
pub mod network;
pub mod notifications;
pub mod origin;
pub mod p2p;
pub mod search;
pub mod upower;
pub mod value;
pub mod watcher;

pub use zbus;
