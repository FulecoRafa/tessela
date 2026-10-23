//! `tessela`: the runner's command line (see lib.rs).

fn main() -> anyhow::Result<()> {
    tessela_cli::main(std::env::args().skip(1))
}
