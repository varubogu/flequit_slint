//! Settings > Data sync: projects shared with other people through a shared
//! folder each, invite codes, join requests and members.
//!
//! Design: `docs/ja/develop/design/data/folder-sync.md` ("プロジェクトの共有")

use std::collections::HashSet;
use std::path::PathBuf;

use flequit_core::InfrastructureRepositoriesTrait;
use flequit_core::facades::project_sharing_facades::{self as sharing, SharedFolder};
use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_model::types::project_types::MemberRole;
use slint::{ModelRc, SharedString, VecModel};

use super::{Context, fail, post};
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
    let repositories = context.repositories.as_ref();
    let shared = shared_folders(context);
    let shared_ids: HashSet<ProjectId> = shared.iter().map(|s| s.project_id).collect();
    let mut items = Vec::with_capacity(shared.len());
    for folder in &shared {
        let summary = sharing::project_summary(repositories, &folder.project_id)
            .await
            .ok()
            .flatten();
        let received = summary.is_some();
        let (name, is_owner, has_left) = summary
            .map(|summary| (summary.name, summary.is_owner, summary.has_left))
            .unwrap_or_default();
        let invite_code = if is_owner {
            sharing::invite_code(repositories, &folder.project_id)
                .await
                .unwrap_or_default()
        } else {
            String::new()
        };
        let members: Vec<MemberItem> = if received {
            sharing::members(repositories, &folder.project_id)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|member| MemberItem {
                    user_id: member.user_id.to_string().into(),
                    display_name: member.display_name.into(),
                    role: member.role.as_str().into(),
                    is_me: member.is_me,
                })
                .collect()
        } else {
            Vec::new()
        };
        let requests: Vec<MemberRequestItem> = sharing::member_requests(repositories, folder)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|request| MemberRequestItem {
                user_id: request.user_id.to_string().into(),
                display_name: request.display_name.into(),
                fingerprint: request.fingerprint.into(),
            })
            .collect();
        items.push(SharedRow {
            project_id: folder.project_id.to_string(),
            name,
            folder: folder.folder.to_string_lossy().into_owned(),
            is_owner,
            invite_code,
            received,
            has_left,
            members,
            requests,
        });
    }
    let unlinked: Vec<SyncProjectItem> = sharing::unlinked_projects(repositories, &shared)
        .await
        .unwrap_or_default()
        .into_iter()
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
                is_owner: row.is_owner,
                invite_code: row.invite_code.into(),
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
    is_owner: bool,
    invite_code: String,
    received: bool,
    has_left: bool,
    members: Vec<MemberItem>,
    requests: Vec<MemberRequestItem>,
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
                post(&context.weak, move |settings| {
                    settings.set_join_fingerprint(fingerprint.into());
                });
                super::sync(context, true).await;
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
                let Some(shared) = folder_of(&context, &project_id) else {
                    return;
                };
                set_busy(&context, true);
                let left = {
                    let _running = context.running.lock().await;
                    sharing::leave_project(context.repositories.as_ref(), &shared).await
                };
                set_busy(&context, false);
                match left {
                    // Forgotten only once the others can read that this user left.
                    Ok(()) => context
                        .memory
                        .set_shared_project_folder(project_id.to_string(), None),
                    Err(error) => fail(&context, error, "failed to leave a project"),
                }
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
                let Some(shared) = folder_of(&context, &project_id) else {
                    return;
                };
                set_busy(&context, true);
                let transferred = {
                    let _running = context.running.lock().await;
                    sharing::transfer_ownership(context.repositories.as_ref(), &shared, &user_id)
                        .await
                };
                set_busy(&context, false);
                if let Err(error) = transferred {
                    fail(&context, error, "failed to hand a project over");
                }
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
                refresh(&context).await;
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
                refresh(&context).await;
            });
        });
    }
}
