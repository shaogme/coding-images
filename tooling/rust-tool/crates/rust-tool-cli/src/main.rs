mod application;
mod args;

use clap::Parser;
use std::process::ExitCode;
use tracing_subscriber::fmt;

use crate::{application::Application, args::Cli};

#[tokio::main]
async fn main() -> ExitCode {
    let _ = fmt::try_init();
    match Application::run(Cli::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("rust-tool: {error}");
            ExitCode::FAILURE
        }
    }
}
