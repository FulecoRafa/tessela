//! CalDAV without a UI (docs/adr/0029): the client, iCalendar in and out, and
//! the task sync that keeps markdown checkboxes and a VTODO list together.
//!
//! - [`client`]: discovery, calendar listing, REPORT, PUT and DELETE.
//! - [`ical`]: VTODO; [`events`]: VEVENT over a range.
//! - [`sync`], [`matcher`] and [`sidecar`]: markdown tasks against VTODO.
//! - [`config`]: accounts and linked folders; passwords through [`config::Credentials`].
//!
//! Taken from Fuchico, whose behaviour it keeps (the sidecar is still
//! `.fuchico-sync.json`), so Fuchico can depend on it in place of its copy.

pub mod client;
pub mod config;
pub mod events;
mod fs;
pub mod ical;
pub mod matcher;
pub mod sidecar;
pub mod sync;

pub use fs::to_canon;
