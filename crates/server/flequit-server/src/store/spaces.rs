//! 置き場と、アクセスの一覧

use std::collections::{BTreeMap, HashMap};

use flequit_infrastructure_automerge::signatures::{KeyId, KeyRole, SignedDocumentId};
use flequit_model::types::id_types::UserId;
use flequit_model::types::project_types::MemberRole;
use flequit_sync::api::ChangeNeed;
use flequit_sync::{AccessList, ContentMode, DocumentKind, Principal, SpaceId};
use sea_orm::{
    ColumnTrait, ConnectionTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
    QuerySelect, Set, TransactionTrait,
};
use uuid::Uuid;

use super::conversion::{change_need, forget_exposed_key};
use super::entities::{access_list, item, member_request, space, space_member};
use super::members::delete_request;
use super::notices::Topic;
use super::principals::{key_list, lock_principal};
use super::space_keys::{NewKeys, are_keys_due, replace_keys};
use super::usage::charge_to;
use super::{Store, StoreError, fixed, from_db, lock_space, now_ms, to_db};

/// 読める置き場 1 つの様子。端末はこれを見て、受け取る荷と送る荷を決める
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SpaceStatus {
    pub space: SpaceId,
    pub doc: SignedDocumentId,
    pub kind: DocumentKind,
    pub mode: ContentMode,
    /// 尋ねた人の役割
    pub role: MemberRole,
    /// 最後の荷の通し番号。荷が無ければ 0
    pub last_seq: u64,
    /// 最後のアクセスの一覧の連番
    pub access_seq: u64,
    /// 鍵ごとの、最後の記録の連番
    pub record_seqs: BTreeMap<KeyId, u64>,
    /// 参加の依頼の数。所有者でなければ 0
    pub member_requests: u64,
    /// 鍵を配り直す必要がある。`sealed` の置き場だけ
    pub are_keys_due: bool,
    /// 方式の変更のために、この人の端末にしてほしいこと
    pub change: Option<ChangeNeed>,
}

impl Store {
    /// `creator` の文書の置き場を作る。最初のアクセスの一覧が届くまで、だれも読めない
    ///
    /// 途中で失敗した端末がやり直せるよう、まだ一覧の無い同じ文書の置き場か、今も自分が所有する
    /// ものがあれば、それを返す。ほかの人が同じ文書の ID で先に作っていても妨げにならない。
    pub async fn create_space(
        &self,
        creator: &Principal,
        doc: SignedDocumentId,
        kind: DocumentKind,
        mode: ContentMode,
    ) -> Result<SpaceId, StoreError> {
        let txn = self.db.begin().await?;
        if !lock_principal(&txn, creator).await? {
            return Err(StoreError::NotAllowed(
                "a key list comes before the first space",
            ));
        }
        let id = find_or_create(&txn, creator, doc, kind, mode).await?;
        txn.commit().await?;
        Ok(id)
    }

    /// 新しいアクセスの一覧を受け取る。直前の一覧での所有者の、失効していない端末鍵の署名が要る
    ///
    /// 同じ一覧をもう一度送っても成功する。退出した人を載せたままの一覧は拒む。所有者が退出に気付かずに
    /// 作った一覧で、読めるように戻ってしまうため（もう一度招くときは、1 度外してから足す）。
    ///
    /// `sealed` の置き場で鍵の世代が変わるときは、`keys` に新しい鍵の包みが要る。
    pub async fn put_access(
        &self,
        actor: &Principal,
        list: &AccessList,
        keys: Option<&NewKeys>,
    ) -> Result<(), StoreError> {
        let txn = self.db.begin().await?;
        let row = lock_space(&txn, list.access.space).await?;
        let current = current_access(&txn, &row).await?;
        let owner = match &current {
            Some(current) => current.access.owner,
            None => Principal {
                user: UserId(row.creator_user_id),
                root: KeyId(fixed(&row.creator_root)?),
            },
        };
        if *actor != owner {
            return Err(match role_in(&txn, list.access.space, actor).await? {
                Some(_) => StoreError::NotAllowed("only the owner changes who has access"),
                None => StoreError::NotFound,
            });
        }
        if current.as_ref() == Some(list) {
            return Ok(());
        }
        if !list.follows(current.as_ref()) {
            return Err(StoreError::StaleAccess);
        }
        if list.access.doc.0 != fixed(&row.doc)? {
            return Err(StoreError::Invalid(
                "the access list is for another document".into(),
            ));
        }
        if current.is_none() && list.access.owner != owner {
            return Err(StoreError::Invalid(
                "the first access list names another owner".into(),
            ));
        }
        if list.access.content.as_str() != row.mode {
            return Err(StoreError::Invalid(
                "the access list has another content mode than the space".into(),
            ));
        }
        let has_new_key = changes_key(current.as_ref(), list, keys)?;
        check_writers(&txn, &owner, list).await?;

        write_access(&txn, list, actor).await?;
        if has_new_key && let Some(keys) = keys {
            replace_keys(&txn, list.access.space, &list.access.owner, keys).await?;
            forget_exposed_key(&txn, list.access.space).await?;
        }
        // 外された人にも、外れたことが分かるように 1 度だけ知らせる
        let mut topics = vec![Topic::Space(list.access.space)];
        if let Some(current) = &current {
            topics.extend(
                people_of(current)
                    .filter(|person| people_of(list).all(|other| other != *person))
                    .map(Topic::Person),
            );
        }
        self.commit(txn, topics).await?;
        Ok(())
    }

    /// 連番 `from` からのアクセスの一覧。古い順
    pub async fn access_lists(
        &self,
        actor: &Principal,
        space: SpaceId,
        from: u64,
    ) -> Result<Vec<AccessList>, StoreError> {
        role_in(&self.db, space, actor)
            .await?
            .ok_or(StoreError::NotFound)?;
        access_list::Entity::find()
            .filter(access_list::Column::SpaceId.eq(space.0))
            .filter(access_list::Column::Seq.gte(to_db(from)?))
            .order_by_asc(access_list::Column::Seq)
            .all(&self.db)
            .await?
            .iter()
            .map(|row| parse_access(&row.list))
            .collect()
    }

    /// `actor` が読める置き場すべての様子
    pub async fn status(&self, actor: &Principal) -> Result<Vec<SpaceStatus>, StoreError> {
        let members = space_member::Entity::find()
            .filter(space_member::Column::UserId.eq(actor.user.0))
            .filter(space_member::Column::Root.eq(actor.root.0.to_vec()))
            .filter(space_member::Column::HasLeft.eq(false))
            .order_by_asc(space_member::Column::SpaceId)
            .all(&self.db)
            .await?;
        let mut result = Vec::with_capacity(members.len());
        let mut receive_keys = HashMap::new();
        let target = self.content().await?.target;
        for member in members {
            let id = member.space_id;
            // 数える間に消された置き場は飛ばす
            let Some(row) = space::Entity::find_by_id(id).one(&self.db).await? else {
                continue;
            };
            let record_seqs = item::Entity::find()
                .select_only()
                .column(item::Column::KeyId)
                .column_as(item::Column::RecordSeq.max(), "last")
                .filter(item::Column::SpaceId.eq(id))
                .group_by(item::Column::KeyId)
                .into_tuple::<(Vec<u8>, i64)>()
                .all(&self.db)
                .await?
                .into_iter()
                .map(|(key, seq)| Ok((KeyId(fixed(&key)?), from_db(seq)?)))
                .collect::<Result<_, StoreError>>()?;
            let role = MemberRole::parse(&member.role)
                .ok_or_else(|| StoreError::Corrupt("unknown role".into()))?;
            let member_requests = match role {
                MemberRole::Owner => {
                    member_request::Entity::find()
                        .filter(member_request::Column::SpaceId.eq(id))
                        .count(&self.db)
                        .await?
                }
                _ => 0,
            };
            result.push(SpaceStatus {
                space: SpaceId(id),
                doc: SignedDocumentId(fixed(&row.doc)?),
                kind: DocumentKind::parse(&row.kind)
                    .ok_or_else(|| StoreError::Corrupt("unknown document kind".into()))?,
                mode: ContentMode::parse(&row.mode)
                    .ok_or_else(|| StoreError::Corrupt("unknown content mode".into()))?,
                role,
                last_seq: from_db(row.last_seq)?,
                access_seq: from_db(row.access_seq.unwrap_or_default())?,
                record_seqs,
                member_requests,
                are_keys_due: are_keys_due(&self.db, &row, role, actor, &mut receive_keys).await?,
                change: change_need(&self.db, &row, target, role, &mut receive_keys).await?,
            });
        }
        Ok(result)
    }

    /// 置き場を中身ごと消す。所有者だけができる
    pub async fn delete_space(&self, actor: &Principal, space: SpaceId) -> Result<(), StoreError> {
        let txn = self.db.begin().await?;
        lock_space(&txn, space).await?;
        match role_in(&txn, space, actor).await? {
            Some(MemberRole::Owner) => {}
            Some(_) => return Err(StoreError::NotAllowed("only the owner deletes a space")),
            None => return Err(StoreError::NotFound),
        }
        let readers = readers(&txn, space).await?;
        space::Entity::delete_by_id(space.0).exec(&txn).await?;
        self.commit(txn, readers.into_iter().map(Topic::Person))
            .await?;
        Ok(())
    }

    /// 置き場を今読める人
    pub async fn readers(&self, space: SpaceId) -> Result<Vec<Principal>, StoreError> {
        readers(&self.db, space).await
    }
}

/// [`Store::create_space`] の本体。`creator` を押さえてから呼ぶ
pub(super) async fn find_or_create(
    txn: &impl ConnectionTrait,
    creator: &Principal,
    doc: SignedDocumentId,
    kind: DocumentKind,
    mode: ContentMode,
) -> Result<SpaceId, StoreError> {
    let made = space::Entity::find()
        .filter(space::Column::CreatorUserId.eq(creator.user.0))
        .filter(space::Column::CreatorRoot.eq(creator.root.0.to_vec()))
        .filter(space::Column::Doc.eq(doc.0.to_vec()))
        .order_by_asc(space::Column::CreatedAt)
        .order_by_asc(space::Column::Id)
        .all(txn)
        .await?;
    for row in made {
        let id = SpaceId(row.id);
        if (row.access_seq.is_none() && row.mode == mode.as_str())
            || role_in(txn, id, creator).await? == Some(MemberRole::Owner)
        {
            return Ok(id);
        }
    }
    let id = SpaceId(Uuid::new_v4());
    space::Entity::insert(space::ActiveModel {
        id: Set(id.0),
        doc: Set(doc.0.to_vec()),
        kind: Set(kind.as_str().into()),
        mode: Set(mode.as_str().into()),
        creator_user_id: Set(creator.user.0),
        creator_root: Set(creator.root.0.to_vec()),
        last_seq: Set(0),
        access_seq: Set(None),
        created_at: Set(now_ms()),
        payer_user_id: Set(Some(creator.user.0)),
        payer_root: Set(Some(creator.root.0.to_vec())),
        stored_bytes: Set(0),
    })
    .exec_without_returning(txn)
    .await?;
    Ok(id)
}

/// 一覧が、所有者の失効していない端末鍵で署名されていて、退出した人を載せていないか
pub(super) async fn check_writers(
    txn: &impl ConnectionTrait,
    owner: &Principal,
    list: &AccessList,
) -> Result<(), StoreError> {
    let is_signed = key_list(txn, owner)
        .await?
        .key(&list.key)
        .is_some_and(|key| {
            key.role == KeyRole::Device && key.cutoff.is_none() && list.verify(&key.public_key)
        });
    if !is_signed {
        return Err(StoreError::Invalid(
            "the access list is not signed by a device of the owner".into(),
        ));
    }
    let left = space_member::Entity::find()
        .filter(space_member::Column::SpaceId.eq(list.access.space.0))
        .filter(space_member::Column::HasLeft.eq(true))
        .all(txn)
        .await?;
    for member in &left {
        if list.role_of(&member_principal(member)?).is_some() {
            return Err(StoreError::StaleAccess);
        }
    }
    Ok(())
}

/// 確かめ終えた一覧を、今のものにする。`signer` は一覧に署名した人
pub(super) async fn write_access(
    txn: &impl ConnectionTrait,
    list: &AccessList,
    signer: &Principal,
) -> Result<(), StoreError> {
    let space = list.access.space;
    let seq = to_db(list.seq)?;
    access_list::Entity::insert(access_list::ActiveModel {
        space_id: Set(space.0),
        seq: Set(seq),
        list: Set(list.to_json()),
    })
    .exec_without_returning(txn)
    .await?;
    space_member::Entity::delete_many()
        .filter(space_member::Column::SpaceId.eq(space.0))
        .exec(txn)
        .await?;
    let owner = (list.access.owner, MemberRole::Owner);
    let members = list.access.members.iter().map(|m| (m.principal, m.role));
    for (principal, role) in std::iter::once(owner).chain(members) {
        space_member::Entity::insert(space_member::ActiveModel {
            space_id: Set(space.0),
            user_id: Set(principal.user.0),
            root: Set(principal.root.0.to_vec()),
            role: Set(role.as_str().into()),
            has_left: Set(false),
        })
        .exec_without_returning(txn)
        .await?;
        // 載せた人の依頼は済んだ
        delete_request(txn, space, &principal).await?;
    }
    space::Entity::update_many()
        .col_expr(space::Column::AccessSeq, seq.into())
        .filter(space::Column::Id.eq(space.0))
        .exec(txn)
        .await?;
    if *signer == list.access.owner {
        charge_to(txn, space, signer).await?;
    }
    Ok(())
}

pub(super) async fn readers(
    db: &impl ConnectionTrait,
    space: SpaceId,
) -> Result<Vec<Principal>, StoreError> {
    space_member::Entity::find()
        .filter(space_member::Column::SpaceId.eq(space.0))
        .filter(space_member::Column::HasLeft.eq(false))
        .all(db)
        .await?
        .iter()
        .map(member_principal)
        .collect()
}

/// 一覧に載っている人。所有者を含む
pub(super) fn people_of(list: &AccessList) -> impl Iterator<Item = Principal> + '_ {
    let members = list.access.members.iter().map(|member| member.principal);
    std::iter::once(list.access.owner).chain(members)
}

/// `actor` の今の役割。載っていないか、退出していれば `None`
pub(super) async fn role_in(
    db: &impl ConnectionTrait,
    space: SpaceId,
    actor: &Principal,
) -> Result<Option<MemberRole>, StoreError> {
    let row = space_member::Entity::find_by_id((space.0, actor.user.0, actor.root.0.to_vec()))
        .one(db)
        .await?;
    match row {
        Some(row) if !row.has_left => MemberRole::parse(&row.role)
            .map(Some)
            .ok_or_else(|| StoreError::Corrupt("unknown role".into())),
        _ => Ok(None),
    }
}

pub(super) async fn current_access(
    db: &impl ConnectionTrait,
    row: &space::Model,
) -> Result<Option<AccessList>, StoreError> {
    let Some(seq) = row.access_seq else {
        return Ok(None);
    };
    let list = access_list::Entity::find_by_id((row.id, seq))
        .one(db)
        .await?
        .ok_or_else(|| StoreError::Corrupt("the current access list is missing".into()))?;
    parse_access(&list.list).map(Some)
}

/// `list` が新しい世代の鍵を示すか。示すなら、1 つ後の世代で、鍵が一緒に届いていなければならない
fn changes_key(
    current: Option<&AccessList>,
    list: &AccessList,
    keys: Option<&NewKeys>,
) -> Result<bool, StoreError> {
    let before = current.and_then(|list| list.access.key_epoch);
    let after = list.access.key_epoch;
    if before == after {
        return Ok(false);
    }
    let invalid = |what: &str| Err(StoreError::Invalid(what.into()));
    let Some(after) = after else {
        return invalid("a sealed space keeps its key");
    };
    if after.epoch != before.map_or(1, |key| key.epoch.saturating_add(1)) {
        return invalid("a new key takes the next epoch");
    }
    let sealed = keys.map(|keys| keys.previous.as_ref().map(|key| key.epoch));
    if sealed != Some(before.map(|key| key.epoch)) {
        return invalid("a new key comes with its wraps and the previous key");
    }
    Ok(true)
}

pub(super) fn parse_access(json: &str) -> Result<AccessList, StoreError> {
    AccessList::from_json(json).map_err(|e| StoreError::Corrupt(e.to_string()))
}

pub(super) fn member_principal(row: &space_member::Model) -> Result<Principal, StoreError> {
    Ok(Principal {
        user: UserId(row.user_id),
        root: KeyId(fixed(&row.root)?),
    })
}
