//! The official providers (docs/adr/0024): services that come with tessela.
//! The runner starts each one a project asks for (`provider:<name>`) as a
//! process of its own, this same binary with `tessela provider <name>`.

mod files;
mod permissions;
mod registry;
mod settings;

/// What the permissions of the official providers are called. The others say
/// so in their manifests.
pub const TITLES: &[(&str, &[(&str, &str)])] = &[
    ("files", files::TITLES),
    (crate::broker::TESSELA, &[(crate::broker::RUN_UNCONFINED, crate::broker::RUN_TITLE)]),
];

pub fn official(name: &str) -> bool {
    matches!(name, "files" | "permissions" | "registry" | "settings")
}

pub fn run(name: &str) -> anyhow::Result<()> {
    match name {
        "files" => files::run(),
        "permissions" => permissions::run(),
        "settings" => settings::run(),
        "registry" => registry::run_service(),
        other => anyhow::bail!("no official provider named '{other}'"),
    }
}
