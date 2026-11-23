use clap::Parser;
use eyre::{OptionExt, Result};
use oscili_process::cli::{self, Cli, Command, SeparateArgs};

#[derive(Parser)]
struct StandaloneCli {
    #[command(flatten)]
    cli: Cli,
    #[command(flatten)]
    legacy_separation: Option<SeparateArgs>,
}

fn main() -> Result<()> {
    color_eyre::install()?;
    let StandaloneCli {
        cli,
        legacy_separation,
    } = StandaloneCli::parse();
    let command = match cli.command {
        Some(command) => command,
        None => Command::Separate(legacy_separation.ok_or_eyre("missing separation arguments")?),
    };
    cli::run(command)
}
