use anyhow::Context;
use clap::{Parser, Subcommand};
use dedoduro_core::clock::system_clock;
use dedodurod::app::{AppState, router};
use dedodurod::config::Config;
use std::path::PathBuf;
use std::process::ExitCode;

const DEFAULT_CONFIG_PATH: &str = "/etc/dedoduro/dedodurod.toml";

#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    Serve,
}

fn main() -> ExitCode {
    let Cli { command } = Cli::parse();
    match command.unwrap_or(Command::Serve) {
        Command::Serve => match serve() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("fatal: {error:#}");
                ExitCode::FAILURE
            }
        },
    }
}

fn serve() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot build the async runtime")?;
    runtime.block_on(run())
}

async fn run() -> anyhow::Result<()> {
    let path = std::env::var_os("DEDODUROD_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_PATH));
    let config = Config::load(&path, &|name| std::env::var(name).ok())?;
    let listener = tokio::net::TcpListener::bind(config.bind)
        .await
        .with_context(|| format!("cannot bind {}", config.bind))?;
    tracing::info!(bind = %config.bind, "listening");
    let app = router(AppState {
        clock: system_clock(),
    });
    axum::serve(listener, app)
        .await
        .context("the server stopped")
}
