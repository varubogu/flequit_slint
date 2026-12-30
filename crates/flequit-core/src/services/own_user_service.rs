//! プロジェクトごとの「自分」: この端末の①に登録した②のうち、どれとしてそのプロジェクトを書くか
//!
//! 設計: `docs/ja/develop/design/data/authentication.md`「プロジェクトとの関係」

use std::collections::HashMap;

use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_model::types::project_types::MemberRole;
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_types::errors::service_error::ServiceError;

use crate::InfrastructureRepositoriesTrait;
use crate::ports::folder_sync::ProjectMember;
use crate::services::initialization_service;

/// この端末の①に登録した②と、プロジェクトごとの「自分」
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnUsers {
    default: UserId,
    /// 登録した②。既定のものから順に並ぶ
    registered: Vec<UserId>,
    /// 既定の②以外が「自分」になるプロジェクトだけ
    exceptions: HashMap<ProjectId, UserId>,
}

impl OwnUsers {
    /// すべてのプロジェクトを 1 つの②として書く
    pub fn single(user: UserId) -> Self {
        Self {
            default: user,
            registered: vec![user],
            exceptions: HashMap::new(),
        }
    }

    /// 既定の②。新しいプロジェクトはこの②のものになる
    pub fn default_user(&self) -> UserId {
        self.default
    }

    /// 登録した②。既定のものから順に並ぶ
    pub fn registered(&self) -> &[UserId] {
        &self.registered
    }

    /// `project` での「自分」を `user` にする
    pub fn assign(&mut self, project: ProjectId, user: UserId) {
        self.exceptions.insert(project, user);
    }

    /// `project` での「自分」
    pub fn in_project(&self, project: &ProjectId) -> UserId {
        self.exceptions
            .get(project)
            .copied()
            .unwrap_or(self.default)
    }
}

/// 登録した②（既定のものから順）のうち、プロジェクトに参加しているもの
///
/// 2 つ以上が参加していれば、タスクを書ける役割のものを先に選び、同じなら登録の順で選ぶ。
/// 既定の②を先にするのは、変更に付く署名が既定の②の鍵のものだから。退出した②は選ばない。
fn participant(
    registered: &[UserId],
    owner: Option<UserId>,
    members: &[ProjectMember],
) -> Option<UserId> {
    let role_of = |user: &UserId| {
        if owner == Some(*user) {
            return Some(MemberRole::Owner);
        }
        members
            .iter()
            .find(|member| member.user_id == *user && !member.deleted)
            .map(|member| member.role)
    };
    registered
        .iter()
        .find(|user| role_of(user).is_some_and(MemberRole::can_edit_tasks))
        .or_else(|| registered.iter().find(|user| role_of(user).is_some()))
        .copied()
}

/// 登録した②と、プロジェクトごとの「自分」を調べる。登録が無ければ `None`
///
/// どの②も参加していないプロジェクトでは、既定の②を「自分」とする。
pub async fn load_own_users<R>(repositories: &R) -> Result<Option<OwnUsers>, ServiceError>
where
    R: InfrastructureRepositoriesTrait + Send + Sync,
{
    let Some(account) = initialization_service::load_current_account(repositories).await? else {
        return Ok(None);
    };
    let registered: Vec<UserId> = account
        .users_in_order()
        .into_iter()
        .map(|registration| registration.user_id)
        .collect();
    let Some(default) = registered.first().copied() else {
        return Ok(None);
    };
    let mut own = OwnUsers {
        registered,
        ..OwnUsers::single(default)
    };
    if own.registered.len() == 1 {
        return Ok(Some(own));
    }

    for project in repositories.projects().find_all().await? {
        if project.deleted || project.owner_id == Some(default) {
            continue;
        }
        let members = match repositories.project_members(&project.id).await {
            Ok(members) => members,
            Err(error) => {
                // 所有者だけでも決められる。1 つ読めないだけで、ほかのプロジェクトの書き込みを止めない
                tracing::warn!(project = %project.id, %error, "could not read the members of a project");
                Vec::new()
            }
        };
        if let Some(user) = participant(&own.registered, project.owner_id, &members)
            && user != default
        {
            own.assign(project.id, user);
        }
    }
    Ok(Some(own))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(user_id: UserId, role: MemberRole) -> ProjectMember {
        ProjectMember {
            user_id,
            role,
            deleted: false,
        }
    }

    #[test]
    fn the_registered_owner_or_member_is_me() {
        let (default, second, stranger) = (UserId::new(), UserId::new(), UserId::new());
        let registered = [default, second];

        assert_eq!(participant(&registered, Some(second), &[]), Some(second));
        let members = [member(second, MemberRole::Viewer)];
        assert_eq!(
            participant(&registered, Some(stranger), &members),
            Some(second)
        );
        assert_eq!(participant(&registered, Some(stranger), &[]), None);
        assert_eq!(participant(&registered, None, &[]), None);
    }

    #[test]
    fn the_default_user_comes_first_unless_only_another_may_write() {
        let (default, second) = (UserId::new(), UserId::new());
        let registered = [default, second];

        let editor = [member(default, MemberRole::Editor)];
        assert_eq!(
            participant(&registered, Some(second), &editor),
            Some(default)
        );
        let viewer = [member(default, MemberRole::Viewer)];
        assert_eq!(
            participant(&registered, Some(second), &viewer),
            Some(second)
        );
    }

    #[test]
    fn a_user_who_left_is_not_me() {
        let (default, second, stranger) = (UserId::new(), UserId::new(), UserId::new());
        let left = ProjectMember {
            deleted: true,
            ..member(default, MemberRole::Editor)
        };
        let members = [left, member(second, MemberRole::Editor)];
        assert_eq!(
            participant(&[default, second], Some(stranger), &members),
            Some(second)
        );
    }

    #[test]
    fn projects_without_an_exception_use_the_default_user() {
        let (default, second) = (UserId::new(), UserId::new());
        let project = ProjectId::new();
        let mut own = OwnUsers::single(default);
        own.assign(project, second);

        assert_eq!(own.in_project(&project), second);
        assert_eq!(own.in_project(&ProjectId::new()), default);
        assert_eq!(own.default_user(), default);
    }
}
