//! [`ServerSharingPort`] の実装と、参加を頼んだ置き場の記録

use std::collections::{HashMap, HashSet};

use async_trait::async_trait;
use chrono::Utc;
use flequit_core::ports::folder_sync::MemberRequest;
use flequit_core::ports::server_sharing::{AskedProject, ServerInvite, ServerSharingPort};
use flequit_core::ports::server_sync::{ServerConnection, ServerIdentity, ServerSyncError};
use flequit_core::ports::signing::SecretStore;
use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_infrastructure_automerge::infrastructure::server_spaces::{
    JoinStage, ServerSpace, read_server_spaces, write_server_spaces,
};
use flequit_infrastructure_automerge::infrastructure::task_projects::member::read_members;
use flequit_infrastructure_automerge::signatures::KeyId;
use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_sync::api::AskToJoin;
use flequit_sync::{AccessList, Principal, SpaceId};
use flequit_types::errors::repository_error::RepositoryError;
use serde_json::Value;
use uuid::Uuid;

use super::run::Run;
use super::state::ServerState;
use super::{invalid, is_owned, principal, signed_id};
use crate::folder_sync::evaluate_key_list;
use crate::infrastructure_repositories::InfrastructureRepositories;

impl InfrastructureRepositories {
    pub(super) async fn asked_spaces(
        &self,
        me: &UserId,
    ) -> Result<Vec<ServerSpace>, RepositoryError> {
        let preferences = self.document(&DocumentType::Preferences(*me)).await?;
        read_server_spaces(&preferences).await
    }

    async fn write_asked_spaces(
        &self,
        me: &UserId,
        entries: &[ServerSpace],
    ) -> Result<(), RepositoryError> {
        if entries.is_empty() {
            return Ok(());
        }
        let preferences = self.document(&DocumentType::Preferences(*me)).await?;
        let signing = self.signing_state();
        let before = signing.and_then(|signing| signing.before_apply(&preferences));
        write_server_spaces(&preferences, entries).await?;
        if let Some(signing) = signing {
            signing.after_apply(&preferences, before);
        }
        Ok(())
    }

    pub(super) async fn set_join_stage(
        &self,
        me: &UserId,
        space: &Uuid,
        stage: JoinStage,
    ) -> Result<(), RepositoryError> {
        let changed: Vec<ServerSpace> = self
            .asked_spaces(me)
            .await?
            .into_iter()
            .filter(|entry| entry.space_id == *space && entry.stage != stage)
            .map(|entry| ServerSpace {
                stage,
                updated_at: Utc::now(),
                ..entry
            })
            .collect();
        self.write_asked_spaces(me, &changed).await
    }

    /// 参加を頼んだ置き場が読めるようになったか、外されたかを記録する
    pub(super) async fn note_joined<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        on_server: &HashSet<Uuid>,
    ) -> Result<(), RepositoryError> {
        let me = run.identity.user_id;
        for entry in self.asked_spaces(&me).await? {
            let is_there = on_server.contains(&entry.space_id);
            let stage = match entry.stage {
                JoinStage::Waiting if is_there => JoinStage::Joined,
                JoinStage::Joined if !is_there => {
                    let document = self
                        .document(&DocumentType::Project(entry.project_id))
                        .await?;
                    let is_out = read_members(&document)
                        .await?
                        .iter()
                        .any(|member| member.user_id == me && member.deleted);
                    // 所有者がサーバから消しただけなら、メンバーのまま
                    if !is_out {
                        continue;
                    }
                    JoinStage::Left
                }
                _ => continue,
            };
            self.set_join_stage(&me, &entry.space_id, stage).await?;
        }
        Ok(())
    }

    /// 共有フォルダで受け取っていて、後から所有者がサーバへ載せたプロジェクトの置き場も、参加したものとして
    /// 記録する。サーバの予定表の配信が、断りなく載せられた置き場と見分けるのに使う
    pub(super) async fn note_shared(
        &self,
        me: &UserId,
        shared: &[(Uuid, ProjectId, Principal)],
    ) -> Result<(), RepositoryError> {
        let known: HashSet<Uuid> = self
            .asked_spaces(me)
            .await?
            .iter()
            .map(|entry| entry.space_id)
            .collect();
        let new: Vec<ServerSpace> = shared
            .iter()
            .filter(|(space, _, _)| !known.contains(space))
            .map(|(space, project_id, owner)| ServerSpace {
                space_id: *space,
                project_id: *project_id,
                owner_id: owner.user,
                owner_root: owner.root.to_hex(),
                stage: JoinStage::Joined,
                updated_at: Utc::now(),
                updated_by: *me,
            })
            .collect();
        self.write_asked_spaces(me, &new).await
    }

    /// 所有しているプロジェクトの置き場。サーバに載っていなければ `None`
    async fn owned_space<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        project_id: &ProjectId,
        store: &S,
    ) -> Result<Option<SpaceId>, ServerSyncError> {
        let Some(known) = self.server_space(&identity.connection, project_id)? else {
            return Ok(None);
        };
        let status = self.space_status(&identity.connection, store).await?;
        Ok(status
            .spaces
            .iter()
            .find(|space| space.space_id.0 == known && is_owned(space))
            .map(|space| space.space_id))
    }
}

fn requester(request: &MemberRequest) -> Result<Principal, RepositoryError> {
    Ok(Principal {
        user: request.user_id,
        root: KeyId::from_hex(&request.root).map_err(|e| invalid(e.to_string()))?,
    })
}

#[async_trait]
impl ServerSharingPort for InfrastructureRepositories {
    async fn ask_to_join<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        invite: &ServerInvite,
        display_name: &str,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        let connection = &identity.connection;
        let me = principal(identity)?;
        let space = SpaceId(invite.space_id);
        let owner = Principal {
            user: invite.owner_id,
            root: KeyId::from_hex(&invite.owner_root)
                .map_err(|_| ServerSyncError::InviteUnusable)?,
        };
        let asked = self
            .server_sessions
            .call(connection, store, |client, token| {
                let request = AskToJoin {
                    display_name: display_name.to_string(),
                };
                async move { client.ask_to_join(&token, space, request).await }
            })
            .await;
        match asked {
            Err(ServerSyncError::NotThere(_)) => return Err(ServerSyncError::InviteUnusable),
            other => other?,
        }
        // 鍵が見えるのは、招待コードの所有者が本当にこの置き場を所有しているときだけ
        let keys = self
            .server_sessions
            .call(connection, store, |client, token| async move {
                client.keys_of(&token, &owner).await
            })
            .await;
        let is_right = match keys {
            Ok(keys) => {
                let entries: Vec<String> = keys.keys.iter().map(Value::to_string).collect();
                evaluate_key_list(owner.user, &invite.owner_root, &entries)
                    .is_some_and(|list| list.key(&owner.root).is_some())
            }
            Err(ServerSyncError::NotThere(_)) => false,
            Err(error) => return Err(error),
        };
        if !is_right {
            self.server_sessions
                .call(connection, store, |client, token| async move {
                    client.remove_member_request(&token, space, &me).await
                })
                .await?;
            return Err(ServerSyncError::InviteUnusable);
        }

        let preferences = self.document(&DocumentType::Preferences(me.user)).await?;
        let roots = HashMap::from([(owner.user, invite.owner_root.clone())]);
        self.publish_roots(&preferences, [owner.user], &roots, &me.user)
            .await?;
        let entry = ServerSpace {
            space_id: invite.space_id,
            project_id: invite.project_id,
            owner_id: invite.owner_id,
            owner_root: invite.owner_root.clone(),
            stage: JoinStage::Waiting,
            updated_at: Utc::now(),
            updated_by: me.user,
        };
        Ok(self.write_asked_spaces(&me.user, &[entry]).await?)
    }

    async fn withdraw_join<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        project_id: &ProjectId,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        let me = principal(identity)?;
        for entry in self.asked_spaces(&me.user).await? {
            if entry.project_id != *project_id || entry.stage != JoinStage::Waiting {
                continue;
            }
            let space = SpaceId(entry.space_id);
            let removed = self
                .server_sessions
                .call(&identity.connection, store, |client, token| async move {
                    client.remove_member_request(&token, space, &me).await
                })
                .await;
            match removed {
                // 断られていた
                Ok(()) | Err(ServerSyncError::NotThere(_)) => {}
                Err(error) => return Err(error),
            }
            self.set_join_stage(&me.user, &entry.space_id, JoinStage::Left)
                .await?;
        }
        Ok(())
    }

    async fn asked_projects(&self, user: &UserId) -> Result<Vec<AskedProject>, RepositoryError> {
        Ok(self
            .asked_spaces(user)
            .await?
            .into_iter()
            .filter(|entry| entry.stage != JoinStage::Left)
            .map(|entry| AskedProject {
                project_id: entry.project_id,
                is_waiting: entry.stage == JoinStage::Waiting,
            })
            .collect())
    }

    fn server_space(
        &self,
        connection: &ServerConnection,
        project_id: &ProjectId,
    ) -> Result<Option<Uuid>, RepositoryError> {
        let Some(dir) = self.automerge_dir() else {
            return Ok(None);
        };
        let document = DocumentType::Project(*project_id).filename();
        Ok(ServerState::load(dir, &connection.device_id)?
            .spaces
            .iter()
            .find(|(_, space)| space.document == document)
            .map(|(id, _)| *id))
    }

    async fn server_member_requests<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        store: &S,
    ) -> Result<Vec<MemberRequest>, ServerSyncError> {
        let connection = &identity.connection;
        let state = ServerState::load(&self.server_dir()?, &connection.device_id)?;
        let status = self.space_status(connection, store).await?;
        let mut found = Vec::new();
        for space in &status.spaces {
            let project = state
                .spaces
                .get(&space.space_id.0)
                .and_then(|known| known.doc_type()?.project_id());
            let Some(project_id) = project.filter(|_| space.member_requests > 0) else {
                continue;
            };
            let id = space.space_id;
            let requests = self
                .server_sessions
                .call(connection, store, |client, token| async move {
                    client.member_requests(&token, id).await
                })
                .await?;
            found.extend(requests.requests.into_iter().filter_map(|request| {
                KeyId::from_hex(&request.root).ok()?;
                Some(MemberRequest {
                    project_id,
                    user_id: UserId::try_from_str(&request.user_id).ok()?,
                    display_name: request.display_name,
                    root: request.root,
                })
            }));
        }
        Ok(found)
    }

    async fn remove_server_member_request<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        request: &MemberRequest,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        let person = requester(request)?;
        let Some(space) = self
            .owned_space(identity, &request.project_id, store)
            .await?
        else {
            return Ok(());
        };
        self.server_sessions
            .call(&identity.connection, store, |client, token| async move {
                client.remove_member_request(&token, space, &person).await
            })
            .await
    }

    async fn adopt_member_profile<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        request: &MemberRequest,
        store: &S,
    ) -> Result<bool, ServerSyncError> {
        let person = requester(request)?;
        let doc = signed_id(&DocumentType::Profile(person.user)).to_hex();
        let status = self.space_status(&identity.connection, store).await?;
        for space in status.spaces.iter().filter(|space| space.doc == doc) {
            let id = space.space_id;
            let seq = space.access_seq;
            let lists = self
                .server_sessions
                .call(&identity.connection, store, |client, token| async move {
                    client.access_lists(&token, id, seq).await
                })
                .await?;
            let is_theirs = lists.lists.iter().any(|list| {
                AccessList::from_json(&list.to_string())
                    .is_ok_and(|list| list.access.owner == person)
            });
            if is_theirs
                && self
                    .adopt_profile_from(identity, space, &person.user, &request.root, store)
                    .await?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// テスト用: サーバへつながらない
#[cfg(test)]
mod mock {
    use super::*;
    use crate::infrastructure_repositories::mock::MockInfrastructureRepositories;
    use crate::infrastructure_repositories::server_sync::mock::offline;

    #[async_trait]
    impl ServerSharingPort for MockInfrastructureRepositories {
        async fn ask_to_join<S: SecretStore>(
            &self,
            _: &ServerIdentity,
            _: &ServerInvite,
            _: &str,
            _: &S,
        ) -> Result<(), ServerSyncError> {
            offline()
        }

        async fn withdraw_join<S: SecretStore>(
            &self,
            _: &ServerIdentity,
            _: &ProjectId,
            _: &S,
        ) -> Result<(), ServerSyncError> {
            offline()
        }

        async fn asked_projects(&self, _: &UserId) -> Result<Vec<AskedProject>, RepositoryError> {
            Ok(Vec::new())
        }

        fn server_space(
            &self,
            _: &ServerConnection,
            _: &ProjectId,
        ) -> Result<Option<Uuid>, RepositoryError> {
            Ok(None)
        }

        async fn server_member_requests<S: SecretStore>(
            &self,
            _: &ServerIdentity,
            _: &S,
        ) -> Result<Vec<MemberRequest>, ServerSyncError> {
            offline()
        }

        async fn remove_server_member_request<S: SecretStore>(
            &self,
            _: &ServerIdentity,
            _: &MemberRequest,
            _: &S,
        ) -> Result<(), ServerSyncError> {
            offline()
        }

        async fn adopt_member_profile<S: SecretStore>(
            &self,
            _: &ServerIdentity,
            _: &MemberRequest,
            _: &S,
        ) -> Result<bool, ServerSyncError> {
            offline()
        }
    }
}
