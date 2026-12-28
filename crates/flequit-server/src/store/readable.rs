//! サーバが荷から文書を組み立てるための読み出し（`documents.rs`）
//!
//! だれに見せてよいかは、組み立てた文書を使う側が [`Store::visible_spaces`] で確かめる。

use std::collections::BTreeSet;

use flequit_infrastructure_automerge::signatures::{
    KeyList, KeyRole, SignatureRecord, SignedDocumentId,
};
use flequit_sync::{
    AccessList, ContentMode, DocumentKind, Principal, SpaceId, decode_changes, encode_changes,
};
use sea_orm::sea_query::OnConflict;
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, Set};

use super::content::parse_mode;
use super::entities::{access_list, assembled_document, item, space, space_member};
use super::principals::key_list;
use super::spaces::{current_access, parse_access};
use super::{ItemPage, PageLimit, Store, StoreError, fixed, from_db, to_db};

/// 置き場の、組み立てに関わる所
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SpaceVersion {
    pub space: SpaceId,
    pub doc: SignedDocumentId,
    pub kind: DocumentKind,
    pub mode: ContentMode,
    pub last_seq: u64,
    pub access_seq: u64,
}

/// ある人が読める置き場
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct VisibleSpace {
    pub version: SpaceVersion,
    pub owner: Principal,
    /// 今の一覧が、その人自身の端末鍵で署名されている。ほかの人が勝手に載せたり所有者にしたりしたのではない
    pub is_own: bool,
}

/// 取っておいた、組み立て済みの文書
pub struct AssembledCopy {
    /// この通し番号の荷まで取り込んである
    pub seq: u64,
    /// Automerge の文書
    pub document: Vec<u8>,
    /// 確かめられず、取り込みを待っている変更
    pub held: Vec<Vec<u8>>,
}

impl Store {
    pub async fn space_version(&self, space: SpaceId) -> Result<SpaceVersion, StoreError> {
        let row = space::Entity::find_by_id(space.0)
            .one(&self.db)
            .await?
            .ok_or(StoreError::NotFound)?;
        version(&row)
    }

    /// `actor` が今読める置き場
    pub async fn visible_spaces(&self, actor: &Principal) -> Result<Vec<VisibleSpace>, StoreError> {
        let members = space_member::Entity::find()
            .filter(space_member::Column::UserId.eq(actor.user.0))
            .filter(space_member::Column::Root.eq(actor.root.0.to_vec()))
            .filter(space_member::Column::HasLeft.eq(false))
            .order_by_asc(space_member::Column::SpaceId)
            .all(&self.db)
            .await?;
        let keys = key_list(&self.db, actor).await?;
        let mut spaces = Vec::with_capacity(members.len());
        for member in members {
            let Some(row) = space::Entity::find_by_id(member.space_id)
                .one(&self.db)
                .await?
            else {
                continue;
            };
            let Some(list) = current_access(&self.db, &row).await? else {
                continue;
            };
            let is_own = list.access.owner == *actor
                && keys
                    .key(&list.key)
                    .is_some_and(|key| key.role == KeyRole::Device && list.verify(&key.public_key));
            spaces.push(VisibleSpace {
                version: version(&row)?,
                owner: list.access.owner,
                is_own,
            });
        }
        Ok(spaces)
    }

    /// 封をしていない荷。`items_after` と違い、だれが読むのかは確かめない
    pub async fn readable_items(
        &self,
        space: SpaceId,
        after: u64,
        limit: PageLimit,
    ) -> Result<ItemPage, StoreError> {
        self.read_items(space, ContentMode::Readable, after, limit)
            .await
    }

    /// 通し番号 `last` までの荷の記録
    pub async fn records_until(
        &self,
        space: SpaceId,
        last: u64,
    ) -> Result<Vec<SignatureRecord>, StoreError> {
        item::Entity::find()
            .filter(item::Column::SpaceId.eq(space.0))
            .filter(item::Column::Seq.lte(to_db(last)?))
            .order_by_asc(item::Column::Seq)
            .all(&self.db)
            .await?
            .iter()
            .map(|row| {
                SignatureRecord::from_json_line(&row.record)
                    .map_err(|e| StoreError::Corrupt(e.to_string()))
            })
            .collect()
    }

    /// アクセスの一覧に、今か以前に載っていた人の鍵の一覧。初めの 1 つは今の所有者
    pub async fn key_lists_of(&self, space: SpaceId) -> Result<Vec<KeyList>, StoreError> {
        let lists: Vec<AccessList> = access_list::Entity::find()
            .filter(access_list::Column::SpaceId.eq(space.0))
            .order_by_desc(access_list::Column::Seq)
            .all(&self.db)
            .await?
            .iter()
            .map(|row| parse_access(&row.list))
            .collect::<Result<_, _>>()?;
        let mut people = Vec::new();
        let mut known = BTreeSet::new();
        for list in &lists {
            let members = list.access.members.iter().map(|member| member.principal);
            for person in std::iter::once(list.access.owner).chain(members) {
                if known.insert(person) {
                    people.push(key_list(&self.db, &person).await?);
                }
            }
        }
        Ok(people)
    }

    pub async fn key_list_of(&self, person: &Principal) -> Result<KeyList, StoreError> {
        key_list(&self.db, person).await
    }

    pub async fn assembled_copy(
        &self,
        space: SpaceId,
    ) -> Result<Option<AssembledCopy>, StoreError> {
        let Some(row) = assembled_document::Entity::find_by_id(space.0)
            .one(&self.db)
            .await?
        else {
            return Ok(None);
        };
        let plain = self.key.decrypt(&copy_context(space, row.seq), &row.body)?;
        let mut parts = decode_changes(&plain)
            .map_err(|e| StoreError::Corrupt(e.to_string()))?
            .into_iter()
            .map(<[u8]>::to_vec);
        let document = parts
            .next()
            .ok_or_else(|| StoreError::Corrupt("an assembled document is empty".into()))?;
        Ok(Some(AssembledCopy {
            seq: from_db(row.seq)?,
            document,
            held: parts.collect(),
        }))
    }

    /// 組み立てた文書を取っておく。もっと新しいものがあるか、もう読める方式でなければ何もしない
    pub async fn keep_assembled(
        &self,
        space: SpaceId,
        copy: &AssembledCopy,
    ) -> Result<(), StoreError> {
        use sea_orm::TransactionTrait;

        let seq = to_db(copy.seq)?;
        let parts: Vec<&[u8]> = std::iter::once(copy.document.as_slice())
            .chain(copy.held.iter().map(Vec::as_slice))
            .collect();
        let body = self
            .key
            .encrypt(&copy_context(space, seq), &encode_changes(&parts))?;
        let txn = self.db.begin().await?;
        // 切り替えと同時になっても、封をした置き場に読める写しを残さない
        let row = match super::lock_space(&txn, space).await {
            Err(StoreError::NotFound) => return Ok(()),
            other => other?,
        };
        let is_newer = assembled_document::Entity::find_by_id(space.0)
            .one(&txn)
            .await?
            .is_none_or(|kept| kept.seq < seq);
        if parse_mode(&row.mode)? != ContentMode::Readable || !is_newer {
            return Ok(());
        }
        assembled_document::Entity::insert(assembled_document::ActiveModel {
            space_id: Set(space.0),
            seq: Set(seq),
            body: Set(body),
        })
        .on_conflict(
            OnConflict::column(assembled_document::Column::SpaceId)
                .update_columns([
                    assembled_document::Column::Seq,
                    assembled_document::Column::Body,
                ])
                .to_owned(),
        )
        .exec_without_returning(&txn)
        .await?;
        txn.commit().await?;
        Ok(())
    }
}

/// 組み立て済みの文書を消す
pub(super) async fn forget_assembled(
    db: &impl ConnectionTrait,
    space: SpaceId,
) -> Result<(), StoreError> {
    assembled_document::Entity::delete_by_id(space.0)
        .exec(db)
        .await?;
    Ok(())
}

fn copy_context(space: SpaceId, seq: i64) -> Vec<u8> {
    let mut context = b"flequit/assembled-document/v1\0".to_vec();
    context.extend_from_slice(space.0.as_bytes());
    context.extend_from_slice(&seq.to_be_bytes());
    context
}

fn version(row: &space::Model) -> Result<SpaceVersion, StoreError> {
    Ok(SpaceVersion {
        space: SpaceId(row.id),
        doc: SignedDocumentId(fixed(&row.doc)?),
        kind: DocumentKind::parse(&row.kind)
            .ok_or_else(|| StoreError::Corrupt("unknown document kind".into()))?,
        mode: parse_mode(&row.mode)?,
        last_seq: from_db(row.last_seq)?,
        access_seq: from_db(row.access_seq.unwrap_or_default())?,
    })
}
