use anyhow::Result;
use clap::{Parser, Subcommand};
use danai_application::Application;
use danai_config::DanaiConfig;
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(name = "danai", version, about = "Autonomous AI engineering agent")]
struct Cli {
    /// Optional TOML configuration file.
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Print the current application status.
    Status,
    /// Validate configuration and report startup readiness.
    Doctor,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let config = DanaiConfig::load(cli.config.as_deref())?;
    let app = Application::new(config)?;
    match cli.command {
        Command::Status => {
            let status = app.status();
            println!("{} {}", status.name, status.version);
            println!("Workspace: {}", status.workspace_root);
            println!("Max parallel tasks: {}", status.max_parallel_tasks);
        }
        Command::Doctor => {
            let status = app.status();
            println!("DANAI configuration: valid");
            println!("Application: {}", status.name);
            println!("Workspace: {}", status.workspace_root);
        }
    }
    Ok(())
}
