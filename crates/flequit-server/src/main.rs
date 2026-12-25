//! `flequit-server`: 同期サーバの実行ファイル

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use flequit_server::config::{Config, ConfigError, generate_storage_key};
use flequit_server::http;
use flequit_server::store::{Store, StoreError, normalize_email};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tracing_subscriber::EnvFilter;

const PURGE_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// The Flequit sync server.
#[derive(Parser)]
#[command(version)]
struct Arguments {
    /// The configuration file.
    #[arg(long, global = true, default_value = "flequit-server.toml")]
    config: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the server.
    Serve,
    /// Make the file that `storage_key_file` names. Keep a copy apart from the database.
    GenerateKey { path: PathBuf },
    /// Print an invitation code. It creates one account, within 7 days.
    Invite,
    /// Print a link that sets a new password, once, within a day.
    ResetPassword { email: String },
    /// Run once after restoring a backup, before `serve`: devices then sync from the start.
    AfterRestore,
}

#[derive(Debug, Error)]
enum Failure {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("cannot watch for signals: {0}")]
    Signal(#[from] ctrlc::Error),
    #[error("no account uses this email address")]
    UnknownEmail,
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    let arguments = Arguments::parse();
    match run(&arguments.config, arguments.command).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("flequit-server: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(config: &Path, command: Command) -> Result<(), Failure> {
    if let Command::GenerateKey { path } = &command {
        generate_storage_key(path)?;
        println!("{}", path.display());
        return Ok(());
    }
    let config = Config::load(config)?;
    let mut store = Store::connect(&config.database_url, config.storage_key.clone()).await?;
    match command {
        Command::Serve => return serve(config, store).await,
        Command::Invite => println!("{}", store.create_invite().await?),
        Command::ResetPassword { email } => {
            let email = normalize_email(&email).ok_or(Failure::UnknownEmail)?;
            let token = store
                .create_password_reset(&email)
                .await
                .map_err(|error| match error {
                    StoreError::NotFound => Failure::UnknownEmail,
                    other => other.into(),
                })?;
            println!("{}v1/auth/reset-password?token={token}", config.public_url);
        }
        Command::AfterRestore => println!("{}", store.renew_id().await?),
        Command::GenerateKey { .. } => {}
    }
    store.close().await?;
    Ok(())
}

async fn serve(config: Config, store: Store) -> Result<(), Failure> {
    store.check_content(config.content).await?;
    let router = http::router(
        store.clone(),
        config.public_url.clone(),
        config.registration,
        config.content,
    )
    .await?;
    let listener = TcpListener::bind(config.listen).await?;
    tracing::info!(listen = %listener.local_addr()?, public_url = %config.public_url, "started");

    let purging = tokio::spawn({
        let store = store.clone();
        async move {
            let mut interval = tokio::time::interval(PURGE_INTERVAL);
            loop {
                interval.tick().await;
                if let Err(error) = store.purge_expired().await {
                    tracing::warn!(%error, "cannot remove expired data");
                }
            }
        }
    });
    let stop = stop_signal()?;
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = stop.await;
        })
        .await?;
    purging.abort();
    store.close().await?;
    tracing::info!("stopped");
    Ok(())
}

/// Ctrl-C か、終了の要求（SIGTERM）が届いたら終わる
fn stop_signal() -> Result<oneshot::Receiver<()>, ctrlc::Error> {
    let (sender, receiver) = oneshot::channel();
    let mut sender = Some(sender);
    ctrlc::set_handler(move || {
        if let Some(sender) = sender.take() {
            let _ = sender.send(());
        }
    })?;
    Ok(receiver)
}
