//! アカウントの削除

use flequit_model::types::project_types::MemberRole;
use flequit_sync::{DocumentKind, Principal, SpaceId};
use sea_orm::sea_query::Query;
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseTransaction, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, TransactionTrait,
};
use uuid::Uuid;

use super::accounts::linked_principal;
use super::devices::lock_account;
use super::entities::{
    calendar_feed, item, login_account, login_attempt, member_request, one_time_token, principal,
    principal_key, space, space_member, web_key, web_write,
};
use super::members::owner_of;
use super::notices::Topic;
use super::principals::lock_principal;
use super::spaces::readers;
use super::{Store, StoreError, lock_space};
use crate::secret::token_hash;

impl Store {
    /// アカウントの人が所有していて、ほかの人も参加しているプロジェクトの数
    pub async fn shared_projects(&self, account: Uuid) -> Result<usize, StoreError> {
        let row = login_account::Entity::find_by_id(account)
            .one(&self.db)
            .await?
            .ok_or(StoreError::BadCredentials)?;
        let Some(person) = linked_principal(&row)? else {
            return Ok(0);
        };
        let mut count = 0;
        for space in owned_spaces(&self.db, &person).await? {
            count += usize::from(is_shared_project(&self.db, &space).await?);
        }
        Ok(count)
    }

    /// アカウントと、その人が所有する置き場を消し、すべての端末をサインアウトさせる
    ///
    /// ほかの人も参加しているプロジェクトを所有していれば、`with_shared_projects` でない限り `NotAllowed`。
    ///
    /// ほかの人のプロジェクトは変えない。その人が書いた変更は残り、メンバーから外すのは所有者が行う。変更を
    /// 確かめるのに要る鍵の一覧（公開鍵だけ）も、関わりが残っている間は残す。
    pub async fn delete_account(
        &self,
        account: Uuid,
        with_shared_projects: bool,
    ) -> Result<(), StoreError> {
        let txn = self.db.begin().await?;
        let row = lock_account(&txn, account).await?;
        let mut topics = vec![Topic::Account(account)];
        if let Some(person) = linked_principal(&row)? {
            topics.extend(remove_person(&txn, &person, with_shared_projects).await?);
        }
        if let Some(email) = &row.email {
            login_attempt::Entity::delete_by_id(token_hash(email))
                .exec(&txn)
                .await?;
        }
        // 再設定の URL、認可コード、開いているアカウントのページなど。どれも中にアカウントの ID を持つ
        one_time_token::Entity::delete_many()
            .filter(one_time_token::Column::Payload.contains(account.to_string()))
            .exec(&txn)
            .await?;
        // セッションとログイン方法も一緒に消える
        login_account::Entity::delete_by_id(account)
            .exec(&txn)
            .await?;
        self.commit(txn, topics).await
    }
}

/// `person` が所有する置き場。まだ一覧の無い、作りかけのものも含む。ロックする順に並べる
async fn owned_spaces(
    db: &impl ConnectionTrait,
    person: &Principal,
) -> Result<Vec<space::Model>, StoreError> {
    let owned = Query::select()
        .column(space_member::Column::SpaceId)
        .from(space_member::Entity)
        .and_where(space_member::Column::UserId.eq(person.user.0))
        .and_where(space_member::Column::Root.eq(person.root.0.to_vec()))
        .and_where(space_member::Column::Role.eq(MemberRole::Owner.as_str()))
        .take();
    let unfinished = Condition::all()
        .add(space::Column::CreatorUserId.eq(person.user.0))
        .add(space::Column::CreatorRoot.eq(person.root.0.to_vec()))
        .add(space::Column::AccessSeq.is_null());
    Ok(space::Entity::find()
        .filter(
            Condition::any()
                .add(space::Column::Id.in_subquery(owned))
                .add(unfinished),
        )
        .order_by_asc(space::Column::Id)
        .all(db)
        .await?)
}

/// 所有者のほかに、今も参加している人がいるプロジェクトか
async fn is_shared_project(
    db: &impl ConnectionTrait,
    space: &space::Model,
) -> Result<bool, StoreError> {
    if space.kind != DocumentKind::Project.as_str() {
        return Ok(false);
    }
    let others = space_member::Entity::find()
        .filter(space_member::Column::SpaceId.eq(space.id))
        .filter(space_member::Column::Role.ne(MemberRole::Owner.as_str()))
        .filter(space_member::Column::HasLeft.eq(false))
        .count(db)
        .await?;
    Ok(others > 0)
}

/// `person` の置き場と、`person` についてだけ持っているものを消す。知らせる相手を返す
async fn remove_person(
    txn: &DatabaseTransaction,
    person: &Principal,
    with_shared_projects: bool,
) -> Result<Vec<Topic>, StoreError> {
    // 新しい置き場を作るのと、ブラウザからの書き込みを待たせる
    lock_principal(txn, person).await?;
    let mut topics = Vec::new();
    for found in owned_spaces(txn, person).await? {
        let id = SpaceId(found.id);
        // 待つ間に消えたか、ほかの人に引き継がれたものには触れない
        let row = match lock_space(txn, id).await {
            Ok(row) => row,
            Err(StoreError::NotFound) => continue,
            Err(error) => return Err(error),
        };
        if row.access_seq.is_some() && owner_of(txn, id).await? != Some(*person) {
            continue;
        }
        if !with_shared_projects && is_shared_project(txn, &row).await? {
            return Err(StoreError::NotAllowed(
                "the account owns projects that others take part in",
            ));
        }
        topics.extend(readers(txn, id).await?.into_iter().map(Topic::Person));
        space::Entity::delete_by_id(id.0).exec(txn).await?;
    }

    let (user, root) = (person.user.0, person.root.0.to_vec());
    let requests = member_request::Entity::find()
        .filter(member_request::Column::UserId.eq(user))
        .filter(member_request::Column::Root.eq(root.clone()))
        .all(txn)
        .await?;
    for request in requests {
        let owner = owner_of(txn, SpaceId(request.space_id)).await?;
        topics.extend(owner.map(Topic::Person));
    }
    member_request::Entity::delete_many()
        .filter(member_request::Column::UserId.eq(user))
        .filter(member_request::Column::Root.eq(root.clone()))
        .exec(txn)
        .await?;
    calendar_feed::Entity::delete_many()
        .filter(calendar_feed::Column::UserId.eq(user))
        .filter(calendar_feed::Column::Root.eq(root.clone()))
        .exec(txn)
        .await?;
    web_write::Entity::delete_many()
        .filter(web_write::Column::UserId.eq(user))
        .filter(web_write::Column::Root.eq(root.clone()))
        .exec(txn)
        .await?;
    web_key::Entity::delete_by_id((user, root.clone()))
        .exec(txn)
        .await?;
    if !is_needed_by_others(txn, person).await? {
        // 鍵の一覧の項目も一緒に消える
        principal::Entity::delete_by_id((user, root))
            .exec(txn)
            .await?;
    }
    Ok(topics)
}

/// 残っている置き場に、`person` がメンバーとして載っているか、`person` の署名した荷がある
async fn is_needed_by_others(
    txn: &DatabaseTransaction,
    person: &Principal,
) -> Result<bool, StoreError> {
    let is_member = space_member::Entity::find()
        .filter(space_member::Column::UserId.eq(person.user.0))
        .filter(space_member::Column::Root.eq(person.root.0.to_vec()))
        .one(txn)
        .await?
        .is_some();
    if is_member {
        return Ok(true);
    }
    let keys = Query::select()
        .column(principal_key::Column::KeyId)
        .from(principal_key::Entity)
        .and_where(principal_key::Column::UserId.eq(person.user.0))
        .and_where(principal_key::Column::Root.eq(person.root.0.to_vec()))
        .take();
    let signed = item::Entity::find()
        .filter(item::Column::KeyId.in_subquery(keys))
        .one(txn)
        .await?;
    Ok(signed.is_some())
}
