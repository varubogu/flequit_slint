//! `flequit-server`: 同期サーバの実行ファイル

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};
use flequit_server::config::{Config, ConfigError, generate_storage_key, megabytes};
use flequit_server::http;
use flequit_server::page_files::{PageError, PageFiles};
use flequit_server::store::{
    ContentStatus, ConversionLimits, LoginMethods, Store, StoreError, normalize_email,
};
use flequit_sync::ContentMode;
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

/// 方式の変換で、進めるものが無いときに次を見るまでの間
const CONVERSION_INTERVAL: Duration = Duration::from_secs(5);

/// 切り替えた後、古い方式の本体を残しておく日数
const RETENTION_DAYS: u64 = 7;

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
    /// List the accounts, how much each one keeps here and how they log in.
    Accounts,
    /// Sign out every device of an account. Use it when an identity provider has closed the account:
    /// the server does not notice by itself. It does not stop the person from logging in again.
    SignOut {
        /// The email address, the name at the identity provider or the ID, as `accounts` lists them.
        account: String,
    },
    /// Delete an account with everything it owns on this server. Data on devices with the app stays
    /// there. This cannot be undone.
    DeleteAccount {
        /// The email address, the name at the identity provider or the ID, as `accounts` lists them.
        account: String,
        /// Delete it even if it owns projects that others take part in. Those stop syncing for them.
        #[arg(long)]
        with_shared_projects: bool,
    },
    /// Run once after restoring a backup, before `serve`: devices then sync from the start.
    AfterRestore,
    /// Change whether the server can read the content (`content` in the configuration file).
    #[command(subcommand)]
    Content(ContentCommand),
}

#[derive(Subcommand)]
enum ContentCommand {
    /// Read `content` from the configuration file again. A new value starts the conversion, in the
    /// background; the old value drops it.
    Apply,
    /// Show how far the conversion is.
    Status {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Switch to the converted content. Devices keep syncing meanwhile.
    Switch {
        /// Switch the spaces that are ready and leave the others as they are. Those switch by
        /// themselves once they are ready.
        #[arg(long)]
        leave_unfinished: bool,
    },
    /// Stop converting for now.
    Pause,
    /// Go on converting, and try again what had failed.
    Resume,
    /// Delete the old copies of the content, 7 days after the switch.
    Finalize,
}

#[derive(Debug, Error)]
enum Failure {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("web: {0}")]
    Page(#[from] PageError),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("cannot watch for signals: {0}")]
    Signal(#[from] ctrlc::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("the switch is less than {RETENTION_DAYS} days ago; the old copies stay until then")]
    TooEarly,
    #[error("no account uses this email address")]
    UnknownEmail,
    #[error("this server takes no passwords (password_login = false)")]
    NoPasswords,
    #[error("no account has this name; see `flequit-server accounts`")]
    UnknownAccount,
    #[error("several accounts have this name; use the ID that `flequit-server accounts` lists")]
    AmbiguousAccount,
    #[error(
        "the account owns {0} projects that others take part in; ask the person to hand them over, or \
         add --with-shared-projects to delete them too"
    )]
    SharedProjects(usize),
}

async fn only_account(store: &Store, name: &str) -> Result<Uuid, Failure> {
    match store.accounts_named(name).await?[..] {
        [] => Err(Failure::UnknownAccount),
        [id] => Ok(id),
        _ => Err(Failure::AmbiguousAccount),
    }
}

fn ways(methods: &LoginMethods) -> String {
    let password = methods
        .email
        .iter()
        .map(|email| format!("password: {email}"));
    let identities = methods
        .identities
        .iter()
        .map(|identity| format!("{}: {}", identity.issuer, identity.label));
    let passkeys = methods
        .passkeys
        .iter()
        .map(|passkey| format!("passkey: {}", passkey.name));
    password
        .chain(identities)
        .chain(passkeys)
        .collect::<Vec<_>>()
        .join(", ")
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
    let mut store = Store::connect(&config.database_url, config.storage_key.clone())
        .await?
        .with_storage_limit(config.storage_limit);
    match command {
        Command::Serve => return serve(config, store).await,
        Command::Invite => println!("{}", store.create_invite().await?),
        Command::ResetPassword { .. } if !config.login.has_passwords => {
            return Err(Failure::NoPasswords);
        }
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
        Command::Accounts => {
            for account in store.accounts().await? {
                let used = megabytes(account.stored_bytes);
                println!("{}  {used}  {}", account.id, ways(&account.methods));
            }
        }
        Command::SignOut { account } => {
            let id = only_account(&store, &account).await?;
            println!("signed out {} devices", store.sign_out(id).await?);
        }
        Command::DeleteAccount {
            account,
            with_shared_projects,
        } => {
            let id = only_account(&store, &account).await?;
            match store.shared_projects(id).await? {
                count if count > 0 && !with_shared_projects => {
                    return Err(Failure::SharedProjects(count));
                }
                _ => store.delete_account(id, with_shared_projects).await?,
            }
            println!("deleted {id}");
        }
        Command::AfterRestore => println!("{}", store.renew_id().await?),
        Command::Content(command) => content(&config, &store, command).await?,
        Command::GenerateKey { .. } => {}
    }
    store.close().await?;
    Ok(())
}

async fn content(config: &Config, store: &Store, command: ContentCommand) -> Result<(), Failure> {
    match command {
        ContentCommand::Apply => {
            store.set_content_target(config.content).await?;
            println!("{}", summary(&store.content_status().await?));
        }
        ContentCommand::Status { json } => {
            let status = store.content_status().await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                println!("{}", summary(&status));
            }
        }
        ContentCommand::Switch { leave_unfinished } => {
            let report = store
                .switch_content(leave_unfinished, &ConversionLimits::default())
                .await?;
            println!("switched {} spaces", report.switched);
            if report.left > 0 {
                println!(
                    "{} spaces stay as they are for now and switch by themselves once ready",
                    report.left
                );
            }
        }
        ContentCommand::Pause => store.pause_content_change(true).await?,
        ContentCommand::Resume => store.pause_content_change(false).await?,
        ContentCommand::Finalize => {
            let retention = Duration::from_secs(RETENTION_DAYS * 24 * 60 * 60);
            let finalized = store.finalize_content(retention).await?;
            if finalized.cleaned == 0 && finalized.kept > 0 {
                return Err(Failure::TooEarly);
            }
            println!("deleted the old copies of {} spaces", finalized.cleaned);
            if finalized.kept > 0 {
                println!(
                    "{} spaces switched less than {RETENTION_DAYS} days ago and keep theirs",
                    finalized.kept
                );
            }
            if finalized.cleaned > 0 && store.content().await?.content == ContentMode::Sealed {
                println!(
                    "backups made before the switch still hold content that this server can read; \
                     delete them once you no longer need them"
                );
            }
        }
    }
    Ok(())
}

fn summary(status: &ContentStatus) -> String {
    let mut lines = vec![format!(
        "content: {}, target: {}{}",
        status.content.as_str(),
        status.target.as_str(),
        if status.is_paused { " (paused)" } else { "" }
    )];
    lines.extend(status.problem.iter().map(|why| format!("stopped: {why}")));
    lines.push(format!(
        "spaces: {}, already {}: {}, ready to switch: {}",
        status.spaces,
        status.target.as_str(),
        status.done,
        status.ready
    ));
    for (reason, count) in status.reasons() {
        lines.push(format!("  {count}: {}", reason.as_str()));
    }
    lines.push(format!("items not copied yet: {}", status.items_behind));
    lines.push(format!("spaces with an old copy: {}", status.kept_copies));
    if status.calendar_feeds > 0 && status.target == ContentMode::Sealed {
        lines.push(format!(
            "calendars that stop working once switched: {}",
            status.calendar_feeds
        ));
    }
    if status.is_ready() {
        lines.push("ready: run `flequit-server content switch`".into());
    }
    lines.join("\n")
}

/// 方式の変換を裏で進める。変換するものが無い間は、ときどき目標を見るだけ
async fn convert(store: Store) {
    let worker = Uuid::new_v4();
    let limits = ConversionLimits::default();
    let mut last = None;
    loop {
        match store.convert(worker, &limits).await {
            Ok(progress) if progress.did_work => continue,
            Ok(progress) if !progress.is_changing => {
                last = None;
                tokio::time::sleep(CONVERSION_INTERVAL).await;
                continue;
            }
            Ok(_) => {}
            Err(error) => tracing::error!(%error, "cannot convert the content"),
        }
        match store.content_status().await {
            Ok(status) => {
                let now = (status.is_ready(), status.reasons(), status.problem.clone());
                if last.as_ref() != Some(&now) {
                    tracing::info!(status = %summary(&status).replace('\n', "; "), "content change");
                }
                last = Some(now);
            }
            Err(error) => tracing::error!(%error, "cannot read the content status"),
        }
        tokio::time::sleep(CONVERSION_INTERVAL).await;
    }
}

async fn serve(config: Config, store: Store) -> Result<(), Failure> {
    store.set_content_target(config.content).await?;
    let router = http::router(
        store.clone(),
        config.public_url.clone(),
        config.login.clone(),
        config.web.as_deref().map(PageFiles::load).transpose()?,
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
    let converting = tokio::spawn(convert(store.clone()));
    let stop = stop_signal()?;
    let notices = store.clone();
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            let _ = stop.await;
            // 開いたままの通知を閉じないと、残りの要求を待ち終わらない
            notices.stop_notices();
        })
        .await?;
    purging.abort();
    converting.abort();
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
