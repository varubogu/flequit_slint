//! 同期サーバでのプロジェクトの共有（招待コード、参加の依頼、メンバーの管理、退出、引き継ぎ）
//!
//! メンバーの正は文書にあり、書き換えは共有フォルダと同じ処理で行う。どの操作も、書き換えた後の同期が
//! 途中で失敗したら、次の同期が続きを行う。
//!
//! 設計: `docs/ja/develop/design/data/server-sync.md`「プロジェクトの共有」

use std::collections::HashSet;

use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_model::types::project_types::MemberRole;
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_types::errors::service_error::ServiceError;
use uuid::Uuid;

use crate::InfrastructureRepositoriesTrait;
use crate::ports::folder_sync::MemberRequest;
use crate::ports::server_sharing::ServerInvite;
use crate::ports::server_sync::{ServerIdentity, ServerSyncError};
use crate::ports::signing::SecretStore;
use crate::services::project_sharing_service::{
    self as sharing, MemberRequestView, fingerprint, hex_decode, hex_encode, open_code, seal_code,
};
use crate::services::server_sync_service::{linked_server, require_server, sync_now};

const INVITE_PREFIX: &str = "FLQS1-";

/// 招待コードの、URL より前の部分の長さ
const FIXED_LENGTH: usize = 80;

/// サーバで共有しているか、共有できるプロジェクト（画面に出す）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSharedProject {
    pub project_id: ProjectId,
    /// まだ届いていなければ `None`
    pub name: Option<String>,
    pub is_owner: bool,
    /// 参加を頼んで、承認を待っている
    pub is_waiting: bool,
    /// 退出したか、所有者に外された
    pub has_left: bool,
    /// 最後の同期の時点でサーバにあった
    pub is_on_server: bool,
    /// 所有者が相手に渡す招待コード
    pub invite_code: Option<String>,
}

/// 招待コードを作る（置き場・プロジェクト・所有者・起点・サーバの URL）
pub fn encode_invite(invite: &ServerInvite) -> Option<String> {
    let root = hex_decode(&invite.owner_root).filter(|root| root.len() == 32)?;
    let mut bytes = Vec::with_capacity(FIXED_LENGTH + invite.url.len());
    bytes.extend_from_slice(invite.space_id.as_bytes());
    bytes.extend_from_slice(invite.project_id.as_uuid().as_bytes());
    bytes.extend_from_slice(invite.owner_id.as_uuid().as_bytes());
    bytes.extend_from_slice(&root);
    bytes.extend_from_slice(invite.url.as_bytes());
    Some(seal_code(INVITE_PREFIX, &bytes))
}

/// 招待コードを読む
pub fn decode_invite(code: &str) -> Option<ServerInvite> {
    let bytes = open_code(INVITE_PREFIX, code)?;
    let (fixed, url) = bytes.split_at_checked(FIXED_LENGTH)?;
    let id = |from: usize| Uuid::from_slice(&fixed[from..from + 16]).ok();
    Some(ServerInvite {
        space_id: id(0)?,
        project_id: id(16)?.into(),
        owner_id: id(32)?.into(),
        owner_root: hex_encode(&fixed[48..]),
        url: String::from_utf8(url.to_vec())
            .ok()
            .filter(|url| !url.is_empty())?,
    })
}

fn invalid(message: &str) -> ServerSyncError {
    ServiceError::ValidationError(message.to_string()).into()
}

/// 変更に続けて同期する。「手動」にしたプロジェクトも、利用者の操作なのですぐに送る
async fn sync<R, S>(repositories: &R, store: &S) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    sync_now(repositories, store, &HashSet::new(), true).await?;
    Ok(())
}

async fn require_owned<R>(
    repositories: &R,
    project_id: &ProjectId,
) -> Result<ServerIdentity, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (identity, _) = require_server(repositories).await?;
    if sharing::owner_of(repositories, project_id).await? != Some(identity.user_id) {
        return Err(invalid("Only the owner can manage the members"));
    }
    Ok(identity)
}

/// サーバに載っているか、参加を頼んだプロジェクト
pub async fn shared_projects<R>(repositories: &R) -> Result<Vec<ServerSharedProject>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let Some((identity, _)) = linked_server(repositories).await? else {
        return Ok(Vec::new());
    };
    let on_server = repositories.server_projects(&identity.connection)?;
    let asked = repositories.asked_projects(&identity.user_id).await?;
    let mut ids: Vec<ProjectId> = on_server.iter().copied().collect();
    ids.extend(asked.iter().map(|asked| asked.project_id));
    ids.sort();
    ids.dedup();
    let mut projects = Vec::with_capacity(ids.len());
    for project_id in ids {
        let summary = sharing::project_summary(repositories, &project_id).await?;
        let is_waiting = asked
            .iter()
            .any(|asked| asked.project_id == project_id && asked.is_waiting);
        let is_owner = summary.as_ref().is_some_and(|summary| summary.is_owner);
        let invite_code = match repositories.server_space(&identity.connection, &project_id)? {
            Some(space_id) if is_owner => encode_invite(&ServerInvite {
                url: identity.connection.url.clone(),
                space_id,
                project_id,
                owner_id: identity.user_id,
                owner_root: identity.root.clone(),
            }),
            _ => None,
        };
        projects.push(ServerSharedProject {
            project_id,
            is_owner,
            is_waiting,
            // 招き直してもらうのを待つ間は、前に退出したことを出さない
            has_left: !is_waiting && summary.as_ref().is_some_and(|summary| summary.has_left),
            is_on_server: on_server.contains(&project_id),
            invite_code,
            name: summary.map(|summary| summary.name),
        });
    }
    projects.sort_by(|a, b| (!a.is_owner, &a.name).cmp(&(!b.is_owner, &b.name)));
    Ok(projects)
}

/// サーバの招待コードか（共有フォルダの招待コードと見分ける）
pub fn is_server_invite(code: &str) -> bool {
    decode_invite(code).is_some()
}

/// 招待コードで参加を頼む。戻り値は、所有者と見比べる自分の指紋
pub async fn join_with_invite<R, S>(
    repositories: &R,
    store: &S,
    code: &str,
) -> Result<(ProjectId, String), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let invite = decode_invite(code).ok_or(ServerSyncError::InviteUnusable)?;
    let identity = match linked_server(repositories).await? {
        Some((identity, _)) if identity.connection.url == invite.url => identity,
        _ => return Err(ServerSyncError::OtherServer(invite.url)),
    };
    if invite.owner_id == identity.user_id {
        return Err(invalid("This is your own project"));
    }
    let known = repositories
        .users()
        .find_by_id(&invite.owner_id)
        .await
        .map_err(ServiceError::from)?
        .and_then(|user| user.signing_root);
    if known.is_some_and(|known| known != invite.owner_root) {
        return Err(ServerSyncError::InviteUnusable);
    }
    let (_, _, root, name) = sharing::my_identity(repositories).await?;
    repositories
        .ask_to_join(&identity, &invite, &name, store)
        .await?;
    // 所有者が指紋と一緒に見る、自分のプロフィールを見せる
    sync(repositories, store).await?;
    Ok((invite.project_id, fingerprint(&root)))
}

/// 参加の依頼を取り下げる
pub async fn withdraw<R, S>(
    repositories: &R,
    store: &S,
    project_id: &ProjectId,
) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let (identity, _) = require_server(repositories).await?;
    repositories
        .withdraw_join(&identity, project_id, store)
        .await?;
    sync(repositories, store).await
}

/// 自分が所有するプロジェクトへの、参加の依頼
pub async fn member_requests<R, S>(
    repositories: &R,
    store: &S,
) -> Result<Vec<(ProjectId, MemberRequestView)>, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let Some((identity, _)) = linked_server(repositories).await? else {
        return Ok(Vec::new());
    };
    Ok(repositories
        .server_member_requests(&identity, store)
        .await?
        .into_iter()
        .map(|request| {
            let view = MemberRequestView {
                user_id: request.user_id,
                display_name: request.display_name,
                fingerprint: fingerprint(&request.root),
            };
            (request.project_id, view)
        })
        .collect())
}

/// 利用者が見比べた指紋の依頼。見せた後でサーバがすり替えても、指紋が変わるので見つからない
async fn find_request<R, S>(
    repositories: &R,
    store: &S,
    identity: &ServerIdentity,
    project_id: &ProjectId,
    user_id: &UserId,
    shown: &str,
) -> Result<MemberRequest, ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    repositories
        .server_member_requests(identity, store)
        .await?
        .into_iter()
        .find(|request| {
            request.project_id == *project_id
                && request.user_id == *user_id
                && fingerprint(&request.root) == shown
        })
        .ok_or_else(|| ServiceError::NotFound("No such request".to_string()).into())
}

/// 参加の依頼を承認する。`shown` は利用者が見比べた指紋
pub async fn approve_member<R, S>(
    repositories: &R,
    store: &S,
    project_id: &ProjectId,
    user_id: &UserId,
    shown: &str,
    role: MemberRole,
) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    // 招き直すときは、前の退出を先に取り込んでアクセスの一覧から外しておく
    sync(repositories, store).await?;
    let identity = require_owned(repositories, project_id).await?;
    let request = find_request(repositories, store, &identity, project_id, user_id, shown).await?;
    let known = repositories
        .users()
        .find_by_id(user_id)
        .await
        .map_err(ServiceError::from)?
        .and_then(|user| user.signing_root);
    match known {
        Some(known) if known != request.root => {
            return Err(invalid("The member's keys changed since they were shared"));
        }
        Some(_) => {}
        None => {
            if !repositories
                .adopt_member_profile(&identity, &request, store)
                .await?
            {
                return Err(ServerSyncError::NotThere("the member's profile".into()));
            }
        }
    }
    sharing::set_member_role(repositories, project_id, user_id, Some(role)).await?;
    // 依頼は、アクセスの一覧に載ったときにサーバが片付ける
    sync(repositories, store).await
}

/// 参加の依頼を断る
pub async fn reject_member<R, S>(
    repositories: &R,
    store: &S,
    project_id: &ProjectId,
    user_id: &UserId,
    shown: &str,
) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    let identity = require_owned(repositories, project_id).await?;
    let request = find_request(repositories, store, &identity, project_id, user_id, shown).await?;
    repositories
        .remove_server_member_request(&identity, &request, store)
        .await
}

/// 退出する。手元のプロジェクトは消さない。所有者は、先に別のメンバーへ引き継ぐ
pub async fn leave_project<R, S>(
    repositories: &R,
    store: &S,
    project_id: &ProjectId,
) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    require_server(repositories).await?;
    sharing::resign(repositories, project_id).await?;
    sync(repositories, store).await
}

/// 所有者を別のメンバーへ引き継ぐ。自分は編集者として残る
pub async fn transfer_ownership<R, S>(
    repositories: &R,
    store: &S,
    project_id: &ProjectId,
    new_owner: &UserId,
) -> Result<(), ServerSyncError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
    S: SecretStore,
{
    require_owned(repositories, project_id).await?;
    // 届いていないメンバーの変更（退出など）を先に取り込む
    sync(repositories, store).await?;
    sharing::hand_over(repositories, project_id, new_owner).await?;
    sync(repositories, store).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_invite_code_survives_a_round_trip_and_rejects_typos() {
        let invite = ServerInvite {
            url: "https://sync.example/flequit/".into(),
            space_id: Uuid::new_v4(),
            project_id: ProjectId::new(),
            owner_id: UserId::new(),
            owner_root: "ab".repeat(32),
        };
        let code = encode_invite(&invite).unwrap();
        assert_eq!(decode_invite(&code), Some(invite.clone()));
        assert_eq!(
            decode_invite(&format!(" {}\n", code.to_lowercase())),
            Some(invite)
        );
        assert!(sharing::decode_invite(&code).is_none(), "not a folder's");
        let last = code.len() - 3;
        let other = if &code[last..=last] == "A" { "B" } else { "A" };
        let mut typo = code.clone();
        typo.replace_range(last..=last, other);
        assert_eq!(decode_invite(&typo), None);
        assert_eq!(decode_invite(&code[..60]), None);
        assert_eq!(decode_invite("FLQS1-"), None);
    }
}
