//! Settings > Account: the public users registered on this device.
//!
//! This device's machine account (① in the design) holds any number of public
//! users (②). The first of them is the default: tasks and projects are written
//! as that user, and the sidebar's account menu shows it. Only the names can be
//! changed for now; adding users kept in cloud storage or on a server waits for
//! synchronisation (`plans/plan.md` 5.5).
//!
//! Design: `docs/ja/develop/design/data/authentication.md`

use std::sync::{Arc, Mutex};

use flequit_core::InfrastructureRepositoriesTrait;
use flequit_core::facades::{account_facades, user_facades};
use flequit_core::services::account_service::RegisteredUser;
use flequit_model::models::accounts::account_user::AuthMethod;
use flequit_model::types::id_types::UserId;
use slint::{ComponentHandle, ModelRc, VecModel, Weak};
use tokio::runtime::Handle;

use super::{SharedState, query, report_error};
use crate::bindings::{AccountUserItem, AccountUserKind, Actions, AppWindow, SettingsState};
use crate::error::UiError;
use crate::viewmodels::search::UserEntry;

pub(super) fn bind<R>(
    window: &AppWindow,
    state: &Arc<Mutex<SharedState>>,
    repositories: &Arc<R>,
    runtime: &Handle,
) where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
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

/// Reads the registered users, makes the default one the author of new
/// writes, and publishes them to the settings and the account menu.
pub(super) async fn load<R>(
    weak: &Weak<AppWindow>,
    state: &Arc<Mutex<SharedState>>,
    repositories: &R,
) where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let registered = match account_facades::list_registered_users(repositories).await {
        Ok(registered) => registered,
        Err(error) => {
            let ui_error = UiError::from(error);
            tracing::error!(%ui_error, "failed to load the registered users");
            report_error(weak, ui_error.code());
            return;
        }
    };
    let Some(primary) = registered.first() else {
        tracing::warn!("no registered user; writes will be rejected");
        return;
    };
    state.lock().expect("shared state poisoned").current_user = Some(primary.registration.user_id);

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
