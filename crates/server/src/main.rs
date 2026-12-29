use anyhow::Context;
use clap::{Parser, Subcommand};
use dedoduro_core::archive;
use dedoduro_core::clock::system_clock;
use dedoduro_core::database::connect;
use dedoduro_core::ids::PendingId;
use dedoduro_core::migration::migrate;
use dedodurod::admin::{confirm, create_token, list_tokens, passkey_code, revoke_token};
use dedodurod::app::AppState;
use dedodurod::archive::export::{CommitId, Refused};
use dedodurod::archive::github::MUTATION_PAUSE;
use dedodurod::archive::seal::generate;
use dedodurod::archive::{Archive, status};
use dedodurod::config::{ArchiveConfig, Config, StorageConfig};
use dedodurod::logging::log_filter;
use dedodurod::serve::serve_then_drain;
use dedodurod::storage::Storage;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use time::format_description::well_known::Rfc3339;

const DRAIN_TIME: Duration = Duration::from_secs(10);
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
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
    Passkey {
        #[command(subcommand)]
        command: PasskeyCommand,
    },
    Confirm {
        id: PendingId,
    },
    Archive {
        #[command(subcommand)]
        command: ArchiveCommand,
    },
}

#[derive(Subcommand)]
enum ArchiveCommand {
    Keygen,
    Run,
    Status,
    Export {
        folder: PathBuf,
        #[arg(long)]
        commit: Option<CommitId>,
    },
}

#[derive(Subcommand)]
enum PasskeyCommand {
    Code,
}

#[derive(Subcommand)]
enum TokenCommand {
    Create {
        #[arg(long)]
        label: String,
    },
    List,
    Revoke {
        #[arg(long)]
        label: String,
    },
}

fn main() -> ExitCode {
    let Cli { command } = Cli::parse();
    let result = match command.unwrap_or(Command::Serve) {
        Command::Serve => run_blocking(serve),
        Command::Migrate => run_blocking(migrate_only),
        Command::Token { command } => run_blocking(|| token(command)),
        Command::Passkey {
            command: PasskeyCommand::Code,
        } => run_blocking(code),
        Command::Confirm { id } => run_blocking(|| approve(id)),
        Command::Archive { command } => match command {
            ArchiveCommand::Keygen => keygen(),
            ArchiveCommand::Run => run_blocking(archive_now),
            ArchiveCommand::Status => run_blocking(archive_status),
            ArchiveCommand::Export { folder, commit } => {
                run_blocking(|| archive_export(folder, commit))
            }
        },
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("fatal: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn keygen() -> anyhow::Result<()> {
    std::io::stdout()
        .write_all(generate().expose().as_bytes())
        .context("cannot write the identity")
}

fn run_blocking<F, Fut>(task: F) -> anyhow::Result<()>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    tracing_subscriber::fmt()
        .json()
        .with_writer(std::io::stderr)
        .with_env_filter(log_filter(std::env::var("RUST_LOG").ok().as_deref()))
        .init();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot build the async runtime")?;
    let result = runtime.block_on(task());
    runtime.shutdown_background();
    result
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

async fn code() -> anyhow::Result<()> {
    let config = load_config()?;
    let database = connect(&config.database_url).await?;
    let (code, link) = passkey_code(&database, &system_clock(), &config.public_url).await?;
    println!("code: {}", code.expose());
    println!("register at: {link}");
    println!("the code works once, for 15 minutes");
    Ok(())
}

async fn approve(id: PendingId) -> anyhow::Result<()> {
    let config = load_config()?;
    let database = connect(&config.database_url).await?;
    let outcome = confirm(&database, &system_clock(), id).await?;
    println!("done: {}", outcome.summary);
    Ok(())
}

fn configured_archive(config: Option<ArchiveConfig>) -> anyhow::Result<Archive> {
    let config = config.context("the config has no [archive] section")?;
    Archive::new(config, MUTATION_PAUSE).context("cannot set up the archive")
}

fn object_storage(config: Option<&StorageConfig>) -> anyhow::Result<Option<Storage>> {
    config
        .map(Storage::s3)
        .transpose()
        .context("cannot set up the object storage")
}

async fn archive_now() -> anyhow::Result<()> {
    let config = load_config()?;
    let archive = configured_archive(config.archive)?;
    let storage = object_storage(config.storage.as_ref())?;
    let database = connect(&config.database_url).await?;
    let pushed = archive
        .run_to_end(&database, storage.as_ref(), &system_clock(), async |wait| {
            println!("GitHub asked to wait {} seconds", wait.as_secs());
            tokio::time::sleep(wait).await;
        })
        .await?;
    println!("{pushed}");
    Ok(())
}

async fn archive_status() -> anyhow::Result<()> {
    let config = load_config()?;
    let archive = configured_archive(config.archive)?;
    let database = connect(&config.database_url).await?;
    let state = archive::state(&database).await?;
    let next = archive.next_time(system_clock()())?;
    println!("{}", status(state.as_ref(), next));
    Ok(())
}

async fn archive_export(folder: PathBuf, commit: Option<CommitId>) -> anyhow::Result<()> {
    let config = load_config()?;
    let archive = configured_archive(config.archive)?;
    let exported = archive
        .export(&folder, commit.as_ref(), |Refused { path, reason }| {
            let causes: Vec<String> = anyhow::Chain::new(reason)
                .map(ToString::to_string)
                .collect();
            eprintln!("{path}: {}", causes.join(": "));
        })
        .await?;
    println!("{exported}");
    match exported.refused {
        0 => Ok(()),
        1 => anyhow::bail!("1 file of the repository was refused"),
        refused => anyhow::bail!("{refused} files of the repository were refused"),
    }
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
    let storage = object_storage(config.storage.as_ref())?;
    let archive = config
        .archive
        .map(|archive| configured_archive(Some(archive)))
        .transpose()?
        .map(Arc::new);
    let state = AppState::new(system_clock(), database, config.public_url)
        .with_time_zone(config.time_zone)
        .with_storage(storage)
        .with_archive(archive)
        .with_oidc(config.oidc);
    serve_then_drain(listener, state, shutdown_signal(), DRAIN_TIME)
        .await
        .context("the server stopped")
}

async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        tracing::error!("cannot listen for shutdown signals");
        std::future::pending::<()>().await;
        return;
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
    tracing::info!("shutting down");
}

async fn token(command: TokenCommand) -> anyhow::Result<()> {
    let config = load_config()?;
    let database = connect(&config.database_url).await?;
    let clock = system_clock();
    match command {
        TokenCommand::Create { label } => {
            let token = create_token(&database, &clock, &label).await?;
            println!("{}", token.expose());
        }
        TokenCommand::Revoke { label } => revoke_token(&database, &clock, &label).await?,
        TokenCommand::List => {
            for token in list_tokens(&database).await? {
                println!(
                    "{}\t{}\t{}\t{}",
                    token.label,
                    token.created_at.format(&Rfc3339)?,
                    format_optional(token.last_used_at)?,
                    if token.revoked_at.is_some() {
                        "revoked"
                    } else {
                        "active"
                    },
                );
            }
        }
    }
    Ok(())
}

fn format_optional(moment: Option<time::OffsetDateTime>) -> anyhow::Result<String> {
    match moment {
        Some(moment) => Ok(moment.format(&Rfc3339)?),
        None => Ok("never".to_owned()),
    }
}
