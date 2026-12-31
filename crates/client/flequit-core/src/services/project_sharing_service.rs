//! 他の人とのプロジェクトの共有（招待コード、参加の依頼、メンバーの管理）
//!
//! 設計: `docs/ja/develop/design/data/folder-sync.md`「プロジェクトの共有」

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use chrono::Utc;
use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_model::types::project_types::MemberRole;
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_types::errors::service_error::ServiceError;
use uuid::Uuid;

use crate::InfrastructureRepositoriesTrait;
use crate::ports::folder_sync::{FolderSyncReport, FolderSyncRequest, MemberRequest};
use crate::services::account_service::primary_registration;
use crate::services::folder_sync_service::{folder_projects, known_people};

const INVITE_PREFIX: &str = "FLQ1-";
const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// 招待コードの中身
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    pub project_id: ProjectId,
    pub owner_id: UserId,
    /// 所有者の起点（鍵 ID、16 進 64 文字）
    pub owner_root: String,
}

/// 共有フォルダ（プロジェクトごと）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedFolder {
    pub project_id: ProjectId,
    pub folder: PathBuf,
}

/// プロジェクトのメンバー（画面に出す）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberView {
    pub user_id: UserId,
    pub display_name: String,
    pub role: MemberRole,
    pub is_owner: bool,
    pub is_me: bool,
}

/// 共有プロジェクトの概要（画面に出す）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSummary {
    pub name: String,
    pub is_owner: bool,
    /// 退出したか、所有者に外された
    pub has_left: bool,
}

/// 参加の依頼（画面に出す）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRequestView {
    pub user_id: UserId,
    pub display_name: String,
    pub fingerprint: String,
}

fn fnv1a(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811c_9dc5u32, |hash, byte| {
        (hash ^ u32::from(*byte)).wrapping_mul(0x0100_0193)
    })
}

fn base32_encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut buffer = 0u32;
    let mut bits = 0;
    for byte in bytes {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(BASE32[((buffer >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(BASE32[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn base32_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0;
    for ch in text.chars() {
        let ch = ch.to_ascii_uppercase();
        let value = BASE32.iter().position(|c| *c as char == ch)? as u32;
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

pub(crate) fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect()
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `bytes` に検査値を付け、base32 にして `prefix` に続ける
pub(crate) fn seal_code(prefix: &str, bytes: &[u8]) -> String {
    let mut sealed = bytes.to_vec();
    sealed.extend_from_slice(&fnv1a(bytes).to_be_bytes());
    format!("{prefix}{}", base32_encode(&sealed))
}

/// [`seal_code`] の逆。空白と `-` は無視する（書き写しの揺れ）
pub(crate) fn open_code(prefix: &str, code: &str) -> Option<Vec<u8>> {
    let code = code.trim();
    let head = code.get(..prefix.len())?;
    if !head.eq_ignore_ascii_case(prefix) {
        return None;
    }
    let cleaned: String = code[prefix.len()..]
        .chars()
        .filter(|ch| !ch.is_whitespace() && *ch != '-')
        .collect();
    let mut bytes = base32_decode(&cleaned)?;
    let check = bytes.split_off(bytes.len().checked_sub(4)?);
    (fnv1a(&bytes).to_be_bytes()[..] == check).then_some(bytes)
}

/// 招待コードを作る（`FLQ1-` に、プロジェクト ID・所有者・起点・検査値を base32 にしたものを続ける）
pub fn encode_invite(invite: &Invite) -> Option<String> {
    let root = hex_decode(&invite.owner_root)?;
    if root.len() != 32 {
        return None;
    }
    let mut bytes = Vec::with_capacity(64);
    bytes.extend_from_slice(invite.project_id.as_uuid().as_bytes());
    bytes.extend_from_slice(invite.owner_id.as_uuid().as_bytes());
    bytes.extend_from_slice(&root);
    Some(seal_code(INVITE_PREFIX, &bytes))
}

/// 招待コードを読む
pub fn decode_invite(code: &str) -> Option<Invite> {
    let payload = open_code(INVITE_PREFIX, code)?;
    if payload.len() != 64 {
        return None;
    }
    Some(Invite {
        project_id: Uuid::from_slice(&payload[..16]).ok()?.into(),
        owner_id: Uuid::from_slice(&payload[16..32]).ok()?.into(),
        owner_root: hex_encode(&payload[32..64]),
    })
}

/// 起点の指紋（見比べる用。鍵 ID の先頭 20 文字を 4 文字ずつ区切る）
pub fn fingerprint(root: &str) -> String {
    root.chars()
        .take(20)
        .collect::<Vec<_>>()
        .chunks(4)
        .map(|chunk| chunk.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) async fn my_identity<R>(
    repositories: &R,
) -> Result<
    (
        flequit_model::types::id_types::DeviceId,
        UserId,
        String,
        String,
    ),
    ServiceError,
>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (registration, user) = primary_registration(repositories).await?;
    let root = user.signing_root.clone().ok_or_else(|| {
        ServiceError::ValidationError("Set up signing keys before sharing".to_string())
    })?;
    let name = if user.display_name.is_empty() {
        user.handle_id.clone()
    } else {
        user.display_name.clone()
    };
    Ok((registration.device_id, user.id, root, name))
}

pub(crate) async fn owner_of<R>(
    repositories: &R,
    project_id: &ProjectId,
) -> Result<Option<UserId>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    Ok(repositories
        .projects()
        .find_by_id(project_id)
        .await?
        .and_then(|project| project.owner_id))
}

/// プロジェクトを共有フォルダで共有する。戻り値は相手に渡す招待コード
pub async fn share_project<R>(
    repositories: &R,
    project_id: &ProjectId,
    folder: &Path,
) -> Result<String, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (_, me, _, _) = my_identity(repositories).await?;
    if owner_of(repositories, project_id).await? != Some(me) {
        return Err(ServiceError::ValidationError(
            "Only the owner can share this project".to_string(),
        ));
    }
    let shared = SharedFolder {
        project_id: *project_id,
        folder: folder.to_path_buf(),
    };
    sync_shared(repositories, &shared).await?;
    invite_code(repositories, project_id).await
}

/// 共有しているプロジェクトの招待コード（所有者だけ）
pub async fn invite_code<R>(
    repositories: &R,
    project_id: &ProjectId,
) -> Result<String, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (_, me, root, _) = my_identity(repositories).await?;
    if owner_of(repositories, project_id).await? != Some(me) {
        return Err(ServiceError::ValidationError(
            "Only the owner can invite".to_string(),
        ));
    }
    encode_invite(&Invite {
        project_id: *project_id,
        owner_id: me,
        owner_root: root,
    })
    .ok_or_else(|| ServiceError::InternalError("could not make an invite code".to_string()))
}

/// 招待コードと共有フォルダで参加する。戻り値は所有者と見比べる、自分の指紋
pub async fn join_with_invite<R>(
    repositories: &R,
    code: &str,
    folder: &Path,
) -> Result<(ProjectId, String), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let invite = decode_invite(code)
        .ok_or_else(|| ServiceError::ValidationError("The invite code is not valid".to_string()))?;
    let (device_id, me, root, name) = my_identity(repositories).await?;
    if invite.owner_id == me {
        return Err(ServiceError::ValidationError(
            "This is your own project".to_string(),
        ));
    }
    // フォルダの所有者のプロフィールが、招待コードの起点で署名されていること
    let known = repositories
        .users()
        .find_by_id(&invite.owner_id)
        .await?
        .and_then(|user| user.signing_root);
    match known {
        Some(known) if known != invite.owner_root => {
            return Err(ServiceError::ValidationError(
                "The owner's keys do not match the invite code".to_string(),
            ));
        }
        Some(_) => {}
        None => {
            if !repositories
                .adopt_folder_profile(
                    folder,
                    &device_id,
                    &invite.owner_id,
                    Some(&invite.owner_root),
                )
                .await?
            {
                return Err(ServiceError::ValidationError(
                    "The shared folder does not hold the owner of this invite code".to_string(),
                ));
            }
        }
    }
    let shared = SharedFolder {
        project_id: invite.project_id,
        folder: folder.to_path_buf(),
    };
    // 自分のプロフィールを書き出し、届いていればプロジェクトを受け取る
    sync_shared(repositories, &shared).await?;
    repositories.write_member_request(
        folder,
        &MemberRequest {
            project_id: invite.project_id,
            user_id: me,
            display_name: name,
            root: root.clone(),
        },
    )?;
    Ok((invite.project_id, fingerprint(&root)))
}

/// 共有フォルダと同期する（そのプロジェクトと、メンバーのプロフィールだけ）
pub async fn sync_shared<R>(
    repositories: &R,
    shared: &SharedFolder,
) -> Result<FolderSyncReport, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (device_id, me, _, _) = my_identity(repositories).await?;
    let has_project = repositories
        .projects()
        .find_by_id(&shared.project_id)
        .await?
        .is_some();
    // 起点を知っている②。まだ知らないメンバーは、所有者がプロジェクトに書いた起点から取り込む側が知る
    let member_profiles = known_people(repositories, &me).await?;
    let request = FolderSyncRequest {
        folder: shared.folder.clone(),
        device_id,
        user_id: me,
        send_projects: if has_project {
            vec![shared.project_id]
        } else {
            Vec::new()
        },
        skip_projects: HashSet::new(),
        receive_only: Some(HashSet::from([shared.project_id])),
        member_profiles,
        include_preferences: false,
    };
    Ok(repositories.sync_folder(&request).await?)
}

/// 参加の依頼（所有者が見る）
pub async fn member_requests<R>(
    repositories: &R,
    shared: &SharedFolder,
) -> Result<Vec<MemberRequestView>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (_, me, _, _) = my_identity(repositories).await?;
    if owner_of(repositories, &shared.project_id).await? != Some(me) {
        return Ok(Vec::new());
    }
    let members: HashSet<UserId> = repositories
        .project_members(&shared.project_id)
        .await?
        .into_iter()
        .filter(|member| !member.deleted)
        .map(|member| member.user_id)
        .collect();
    Ok(repositories
        .member_requests(&shared.folder, &shared.project_id)?
        .into_iter()
        .filter(|request| request.user_id != me && !members.contains(&request.user_id))
        .map(|request| MemberRequestView {
            user_id: request.user_id,
            display_name: request.display_name,
            fingerprint: fingerprint(&request.root),
        })
        .collect())
}

/// 参加の依頼を承認する（依頼の起点でプロフィールを取り込み、役割を付けてメンバーに足す）
pub async fn approve_member<R>(
    repositories: &R,
    shared: &SharedFolder,
    user_id: &UserId,
    role: MemberRole,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    if role == MemberRole::Owner {
        return Err(ServiceError::ValidationError(
            "Ownership cannot be given here".to_string(),
        ));
    }
    let (device_id, me, _, _) = my_identity(repositories).await?;
    if owner_of(repositories, &shared.project_id).await? != Some(me) {
        return Err(ServiceError::ValidationError(
            "Only the owner can approve members".to_string(),
        ));
    }
    let request = repositories
        .member_requests(&shared.folder, &shared.project_id)?
        .into_iter()
        .find(|request| request.user_id == *user_id)
        .ok_or_else(|| ServiceError::NotFound("No such request".to_string()))?;
    let known = repositories
        .users()
        .find_by_id(user_id)
        .await?
        .and_then(|user| user.signing_root);
    match known {
        Some(known) if known != request.root => {
            return Err(ServiceError::ValidationError(
                "The member's keys changed since the request".to_string(),
            ));
        }
        Some(_) => {}
        None => {
            if !repositories
                .adopt_folder_profile(&shared.folder, &device_id, user_id, Some(&request.root))
                .await?
            {
                return Err(ServiceError::ValidationError(
                    "The shared folder does not hold the member's profile".to_string(),
                ));
            }
        }
    }
    repositories
        .set_project_member(&shared.project_id, user_id, Some(role), &me)
        .await?;
    repositories.remove_member_request(&shared.folder, user_id)?;
    sync_shared(repositories, shared).await?;
    Ok(())
}

/// 参加の依頼を断る
pub fn reject_member<R>(
    repositories: &R,
    shared: &SharedFolder,
    user_id: &UserId,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    Ok(repositories.remove_member_request(&shared.folder, user_id)?)
}

/// プロジェクトのメンバー（所有者を先頭に）
pub async fn members<R>(
    repositories: &R,
    project_id: &ProjectId,
) -> Result<Vec<MemberView>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (_, me) = primary_registration(repositories).await?;
    let owner = owner_of(repositories, project_id).await?;
    let mut ids: Vec<(UserId, MemberRole)> = repositories
        .project_members(project_id)
        .await?
        .into_iter()
        .filter(|member| !member.deleted && Some(member.user_id) != owner)
        .map(|member| (member.user_id, member.role))
        .collect();
    if let Some(owner) = owner {
        ids.insert(0, (owner, MemberRole::Owner));
    }
    let mut views = Vec::with_capacity(ids.len());
    for (user_id, role) in ids {
        let display_name = repositories
            .users()
            .find_by_id(&user_id)
            .await?
            .map(|user| {
                if user.display_name.is_empty() {
                    user.handle_id
                } else {
                    user.display_name
                }
            })
            .unwrap_or_else(|| user_id.to_string());
        views.push(MemberView {
            user_id,
            display_name,
            is_owner: Some(user_id) == owner,
            is_me: user_id == me.id,
            role,
        });
    }
    Ok(views)
}

/// メンバーの役割を変える（`Some`）、外す（`None`）。所有者だけ
pub async fn set_member_role<R>(
    repositories: &R,
    project_id: &ProjectId,
    user_id: &UserId,
    role: Option<MemberRole>,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (_, me, _, _) = my_identity(repositories).await?;
    if owner_of(repositories, project_id).await? != Some(me) || *user_id == me {
        return Err(ServiceError::ValidationError(
            "Only the owner can change other members".to_string(),
        ));
    }
    if role == Some(MemberRole::Owner) {
        return Err(ServiceError::ValidationError(
            "Ownership cannot be given here".to_string(),
        ));
    }
    Ok(repositories
        .set_project_member(project_id, user_id, role, &me)
        .await?)
}

/// 共有プロジェクトから退出する。退出を共有フォルダへ書き出すところまで行う
///
/// 所有者は、先に別のメンバーへ引き継ぐ。手元のプロジェクトは消さない
pub async fn leave_project<R>(repositories: &R, shared: &SharedFolder) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let me = resign(repositories, &shared.project_id).await?;
    repositories.remove_member_request(&shared.folder, &me)?;
    sync_shared(repositories, shared).await?;
    Ok(())
}

/// 退出を手元の文書に書く。相手に届けるのは呼び出し側で行う。戻り値は自分
pub(crate) async fn resign<R>(
    repositories: &R,
    project_id: &ProjectId,
) -> Result<UserId, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (_, me, _, _) = my_identity(repositories).await?;
    if owner_of(repositories, project_id).await? == Some(me) {
        return Err(ServiceError::ValidationError(
            "Hand the project over to another member before leaving".to_string(),
        ));
    }
    repositories
        .set_project_member(project_id, &me, None, &me)
        .await?;
    Ok(me)
}

/// 所有者を別のメンバーへ引き継ぐ。自分は編集者として残る
pub async fn transfer_ownership<R>(
    repositories: &R,
    shared: &SharedFolder,
    new_owner: &UserId,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    // 届いていないメンバーの変更（退出など）を先に取り込む
    sync_shared(repositories, shared).await?;
    hand_over(repositories, &shared.project_id, new_owner).await?;
    sync_shared(repositories, shared).await?;
    Ok(())
}

/// 引き継ぎを手元の文書に書く。前後の同期は呼び出し側で行う
pub(crate) async fn hand_over<R>(
    repositories: &R,
    project_id: &ProjectId,
    new_owner: &UserId,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (_, me, _, _) = my_identity(repositories).await?;
    let mut project = repositories
        .projects()
        .find_by_id(project_id)
        .await?
        .ok_or_else(|| ServiceError::NotFound("Project not found".to_string()))?;
    if project.owner_id != Some(me) || *new_owner == me {
        return Err(ServiceError::ValidationError(
            "Only the owner can hand the project over to another member".to_string(),
        ));
    }
    let is_member = repositories
        .project_members(project_id)
        .await?
        .iter()
        .any(|member| member.user_id == *new_owner && !member.deleted);
    if !is_member || !known_people(repositories, &me).await?.contains(new_owner) {
        return Err(ServiceError::ValidationError(
            "The new owner has to be a member of the project".to_string(),
        ));
    }
    // 所有者でいるうちに自分をメンバーに足す（引き継いだ後は、自分ではメンバーを変えられない）
    repositories
        .set_project_member(project_id, &me, Some(MemberRole::Editor), &me)
        .await?;
    let now = Utc::now();
    project.owner_id = Some(*new_owner);
    project.updated_at = now;
    project.updated_by = me;
    repositories.projects().save(&project, &me, &now).await?;
    Ok(())
}

/// 自分の他の端末で参加し、この端末ではまだ共有フォルダを選んでいないプロジェクトの ID と名前
pub async fn unlinked_projects<R>(
    repositories: &R,
    linked: &[SharedFolder],
) -> Result<Vec<(ProjectId, String)>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (_, me) = primary_registration(repositories).await?;
    let mut unlinked = Vec::new();
    for (id, name) in folder_projects(repositories).await? {
        if linked.iter().any(|shared| shared.project_id == id)
            || owner_of(repositories, &id).await? == Some(me.id)
            || has_left(repositories, &id, &me.id).await?
        {
            continue;
        }
        unlinked.push((id, name));
    }
    Ok(unlinked)
}

/// 自分の他の端末で参加したプロジェクトの共有フォルダを、この端末でも使う
pub async fn link_shared_folder<R>(
    repositories: &R,
    project_id: &ProjectId,
    folder: &Path,
) -> Result<(), ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (device_id, _, _, _) = my_identity(repositories).await?;
    if !repositories.folder_has_project(folder, &device_id, project_id)? {
        return Err(ServiceError::ValidationError(
            "The folder does not hold this project".to_string(),
        ));
    }
    let shared = SharedFolder {
        project_id: *project_id,
        folder: folder.to_path_buf(),
    };
    sync_shared(repositories, &shared).await?;
    Ok(())
}

/// `user` がメンバーだったが、退出したか外された
pub(crate) async fn has_left<R>(
    repositories: &R,
    project_id: &ProjectId,
    user: &UserId,
) -> Result<bool, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    Ok(repositories
        .project_members(project_id)
        .await?
        .iter()
        .any(|member| member.user_id == *user && member.deleted))
}

/// 共有プロジェクトの概要（まだ届いていなければ `None`）
pub async fn project_summary<R>(
    repositories: &R,
    project_id: &ProjectId,
) -> Result<Option<ProjectSummary>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let (_, me) = primary_registration(repositories).await?;
    let Some(project) = repositories.projects().find_by_id(project_id).await? else {
        return Ok(None);
    };
    let is_owner = project.owner_id == Some(me.id);
    Ok(Some(ProjectSummary {
        name: project.name,
        is_owner,
        has_left: !is_owner && has_left(repositories, project_id, &me.id).await?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_invite_code_survives_a_round_trip_and_rejects_typos() {
        let invite = Invite {
            project_id: ProjectId::new(),
            owner_id: UserId::new(),
            owner_root: "ab".repeat(32),
        };
        let code = encode_invite(&invite).unwrap();
        assert!(code.starts_with("FLQ1-"));
        assert_eq!(decode_invite(&code), Some(invite.clone()));
        assert_eq!(
            decode_invite(&format!("  {} ", code.to_lowercase())),
            Some(invite)
        );
        let mut chars: Vec<char> = code.chars().collect();
        let last = chars.len() - 3;
        chars[last] = if chars[last] == 'A' { 'B' } else { 'A' };
        assert_eq!(decode_invite(&chars.into_iter().collect::<String>()), None);
        assert_eq!(decode_invite("FLQ1-AAAA"), None);
    }

    #[test]
    fn a_fingerprint_groups_the_start_of_the_key_id() {
        assert_eq!(
            fingerprint(&"0123456789abcdef".repeat(4)),
            "0123 4567 89ab cdef 0123"
        );
    }
}
