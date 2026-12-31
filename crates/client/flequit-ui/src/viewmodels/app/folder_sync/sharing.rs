//! Settings > Data sync: projects shared with other people through a shared
//! folder each, the sync server or both; invite codes, join requests and members.
//!
//! Design: `docs/ja/develop/design/data/folder-sync.md` and
//! `docs/ja/develop/design/data/server-sync.md` ("プロジェクトの共有")

use std::collections::HashSet;
use std::path::PathBuf;

use flequit_core::InfrastructureRepositoriesTrait;
use flequit_core::facades::project_sharing_facades::{self as sharing, SharedFolder};
use flequit_core::facades::server_sharing_facades::{self as server_sharing, ServerSharedProject};
use flequit_core::facades::server_sync_facades::ServerSyncError;
use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_model::types::project_types::MemberRole;
use flequit_platform::Platform;
use slint::{ModelRc, SharedString, VecModel};

use super::{Context, fail, post, server};
use crate::bindings::{Actions, MemberItem, MemberRequestItem, SharedProjectItem, SyncProjectItem};
use crate::viewmodels::app::{reload_projects, report_error};

/// The shared folders remembered on this device.
pub(super) fn shared_folders<R>(context: &Context<R>) -> Vec<SharedFolder> {
    context
        .memory
        .shared_project_folders()
        .into_iter()
        .filter_map(|(id, folder)| {
            Some(SharedFolder {
                project_id: ProjectId::try_from_str(&id).ok()?,
                folder: PathBuf::from(folder),
            })
        })
        .collect()
}

fn parse_ids(project_id: &str, user_id: &str) -> Option<(ProjectId, UserId)> {
    Some((
        ProjectId::try_from_str(project_id).ok()?,
        UserId::try_from_str(user_id).ok()?,
    ))
}

fn folder_of<R>(context: &Context<R>, project_id: &ProjectId) -> Option<SharedFolder> {
    shared_folders(context)
        .into_iter()
        .find(|shared| shared.project_id == *project_id)
}

/// Syncs every shared folder (manual projects only on "Sync now"). Returns
/// whether anything was rebuilt from what arrived.
pub(super) async fn sync_shared_folders<R>(
    context: &Context<R>,
    manual: &HashSet<ProjectId>,
    manual_run: bool,
) -> (bool, usize, usize)
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    let mut rebuilt = false;
    let (mut applied, mut held) = (0, 0);
    for shared in shared_folders(context) {
        if !manual_run && manual.contains(&shared.project_id) {
            continue;
        }
        match sharing::sync_shared(context.repositories.as_ref(), &shared).await {
            Ok(report) => {
                rebuilt |= !report.rebuilt_projects.is_empty() || report.user_rebuilt;
                applied += report.applied_changes;
                held += report.quarantined_changes;
            }
            Err(error) => tracing::warn!(%error, "shared folder sync failed"),
        }
    }
    (rebuilt, applied, held)
}

/// Publishes the shared projects, their members and requests, and the own
/// projects that can still be shared.
pub(super) async fn refresh<R>(context: &Context<R>)
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    refresh_with(context, true).await;
}

/// [`refresh`]. Unless `ask_server`, what the server said last is shown again.
pub(super) async fn refresh_with<R>(context: &Context<R>, ask_server: bool)
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    let repositories = context.repositories.as_ref();
    let platform = context.platform.as_ref();
    let shared = shared_folders(context);
    let shared_ids: HashSet<ProjectId> = shared.iter().map(|s| s.project_id).collect();
    let on_server = server_sharing::shared_projects(repositories)
        .await
        .unwrap_or_default();
    let server_requests = server::member_requests(context, ask_server).await;
    let mut items = Vec::with_capacity(shared.len() + on_server.len());
    for folder in &shared {
        let server = on_server
            .iter()
            .find(|project| project.project_id == folder.project_id);
        items.push(
            read_row(
                repositories,
                platform,
                &folder.project_id,
                Some(folder),
                server,
            )
            .await,
        );
    }
    for project in &on_server {
        if !shared_ids.contains(&project.project_id) {
            items.push(
                read_row(
                    repositories,
                    platform,
                    &project.project_id,
                    None,
                    Some(project),
                )
                .await,
            );
        }
    }
    for (project_id, request) in server_requests {
        let id = project_id.to_string();
        if let Some(row) = items.iter_mut().find(|row| row.project_id == id) {
            row.requests.push(request_item(request, true));
        }
    }
    let unlinked: Vec<SyncProjectItem> = sharing::unlinked_projects(repositories, &shared)
        .await
        .unwrap_or_default()
        .into_iter()
        // Those on the server sync without a folder.
        .filter(|(id, _)| !on_server.iter().any(|project| project.project_id == *id))
        .map(|(id, name)| SyncProjectItem {
            project_id: id.to_string().into(),
            name: name.into(),
            manual: false,
        })
        .collect();
    let shareable: Vec<SyncProjectItem> = sharing::owned_projects(repositories)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|(id, _)| !shared_ids.contains(id))
        .map(|(id, name)| SyncProjectItem {
            project_id: id.to_string().into(),
            name: name.into(),
            manual: false,
        })
        .collect();
    post(&context.weak, move |settings| {
        let items: Vec<SharedProjectItem> = items
            .into_iter()
            .map(|row| SharedProjectItem {
                project_id: row.project_id.into(),
                name: row.name.into(),
                folder: row.folder.into(),
                on_server: row.on_server,
                is_owner: row.is_owner,
                invite_code: row.invite_code.into(),
                server_invite_code: row.server_invite_code.into(),
                waiting: row.waiting,
                received: row.received,
                has_left: row.has_left,
                members: ModelRc::new(VecModel::from(row.members)),
                requests: ModelRc::new(VecModel::from(row.requests)),
            })
            .collect();
        settings.set_shared_projects(ModelRc::new(VecModel::from(items)));
        settings.set_unlinked_projects(ModelRc::new(VecModel::from(unlinked)));
        settings.set_shareable_projects(ModelRc::new(VecModel::from(shareable)));
    });
}

/// A shared project read in the background. Slint models are not `Send`, so
/// the item is made on the UI thread.
struct SharedRow {
    project_id: String,
    name: String,
    folder: String,
    on_server: bool,
    is_owner: bool,
    invite_code: String,
    server_invite_code: String,
    waiting: bool,
    received: bool,
    has_left: bool,
    members: Vec<MemberItem>,
    requests: Vec<MemberRequestItem>,
}

fn request_item(request: sharing::MemberRequestView, on_server: bool) -> MemberRequestItem {
    MemberRequestItem {
        user_id: request.user_id.to_string().into(),
        display_name: request.display_name.into(),
        fingerprint: request.fingerprint.into(),
        on_server,
    }
}

/// Everything but the requests made through the server.
async fn read_row<R>(
    repositories: &R,
    platform: &dyn Platform,
    project_id: &ProjectId,
    folder: Option<&SharedFolder>,
    server: Option<&ServerSharedProject>,
) -> SharedRow
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    let summary = sharing::project_summary(repositories, project_id)
        .await
        .ok()
        .flatten();
    let received = summary.is_some();
    let (name, is_owner, has_left) = summary
        .map(|summary| (summary.name, summary.is_owner, summary.has_left))
        .unwrap_or_default();
    let waiting = server.is_some_and(|project| project.is_waiting);
    let mut row = SharedRow {
        project_id: project_id.to_string(),
        name,
        folder: String::new(),
        on_server: server.is_some_and(|project| project.is_on_server),
        is_owner,
        invite_code: String::new(),
        server_invite_code: server
            .and_then(|project| project.invite_code.clone())
            .unwrap_or_default(),
        waiting,
        received,
        has_left: has_left && !waiting,
        members: Vec::new(),
        requests: Vec::new(),
    };
    if let Some(folder) = folder {
        row.folder = platform.folder_name(&folder.folder);
        if is_owner {
            row.invite_code = sharing::invite_code(repositories, project_id)
                .await
                .unwrap_or_default();
        }
        row.requests = sharing::member_requests(repositories, folder)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|request| request_item(request, false))
            .collect();
    }
    if received {
        row.members = sharing::members(repositories, project_id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|member| MemberItem {
                user_id: member.user_id.to_string().into(),
                display_name: member.display_name.into(),
                role: member.role.as_str().into(),
                is_me: member.is_me,
            })
            .collect();
    }
    row
}

async fn is_on_server<R>(context: &Context<R>, project_id: &ProjectId) -> bool
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    server_sharing::shared_projects(context.repositories.as_ref())
        .await
        .unwrap_or_default()
        .iter()
        .any(|project| project.project_id == *project_id && project.is_on_server)
}

/// After changing who the members are: the server learns it right away, so that
/// a removed member stops receiving.
async fn members_changed<R>(context: Context<R>, project_id: &ProjectId)
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    if is_on_server(&context, project_id).await {
        super::sync(context, true).await;
    } else {
        refresh(&context).await;
    }
}

fn fail_server<R>(context: &Context<R>, error: ServerSyncError, what: &'static str) {
    let error = server::ui_error(error);
    tracing::error!(%error, "{what}");
    report_error(&context.weak, error.code());
}

fn show_joined<R>(context: &Context<R>, fingerprint: String) {
    post(&context.weak, move |settings| {
        settings.set_join_fingerprint(fingerprint.into());
        settings.set_join_code(SharedString::new());
    });
}

/// Asks to join through the server the user is logged in to.
async fn join_on_server<R>(context: Context<R>, code: &str)
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    if !server::available(context.platform.as_ref()) {
        return report_error(&context.weak, "platform.unavailable");
    }
    set_busy(&context, true);
    let joined = {
        let _running = context.running.lock().await;
        server_sharing::join_with_invite(
            context.repositories.as_ref(),
            &server::store(&context),
            code,
        )
        .await
    };
    set_busy(&context, false);
    match joined {
        Ok((_, fingerprint)) => show_joined(&context, fingerprint),
        Err(ServerSyncError::OtherServer(url)) => {
            post(&context.weak, move |settings| {
                settings.set_join_server(url.into());
            });
        }
        Err(error) => fail_server(&context, error, "failed to ask to join"),
    }
    // What the sync on the way merged is not reported again.
    reload(&context).await;
}

/// Rereads the projects after an action that itself synced (what it merged is
/// not reported again by the next sync), then republishes the settings.
async fn reload<R>(context: &Context<R>)
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    reload_projects(
        &context.weak,
        &context.state,
        &context.repositories,
        context.timezone,
    )
    .await;
    refresh(context).await;
}

fn set_busy<R>(context: &Context<R>, busy: bool) {
    post(&context.weak, move |settings| {
        settings.set_sharing_busy(busy)
    });
}

/// Asks for a folder. `None` when cancelled or unavailable (then reported).
async fn pick_folder<R>(context: &Context<R>) -> Option<PathBuf> {
    match context.platform.pick_folder().await {
        Ok(folder) => folder,
        Err(error) => {
            tracing::warn!(%error, "could not open the folder picker");
            report_error(&context.weak, "platform.unavailable");
            None
        }
    }
}

fn role_of(key: &str) -> Option<MemberRole> {
    MemberRole::parse(key).filter(|role| *role != MemberRole::Owner)
}

pub(super) fn bind<R>(context: &Context<R>, actions: &Actions<'_>)
where
    R: InfrastructureRepositoriesTrait + Send + Sync + 'static,
{
    {
        let context = context.clone();
        actions.on_share_project(move |project_id| {
            let context = context.clone();
            let Ok(project_id) = ProjectId::try_from_str(&project_id) else {
                report_error(&context.weak, "input.malformed-id");
                return;
            };
            context.runtime.clone().spawn(async move {
                let Some(folder) = pick_folder(&context).await else {
                    return;
                };
                set_busy(&context, true);
                let shared =
                    sharing::share_project(context.repositories.as_ref(), &project_id, &folder)
                        .await;
                set_busy(&context, false);
                if let Err(error) = shared {
                    return fail(&context, error, "failed to share a project");
                }
                context.memory.set_shared_project_folder(
                    project_id.to_string(),
                    Some(folder.to_string_lossy().into_owned()),
                );
                refresh(&context).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_join_shared_project(move |code| {
            let context = context.clone();
            let code = code.to_string();
            context.runtime.clone().spawn(async move {
                post(&context.weak, |settings| {
                    settings.set_join_server(SharedString::new());
                });
                if server_sharing::is_server_invite(&code) {
                    return join_on_server(context, &code).await;
                }
                // A mistyped code: there are no folders to join through either.
                if server::keeps_everything(context.platform.as_ref()) {
                    return report_error(&context.weak, "server.invite-unusable");
                }
                let Some(folder) = pick_folder(&context).await else {
                    return;
                };
                set_busy(&context, true);
                let joined =
                    sharing::join_with_invite(context.repositories.as_ref(), &code, &folder).await;
                set_busy(&context, false);
                let (project_id, fingerprint) = match joined {
                    Ok(joined) => joined,
                    Err(error) => return fail(&context, error, "failed to join a shared project"),
                };
                context.memory.set_shared_project_folder(
                    project_id.to_string(),
                    Some(folder.to_string_lossy().into_owned()),
                );
                show_joined(&context, fingerprint);
                super::sync(context, true).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_copy_invite_code(move |code| {
            let context = context.clone();
            let runtime = context.runtime.clone();
            runtime.spawn(async move {
                match context.platform.copy_text(&code).await {
                    Ok(()) => post(&context.weak, move |settings| {
                        settings.set_copied_code(code)
                    }),
                    Err(error) => {
                        tracing::warn!(%error, "cannot copy an invite code");
                        report_error(&context.weak, "clipboard.refused");
                    }
                }
            });
        });
    }

    {
        let weak = context.weak.clone();
        actions.on_dismiss_join_fingerprint(move || {
            post(&weak, |settings| {
                settings.set_join_fingerprint(SharedString::new())
            });
        });
    }

    {
        let context = context.clone();
        actions.on_stop_sharing(move |project_id| {
            context
                .memory
                .set_shared_project_folder(project_id.to_string(), None);
            let context = context.clone();
            context
                .runtime
                .clone()
                .spawn(async move { refresh(&context).await });
        });
    }

    {
        let context = context.clone();
        actions.on_link_shared_folder(move |project_id| {
            let context = context.clone();
            let Ok(project_id) = ProjectId::try_from_str(&project_id) else {
                report_error(&context.weak, "input.malformed-id");
                return;
            };
            context.runtime.clone().spawn(async move {
                let Some(folder) = pick_folder(&context).await else {
                    return;
                };
                set_busy(&context, true);
                let linked = {
                    let _running = context.running.lock().await;
                    sharing::link_shared_folder(context.repositories.as_ref(), &project_id, &folder)
                        .await
                };
                set_busy(&context, false);
                if let Err(error) = linked {
                    return fail(&context, error, "failed to use a shared folder");
                }
                context.memory.set_shared_project_folder(
                    project_id.to_string(),
                    Some(folder.to_string_lossy().into_owned()),
                );
                reload(&context).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_leave_project(move |project_id| {
            let context = context.clone();
            let Ok(project_id) = ProjectId::try_from_str(&project_id) else {
                report_error(&context.weak, "input.malformed-id");
                return;
            };
            context.runtime.clone().spawn(async move {
                let folder = folder_of(&context, &project_id);
                let on_server = is_on_server(&context, &project_id).await;
                set_busy(&context, true);
                {
                    let _running = context.running.lock().await;
                    let repositories = context.repositories.as_ref();
                    if on_server
                        && let Err(error) = server_sharing::leave_project(
                            repositories,
                            &server::store(&context),
                            &project_id,
                        )
                        .await
                    {
                        // Leaving is noted here; the next sync tells the server.
                        fail_server(&context, error, "failed to leave a project on the server");
                    }
                    if let Some(shared) = folder {
                        // Forgotten only once the others can read that this user left.
                        match sharing::leave_project(repositories, &shared).await {
                            Ok(()) => context
                                .memory
                                .set_shared_project_folder(project_id.to_string(), None),
                            Err(error) => fail(&context, error, "failed to leave a project"),
                        }
                    }
                }
                set_busy(&context, false);
                reload(&context).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_transfer_ownership(move |project_id, user_id| {
            let context = context.clone();
            let Some((project_id, user_id)) = parse_ids(&project_id, &user_id) else {
                report_error(&context.weak, "input.malformed-id");
                return;
            };
            context.runtime.clone().spawn(async move {
                let folder = folder_of(&context, &project_id);
                let on_server = is_on_server(&context, &project_id).await;
                set_busy(&context, true);
                {
                    let _running = context.running.lock().await;
                    let repositories = context.repositories.as_ref();
                    if on_server {
                        let handed = server_sharing::transfer_ownership(
                            repositories,
                            &server::store(&context),
                            &project_id,
                            &user_id,
                        )
                        .await;
                        if let Err(error) = handed {
                            fail_server(&context, error, "failed to hand a project over");
                        } else if let Some(shared) = folder
                            && let Err(error) = sharing::sync_shared(repositories, &shared).await
                        {
                            fail(
                                &context,
                                error,
                                "failed to write the hand-over to the folder",
                            );
                        }
                    } else if let Some(shared) = folder
                        && let Err(error) =
                            sharing::transfer_ownership(repositories, &shared, &user_id).await
                    {
                        fail(&context, error, "failed to hand a project over");
                    }
                }
                set_busy(&context, false);
                reload(&context).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_approve_member(move |project_id, user_id, role| {
            let context = context.clone();
            let (Some((project_id, user_id)), Some(role)) =
                (parse_ids(&project_id, &user_id), role_of(&role))
            else {
                report_error(&context.weak, "input.malformed-id");
                return;
            };
            context.runtime.clone().spawn(async move {
                let Some(shared) = folder_of(&context, &project_id) else {
                    return;
                };
                if let Err(error) =
                    sharing::approve_member(context.repositories.as_ref(), &shared, &user_id, role)
                        .await
                {
                    return fail(&context, error, "failed to approve a member");
                }
                refresh(&context).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_reject_member(move |project_id, user_id| {
            let context = context.clone();
            let Some((project_id, user_id)) = parse_ids(&project_id, &user_id) else {
                report_error(&context.weak, "input.malformed-id");
                return;
            };
            context.runtime.clone().spawn(async move {
                let Some(shared) = folder_of(&context, &project_id) else {
                    return;
                };
                if let Err(error) =
                    sharing::reject_member(context.repositories.as_ref(), &shared, &user_id)
                {
                    return fail(&context, error, "failed to reject a member");
                }
                refresh(&context).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_withdraw_join(move |project_id| {
            let context = context.clone();
            let Ok(project_id) = ProjectId::try_from_str(&project_id) else {
                report_error(&context.weak, "input.malformed-id");
                return;
            };
            context.runtime.clone().spawn(async move {
                set_busy(&context, true);
                let withdrawn = {
                    let _running = context.running.lock().await;
                    server_sharing::withdraw(
                        context.repositories.as_ref(),
                        &server::store(&context),
                        &project_id,
                    )
                    .await
                };
                set_busy(&context, false);
                if let Err(error) = withdrawn {
                    fail_server(&context, error, "failed to withdraw a request");
                }
                reload(&context).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_approve_server_member(move |project_id, user_id, fingerprint, role| {
            let context = context.clone();
            let (Some((project_id, user_id)), Some(role)) =
                (parse_ids(&project_id, &user_id), role_of(&role))
            else {
                report_error(&context.weak, "input.malformed-id");
                return;
            };
            context.runtime.clone().spawn(async move {
                set_busy(&context, true);
                let approved = {
                    let _running = context.running.lock().await;
                    server_sharing::approve_member(
                        context.repositories.as_ref(),
                        &server::store(&context),
                        &project_id,
                        &user_id,
                        &fingerprint,
                        role,
                    )
                    .await
                };
                set_busy(&context, false);
                if let Err(error) = approved {
                    fail_server(&context, error, "failed to approve a member");
                }
                reload(&context).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_reject_server_member(move |project_id, user_id, fingerprint| {
            let context = context.clone();
            let Some((project_id, user_id)) = parse_ids(&project_id, &user_id) else {
                report_error(&context.weak, "input.malformed-id");
                return;
            };
            context.runtime.clone().spawn(async move {
                if let Err(error) = server_sharing::reject_member(
                    context.repositories.as_ref(),
                    &server::store(&context),
                    &project_id,
                    &user_id,
                    &fingerprint,
                )
                .await
                {
                    fail_server(&context, error, "failed to reject a member");
                }
                refresh(&context).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_set_member_role(move |project_id, user_id, role| {
            let context = context.clone();
            let (Some((project_id, user_id)), Some(role)) =
                (parse_ids(&project_id, &user_id), role_of(&role))
            else {
                report_error(&context.weak, "input.malformed-id");
                return;
            };
            context.runtime.clone().spawn(async move {
                if let Err(error) = sharing::set_member_role(
                    context.repositories.as_ref(),
                    &project_id,
                    &user_id,
                    Some(role),
                )
                .await
                {
                    return fail(&context, error, "failed to change a member's role");
                }
                members_changed(context, &project_id).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_remove_member(move |project_id, user_id| {
            let context = context.clone();
            let Some((project_id, user_id)) = parse_ids(&project_id, &user_id) else {
                report_error(&context.weak, "input.malformed-id");
                return;
            };
            context.runtime.clone().spawn(async move {
                if let Err(error) = sharing::set_member_role(
                    context.repositories.as_ref(),
                    &project_id,
                    &user_id,
                    None,
                )
                .await
                {
                    return fail(&context, error, "failed to remove a member");
                }
                members_changed(context, &project_id).await;
            });
        });
    }
}
