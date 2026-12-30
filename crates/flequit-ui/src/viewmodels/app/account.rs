//! Settings > Account: the public users registered on this device.
//!
//! This device's machine account (① in the design) holds any number of public
//! users (②). The first of them is the default: new projects belong to it, and
//! the sidebar's account menu shows it. Writes to a project are recorded as the
//! registered user who takes part in it. Only the names can be changed here;
//! users are added from Settings > Data sync, by joining a sync folder or server.
//!
//! Design: `docs/ja/develop/design/data/authentication.md`

use std::sync::{Arc, Mutex};

use flequit_core::InfrastructureRepositoriesTrait;
use flequit_core::facades::{account_facades, user_facades};
use flequit_core::ports::signing::SecretStore;
use flequit_core::services::account_service::RegisteredUser;
use flequit_model::models::accounts::account_user::AuthMethod;
use flequit_model::types::id_types::UserId;
use flequit_platform::runtime::Handle;
use flequit_platform::{Capability, Platform};
use slint::{ComponentHandle, ModelRc, VecModel, Weak};

use super::{SharedState, query, report_error};
use crate::bindings::{AccountUserItem, AccountUserKind, Actions, AppWindow, SettingsState};
use crate::error::UiError;
use crate::viewmodels::search::UserEntry;

pub(super) fn bind<R>(
    window: &AppWindow,
    state: &Arc<Mutex<SharedState>>,
    repositories: &Arc<R>,
    platform: &Arc<dyn Platform>,
    runtime: &Handle,
) where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    bind_signing(window, repositories, platform, runtime);

    let weak = window.as_weak();
    let state = Arc::clone(state);
    let repositories = Arc::clone(repositories);
    let runtime = runtime.clone();
    window
        .global::<Actions>()
        .on_rename_account_user(move |user_id, display_name| {
            let Ok(user_id) = UserId::try_from_str(&user_id) else {
                tracing::warn!(%user_id, "rename asked for a user id that is not a UUID");
                report_error(&weak, "input.malformed-id");
                return;
            };
            let weak = weak.clone();
            let state = Arc::clone(&state);
            let repositories = Arc::clone(&repositories);
            runtime.spawn(async move {
                let renamed = account_facades::rename_registered_user(
                    repositories.as_ref(),
                    &user_id,
                    display_name.as_str(),
                )
                .await;
                if let Err(error) = renamed {
                    let ui_error = UiError::from(error);
                    tracing::warn!(%ui_error, "failed to rename a registered user");
                    report_error(&weak, ui_error.code());
                }
                // Republished either way: a refused name goes back to the stored one.
                load(&weak, &state, repositories.as_ref()).await;
                refresh_search_users(&state, repositories.as_ref()).await;
            });
        });
}

/// Works out which registered user is "me" in each project.
///
/// On failure the previous answer stays, so writes go on.
pub(super) async fn refresh_own_users<R>(state: &Arc<Mutex<SharedState>>, repositories: &R)
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match account_facades::load_own_users(repositories).await {
        Ok(Some(own_users)) => {
            state.lock().expect("shared state poisoned").own_users = Some(own_users);
        }
        Ok(None) => tracing::warn!("no registered user; writes will be rejected"),
        Err(error) => {
            let ui_error = UiError::from(error);
            tracing::warn!(%ui_error, "failed to work out the user of each project");
        }
    }
}

/// Reads the registered users, works out the author of new writes, and
/// publishes them to the settings and the account menu.
pub(super) async fn load<R>(
    weak: &Weak<AppWindow>,
    state: &Arc<Mutex<SharedState>>,
    repositories: &R,
) where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    refresh_own_users(state, repositories).await;
    let registered = match account_facades::list_registered_users(repositories).await {
        Ok(registered) => registered,
        Err(error) => {
            let ui_error = UiError::from(error);
            tracing::error!(%ui_error, "failed to load the registered users");
            report_error(weak, ui_error.code());
            return;
        }
    };
    if registered.is_empty() {
        return;
    }

    let items: Vec<AccountUserItem> = registered
        .iter()
        .enumerate()
        .map(|(index, registered)| item(registered, index == 0))
        .collect();
    let posted = weak.upgrade_in_event_loop(move |window| {
        let settings = window.global::<SettingsState>();
        let primary = &items[0];
        settings.set_account_name(primary.display_name.clone());
        settings.set_account_email(primary.email.clone());
        settings.set_account_users(ModelRc::new(VecModel::from(items)));
    });
    if let Err(error) = posted {
        tracing::error!(%error, "could not publish the registered users to settings");
    }
}

/// Re-reads every user for `@user` search, so a renamed user is found by its new name.
pub(super) async fn refresh_search_users<R>(state: &Arc<Mutex<SharedState>>, repositories: &R)
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    match user_facades::list_users(repositories).await {
        Ok(users) => query::set_users(
            state,
            users
                .into_iter()
                .filter(|user| !user.deleted)
                .map(|user| UserEntry {
                    id: user.id.as_str(),
                    display_name: user.display_name,
                    handle: user.handle_id,
                })
                .collect(),
        ),
        Err(error) => {
            let ui_error = UiError::from(error);
            tracing::warn!(%ui_error, "failed to load users; @user search is unavailable");
        }
    }
}

fn item(registered: &RegisteredUser, primary: bool) -> AccountUserItem {
    let registration = &registered.registration;
    let email = registered
        .user
        .as_ref()
        .and_then(|user| user.email.clone())
        .or_else(|| registration.email.clone())
        .unwrap_or_default();
    AccountUserItem {
        user_id: registration.user_id.as_str().into(),
        display_name: registered
            .user
            .as_ref()
            .map(|user| user.display_name.clone())
            .unwrap_or_default()
            .into(),
        email: email.into(),
        kind: match registration.auth_method {
            AuthMethod::Local => AccountUserKind::Local,
            AuthMethod::CloudStorage => AccountUserKind::CloudStorage,
            AuthMethod::Server => AccountUserKind::Server,
        },
        primary,
    }
}

/// The OS credential store, reached through `flequit-platform`. Secrets never go to a file.
pub(super) struct PlatformSecretStore(pub(super) Arc<dyn Platform>);

impl SecretStore for PlatformSecretStore {
    fn read_secret(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
        self.0.read_secret(name).map_err(|error| error.to_string())
    }

    fn write_secret(&self, name: &str, secret: &[u8]) -> Result<(), String> {
        self.0
            .write_secret(name, secret)
            .map_err(|error| error.to_string())
    }

    fn delete_secret(&self, name: &str) -> Result<(), String> {
        self.0
            .delete_secret(name)
            .map_err(|error| error.to_string())
    }
}

fn bind_signing<R>(
    window: &AppWindow,
    repositories: &Arc<R>,
    platform: &Arc<dyn Platform>,
    runtime: &Handle,
) where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    let actions = window.global::<Actions>();
    {
        let weak = window.as_weak();
        let repositories = Arc::clone(repositories);
        let platform = Arc::clone(platform);
        let runtime = runtime.clone();
        actions.on_set_up_signing(move || {
            if let Some(window) = weak.upgrade() {
                window.global::<SettingsState>().set_signing_busy(true);
            }
            let weak = weak.clone();
            let repositories = Arc::clone(&repositories);
            let store = PlatformSecretStore(Arc::clone(&platform));
            runtime.spawn(async move {
                let result = account_facades::set_up_signing(repositories.as_ref(), &store).await;
                let (fingerprint, recovery_code) = match result {
                    Ok(setup) => (Some(setup.fingerprint), setup.recovery_code),
                    Err(error) => {
                        let ui_error = UiError::from(error);
                        tracing::error!(%ui_error, "failed to make signing keys");
                        report_error(&weak, ui_error.code());
                        (None, String::new())
                    }
                };
                let posted = weak.upgrade_in_event_loop(move |window| {
                    let settings = window.global::<SettingsState>();
                    settings.set_signing_busy(false);
                    if let Some(fingerprint) = fingerprint {
                        settings.set_signing_fingerprint(fingerprint.into());
                    }
                    settings.set_signing_recovery_code(recovery_code.into());
                });
                if let Err(error) = posted {
                    tracing::error!(%error, "could not publish the signing keys");
                }
            });
        });
    }
    {
        let weak = window.as_weak();
        actions.on_dismiss_recovery_code(move || {
            if let Some(window) = weak.upgrade() {
                window
                    .global::<SettingsState>()
                    .set_signing_recovery_code(Default::default());
            }
        });
    }
}

/// Starts signing changes with this device's key when the default user has
/// keys, and publishes the fingerprint. Does nothing where there is no OS
/// credential store.
pub(super) async fn activate_signing<R>(
    weak: &Weak<AppWindow>,
    repositories: &R,
    platform: &Arc<dyn Platform>,
) where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    if !platform.capabilities().has(Capability::CredentialStore) {
        return;
    }
    let store = PlatformSecretStore(Arc::clone(platform));
    match account_facades::activate_signing(repositories, &store).await {
        Ok(true) => tracing::info!("signing changes with this device's key"),
        Ok(false) => {}
        Err(error) => {
            // Without the key, changes are written unsigned; nothing else stops.
            tracing::warn!(error = %UiError::from(error), "could not start signing changes");
        }
    }
    let fingerprint = match account_facades::signing_status(repositories).await {
        Ok(status) => status.fingerprint.unwrap_or_default(),
        Err(error) => {
            tracing::warn!(error = %UiError::from(error), "could not read the signing status");
            return;
        }
    };
    let posted = weak.upgrade_in_event_loop(move |window| {
        window
            .global::<SettingsState>()
            .set_signing_fingerprint(fingerprint.into());
    });
    if let Err(error) = posted {
        tracing::error!(%error, "could not publish the signing status");
    }
}
