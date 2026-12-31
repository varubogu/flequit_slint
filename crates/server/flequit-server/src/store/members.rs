//! 共有しているプロジェクトへの参加の依頼と、関わりのある人どうしに見せるもの

use flequit_infrastructure_automerge::signatures::{KeyEntry, KeyId};
use flequit_model::types::id_types::UserId;
use flequit_model::types::project_types::MemberRole;
use flequit_sync::{Principal, SpaceId};
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder, Set,
    TransactionTrait,
};

use super::entities::{member_request, space_member};
use super::notices::Topic;
use super::spaces::{member_principal, role_in};
use super::{Store, StoreError, fixed, lock_space, now_ms};

/// 名乗る名前の上限（文字数）
const NAME_LIMIT: usize = 200;

/// 参加を頼んでいる人。名前は名乗っているだけで、確かなのは指紋の起点
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct MemberRequest {
    pub principal: Principal,
    pub display_name: String,
    /// UNIX 時刻（ミリ秒）
    pub created_at: i64,
}

impl Store {
    /// 置き場への参加を頼む。もう一度頼むと名前だけが変わる。すでに読める人には何もしない
    ///
    /// 置き場の ID は推測できないので、ID を知っていることを招かれたしるしとする。読めるようになるのは、
    /// 所有者がアクセスの一覧に載せてから。
    pub async fn request_membership(
        &self,
        actor: &Principal,
        space: SpaceId,
        display_name: &str,
    ) -> Result<(), StoreError> {
        let txn = self.db.begin().await?;
        let owner = add_request(&txn, space, actor, display_name).await?;
        self.commit(txn, owner.map(Topic::Person)).await?;
        Ok(())
    }

    /// 参加の依頼。古い順。所有者でない人には自分の分だけを見せる
    pub async fn member_requests(
        &self,
        actor: &Principal,
        space: SpaceId,
    ) -> Result<Vec<MemberRequest>, StoreError> {
        let is_owner = role_in(&self.db, space, actor).await? == Some(MemberRole::Owner);
        let mut requests = member_request::Entity::find()
            .filter(member_request::Column::SpaceId.eq(space.0))
            .order_by_asc(member_request::Column::CreatedAt)
            .order_by_asc(member_request::Column::UserId)
            .all(&self.db)
            .await?
            .into_iter()
            .map(|row| {
                Ok(MemberRequest {
                    principal: Principal {
                        user: UserId(row.user_id),
                        root: KeyId(fixed(&row.root)?),
                    },
                    display_name: row.display_name,
                    created_at: row.created_at,
                })
            })
            .collect::<Result<Vec<_>, StoreError>>()?;
        if !is_owner {
            requests.retain(|request| request.principal == *actor);
        }
        Ok(requests)
    }

    /// 参加の依頼を断るか、自分の依頼を取り下げる
    pub async fn remove_member_request(
        &self,
        actor: &Principal,
        space: SpaceId,
        requester: &Principal,
    ) -> Result<(), StoreError> {
        let txn = self.db.begin().await?;
        lock_space(&txn, space).await?;
        if actor != requester && role_in(&txn, space, actor).await? != Some(MemberRole::Owner) {
            return Err(StoreError::NotFound);
        }
        let removed = delete_request(&txn, space, requester).await?;
        if removed == 0 {
            return Err(StoreError::NotFound);
        }
        let owner = owner_of(&txn, space).await?;
        let concerned = owner.into_iter().chain([*requester]);
        self.commit(txn, concerned.map(Topic::Person)).await?;
        Ok(())
    }

    /// ほかの人の鍵の一覧。同じ置き場を読んでいる人か、参加を頼んでいる側と頼まれている所有者にだけ見せる
    pub async fn key_entries_seen_by(
        &self,
        actor: &Principal,
        person: &Principal,
    ) -> Result<Vec<KeyEntry>, StoreError> {
        if actor != person
            && !shares_a_space(&self.db, actor, person).await?
            && !has_asked(&self.db, actor, person).await?
            && !has_asked(&self.db, person, actor).await?
        {
            return Err(StoreError::NotFound);
        }
        let entries = self.key_entries(person).await?;
        if entries.is_empty() {
            return Err(StoreError::NotFound);
        }
        Ok(entries)
    }
}

/// 参加の依頼を書き、知らせる相手（所有者）を返す。すでに読める人なら何もしない
pub(super) async fn add_request(
    txn: &DatabaseTransaction,
    space: SpaceId,
    requester: &Principal,
    display_name: &str,
) -> Result<Option<Principal>, StoreError> {
    if display_name.chars().count() > NAME_LIMIT {
        return Err(StoreError::Invalid("the name is too long".into()));
    }
    let row = lock_space(txn, space).await?;
    if row.access_seq.is_none() {
        return Err(StoreError::NotFound);
    }
    if role_in(txn, space, requester).await?.is_some() {
        return Ok(None);
    }
    member_request::Entity::insert(member_request::ActiveModel {
        space_id: Set(space.0),
        user_id: Set(requester.user.0),
        root: Set(requester.root.0.to_vec()),
        display_name: Set(display_name.into()),
        created_at: Set(now_ms()),
    })
    .on_conflict(
        OnConflict::columns([
            member_request::Column::SpaceId,
            member_request::Column::UserId,
            member_request::Column::Root,
        ])
        .update_column(member_request::Column::DisplayName)
        .to_owned(),
    )
    .exec_without_returning(txn)
    .await?;
    owner_of(txn, space).await
}

pub(super) async fn owner_of(
    db: &impl ConnectionTrait,
    space: SpaceId,
) -> Result<Option<Principal>, StoreError> {
    space_member::Entity::find()
        .filter(space_member::Column::SpaceId.eq(space.0))
        .filter(space_member::Column::Role.eq(MemberRole::Owner.as_str()))
        .one(db)
        .await?
        .map(|row| member_principal(&row))
        .transpose()
}

/// `requester` の依頼を消し、消した数を返す
pub(super) async fn delete_request(
    db: &impl ConnectionTrait,
    space: SpaceId,
    requester: &Principal,
) -> Result<u64, StoreError> {
    let key = (space.0, requester.user.0, requester.root.0.to_vec());
    let removed = member_request::Entity::delete_by_id(key).exec(db).await?;
    Ok(removed.rows_affected)
}

/// `actor` が今読める置き場のどれかに、`person` が載っているか（退出した人も含む）
async fn shares_a_space(
    db: &impl ConnectionTrait,
    actor: &Principal,
    person: &Principal,
) -> Result<bool, StoreError> {
    let theirs = space_member::Entity::find()
        .filter(space_member::Column::UserId.eq(person.user.0))
        .filter(space_member::Column::Root.eq(person.root.0.to_vec()))
        .all(db)
        .await?;
    for row in theirs {
        if role_in(db, SpaceId(row.space_id), actor).await?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `requester` が、`owner` の所有する置き場への参加を頼んでいるか
async fn has_asked(
    db: &impl ConnectionTrait,
    requester: &Principal,
    owner: &Principal,
) -> Result<bool, StoreError> {
    let requests = member_request::Entity::find()
        .filter(member_request::Column::UserId.eq(requester.user.0))
        .filter(member_request::Column::Root.eq(requester.root.0.to_vec()))
        .all(db)
        .await?;
    for row in requests {
        if role_in(db, SpaceId(row.space_id), owner).await? == Some(MemberRole::Owner) {
            return Ok(true);
        }
    }
    Ok(false)
}
