//! The official providers (docs/adr/0024): services that come with tessela.
//! The runner starts each one a project asks for (`provider:<name>`) as a
//! process of its own, this same binary with `tessela provider <name>`.

mod files;
mod permissions;
mod registry;
mod settings;
pub(crate) mod system;
mod media;
mod network;
mod power;
mod notifications;
mod tray;
mod badges;
mod search;
mod source;
pub mod secrets;
mod calendar;

/// What the permissions of the official providers are called. The others say
/// so in their manifests.
pub const TITLES: &[(&str, &[(&str, &str)])] = &[
    ("files", files::TITLES),
    (crate::broker::TESSELA, &[(crate::broker::RUN_UNCONFINED, crate::broker::RUN_TITLE)]),
    ("media", media::TITLES),
    ("network", network::TITLES),
    ("power", power::TITLES),
    ("notifications", notifications::TITLES),
    ("tray", tray::TITLES),
    ("badges", badges::TITLES),
    ("search", search::TITLES),
    ("secrets", secrets::TITLES),
    ("calendar", calendar::TITLES),
];

pub fn official(name: &str) -> bool {
    matches!(name, "files" | "permissions" | "registry" | "settings" | "media" | "network" | "power" | "notifications" | "tray" | "badges" | "search" | "secrets" | "calendar" | "source")
}

pub fn run(name: &str) -> anyhow::Result<()> {
    match name {
        "files" => files::run(),
        "permissions" => permissions::run(),
        "settings" => settings::run(),
        "registry" => registry::run_service(),
        "media" => media::run(),
        "network" => network::run(),
        "power" => power::run(),
        "notifications" => notifications::run(),
        "tray" => tray::run(),
        "badges" => badges::run(),
        "search" => search::run(),
        "secrets" => secrets::run(),
        "calendar" => calendar::run(),
        "source" => source::run(),
        other => anyhow::bail!("no official provider named '{other}'"),
    }
}
