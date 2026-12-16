use anyhow::Context;
use clap::{Parser, Subcommand};
use dedoduro_core::clock::system_clock;
use dedoduro_core::database::connect;
use dedoduro_core::migration::migrate;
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
    Migrate,
}

fn main() -> ExitCode {
    let Cli { command } = Cli::parse();
    let result = match command.unwrap_or(Command::Serve) {
        Command::Serve => run_blocking(serve),
        Command::Migrate => run_blocking(migrate_only),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("fatal: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run_blocking<F, Fut>(task: F) -> anyhow::Result<()>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot build the async runtime")?;
    runtime.block_on(task())
}

fn load_config() -> anyhow::Result<Config> {
    let path = std::env::var_os("DEDODUROD_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_PATH));
    Ok(Config::load(&path, &|name| std::env::var(name).ok())?)
}

async fn migrate_only() -> anyhow::Result<()> {
    let config = load_config()?;
    let database = connect(&config.database_url).await?;
    migrate(&database)
        .await
        .context("cannot migrate the database")
}

async fn serve() -> anyhow::Result<()> {
    let config = load_config()?;
    let database = connect(&config.database_url).await?;
    migrate(&database)
        .await
        .context("cannot migrate the database")?;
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
