//! `agent-hub` single-binary entry point.

use std::process::ExitCode;

use clap::Parser;

use agent_hub::cli::{Cli, run};

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    run(cli).await
}
