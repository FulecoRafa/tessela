//! The official providers (docs/adr/0024): services that come with tessela.
//! The runner starts each one a project asks for (`provider:<name>`) as a
//! process of its own, this same binary with `tessela provider <name>`.

mod files;

pub fn official(name: &str) -> bool {
    name == "files"
}

pub fn run(name: &str) -> anyhow::Result<()> {
    match name {
        "files" => files::run(),
        other => anyhow::bail!("no official provider named '{other}'"),
    }
}
