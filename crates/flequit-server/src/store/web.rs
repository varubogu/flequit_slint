//! ブラウザからの書き込みと、そのためにサーバへ委ねられた鍵
//!
//! 設計: `docs/ja/develop/design/data/web-app.md`「書く」「サーバに委ねる鍵」

use std::collections::{BTreeMap, HashSet};

use automerge::Change;
use flequit_infrastructure_automerge::signatures::{
    ChangeHash, KeyList, KeyRole, PublicKey, SecretKey, SignedDocumentId,
};
use flequit_model::types::id_types::UserId;
use flequit_model::types::project_types::MemberRole;
use flequit_sync::{
    AccessList, AccessListDraft, AccessMember, ContentMode, DocumentKind, Principal, SpaceId,
};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseTransaction, EntityTrait, QueryFilter, Set,
    TransactionTrait,
};
use uuid::Uuid;

use super::entities::{principal, session, space, space_member, web_key, web_write};
use super::items::{RejectReason, Signed, note_left};
use super::members::{add_request, delete_request, owner_of};
use super::notices::Topic;
use super::principals::{key_list, lock_principal};
use super::spaces::{current_access, find_or_create, member_principal, people_of, write_access};
use super::{StorageKey, Store, StoreError, fixed, lock_space, now_ms};

/// 済んだ書き込みを覚えておく時間（ミリ秒）。これより後に送り直されることは無いとみなす
const WRITES_KEPT: i64 = 30 * 24 * 60 * 60 * 1000;

/// 利用者に代わって変更に署名する鍵の、公開してよい所
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct WebKey {
    pub public_key: PublicKey,
    pub is_approved: bool,
    /// 有効な端末鍵もある。無ければ、アプリを使っていない
    pub has_devices: bool,
}

/// ブラウザからの 1 つの操作で、文書 1 つに起きること
#[derive(Clone, Debug)]
pub struct WebChange {
    pub place: WebPlace,
    /// 何も変わらなければ `None`
    pub change: Option<Change>,
    /// 変わったメンバー。所有者だけが変えられる
    pub members: Vec<Membership>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WebPlace {
    Space(SpaceId),
    /// 新しいプロジェクト。置き場もここで作る
    NewProject(SignedDocumentId),
}

/// メンバー 1 人に起きること
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Membership {
    /// メンバーに加えるか、役割を変える
    Given {
        person: Principal,
        role: MemberRole,
        /// ブラウザが見ていた版でもメンバーだったか
        was_member: bool,
    },
    Taken(UserId),
}

/// 1 度に書くもの
#[derive(Clone, Default, Debug)]
pub struct WebBatch {
    pub changes: Vec<WebChange>,
    /// 自分の参加に起きること
    pub joining: Option<(SpaceId, Joining)>,
    /// 自分のプロフィールを、ほかに見せる人
    pub shown_to: Vec<Principal>,
    /// 自分のプロフィールを見せるのをやめる人
    pub hidden_from: Vec<UserId>,
    /// 自分が所有するプロジェクトの、引き受ける履歴の先頭
    pub adopted: Vec<(SpaceId, Vec<ChangeHash>)>,
}

impl WebBatch {
    fn is_empty(&self) -> bool {
        self.changes.iter().all(|web| web.change.is_none())
            && self.joining.is_none()
            && self.adopted.is_empty()
            && show_profile(self).is_empty()
    }

    /// 人を外すか、自分が抜ける操作。上限に達していてもできる
    fn makes_way(&self) -> bool {
        let leaves = matches!(self.joining, Some((_, Joining::Leave | Joining::Withdraw)));
        let mut members = self.changes.iter().flat_map(|web| &web.members);
        leaves || members.any(|member| matches!(member, Membership::Taken(_)))
    }
}

/// ほかの人のプロジェクトへの、自分の参加に起きること
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Joining {
    /// この名前で参加を頼む
    Ask(String),
    /// 頼んだのを取り下げる。もう断られていてもよい
    Withdraw,
    /// 退出する。同じ置き場に、退出の変更も書く
    Leave,
}

/// 置き場 1 つにすること
#[derive(Default)]
struct Step<'a> {
    change: Option<&'a Change>,
    adopted: Option<&'a [ChangeHash]>,
    joining: Option<&'a Joining>,
    members: Vec<Membership>,
}

impl Store {
    /// `actor` の鍵。無いか、失効していれば新しく作る。使えるのは、`actor` が鍵の一覧で認めてから
    pub async fn web_key(&self, actor: &Principal) -> Result<WebKey, StoreError> {
        self.readable_only().await?;
        let txn = self.db.begin().await?;
        if !lock_principal(&txn, actor).await? {
            return Err(StoreError::NotFound);
        }
        let list = key_list(&txn, actor).await?;
        let kept = self
            .web_secret(&txn, actor)
            .await?
            .filter(|secret| !is_revoked(&list, secret));
        let secret = match kept {
            Some(secret) => secret,
            None => {
                let made = SecretKey::generate();
                web_key::Entity::delete_by_id((actor.user.0, actor.root.0.to_vec()))
                    .exec(&txn)
                    .await?;
                insert_web_key(&txn, &self.key, actor, &made).await?;
                made
            }
        };
        txn.commit().await?;
        Ok(WebKey {
            public_key: secret.public_key(),
            is_approved: is_delegated(&list, &secret),
            has_devices: has_devices(&list),
        })
    }

    /// 前に済ませた書き込み `id` の、文書ごとに書いた変更（[`Self::write_from_web`] の結果）
    pub async fn written_from_web(
        &self,
        actor: &Principal,
        id: Uuid,
        digest: &[u8; 32],
    ) -> Result<Option<Vec<Option<String>>>, StoreError> {
        done_before(&self.db, actor, id, digest).await
    }

    /// `batch` の変更に委ねられた鍵で署名し、荷として足す。1 つでも預かれなければ、何も足さない
    ///
    /// 新しいプロジェクトの置き場と、メンバーが変わったプロジェクトのアクセスの一覧も、同じ鍵で署名して書く。
    /// 足したメンバーには `profile`（`actor` のプロフィールの文書）も見せる。見せないと、相手の端末は `actor` の
    /// 変更を確かめられない。
    ///
    /// 結果は、変更ごとのハッシュ（16 進）。何も変わらない文書は `None`。同じ `id` をもう一度渡すと、書かずに
    /// 前の結果を返す。`digest` は要求のハッシュで、違う要求に同じ `id` を使っていないかを見る。
    pub async fn write_from_web(
        &self,
        actor: &Principal,
        profile: SignedDocumentId,
        id: Uuid,
        digest: &[u8; 32],
        batch: &WebBatch,
    ) -> Result<Vec<Option<String>>, StoreError> {
        let written: Vec<Option<String>> = batch
            .changes
            .iter()
            .map(|web| Some(hex::encode(web.change.as_ref()?.hash().0)))
            .collect();
        if batch.is_empty() {
            return Ok(written);
        }
        let txn = self.db.begin().await?;
        // 鍵の失効とも並ばないよう、置き場より先に押さえる
        if !lock_principal(&txn, actor).await? {
            return Err(StoreError::NotFound);
        }
        if let Some(before) = done_before(&txn, actor, id, digest).await? {
            return Ok(before);
        }
        let list = key_list(&txn, actor).await?;
        let secret = self
            .web_secret(&txn, actor)
            .await?
            .filter(|secret| is_delegated(&list, secret))
            .ok_or(StoreError::NotDelegated)?;
        let mut topics = Vec::new();
        // どの要求も同じ順にロックし、待ち合って止まらないようにする
        let mut steps: BTreeMap<Uuid, Step> = BTreeMap::new();
        if let Some((space, joining)) = &batch.joining {
            steps.entry(space.0).or_default().joining = Some(joining);
        }
        for (space, heads) in &batch.adopted {
            steps.entry(space.0).or_default().adopted = Some(heads);
        }
        let viewers = show_profile(batch);
        if !viewers.is_empty() {
            let space = own_space(&txn, actor, profile).await?;
            steps.entry(space.0).or_default().members.extend(viewers);
        }
        for web in &batch.changes {
            let Some(change) = &web.change else { continue };
            let space = match web.place {
                WebPlace::Space(space) => space,
                WebPlace::NewProject(doc) => {
                    topics.push(Topic::Person(*actor));
                    open_space(&txn, &secret, actor, doc, DocumentKind::Project).await?
                }
            };
            let step = steps.entry(space.0).or_default();
            step.change = Some(change);
            step.members.extend(&web.members);
        }
        let makes_way = batch.makes_way();
        for (space, step) in steps {
            let space = SpaceId(space);
            if step.adopted.is_some() && owner_of(&txn, space).await? != Some(*actor) {
                return Err(StoreError::NotAllowed("only the owner adopts the history"));
            }
            let signed = [
                step.change.map(Signed::Change),
                step.adopted.map(Signed::History),
            ];
            if signed.iter().any(Option::is_some) {
                let mut intake = self.open_intake(&txn, space, actor).await?;
                if makes_way {
                    intake.ignore_limit();
                }
                if step.joining == Some(&Joining::Leave) {
                    intake.start_leaving()?;
                }
                for signed in signed.into_iter().flatten() {
                    match intake.sign_and_store(&secret, signed).await? {
                        None => {}
                        Some(RejectReason::NotAWriter) => return Err(StoreError::NotAWriter),
                        Some(RejectReason::WrongMode) => return Err(StoreError::OtherMode),
                        Some(RejectReason::OverLimit) => return Err(StoreError::OverLimit),
                        Some(reason) => {
                            return Err(StoreError::Invalid(format!("change: {reason:?}")));
                        }
                    }
                }
                intake.finish().await?;
            }
            if !step.members.is_empty() {
                topics.extend(change_members(&txn, &secret, actor, space, &step.members).await?);
            }
            match step.joining {
                None => {}
                Some(Joining::Ask(name)) => {
                    let owner = add_request(&txn, space, actor, name).await?;
                    topics.extend(owner.map(Topic::Person));
                    continue;
                }
                Some(Joining::Withdraw) => {
                    delete_request(&txn, space, actor).await?;
                    topics.extend(owner_of(&txn, space).await?.map(Topic::Person));
                    continue;
                }
                Some(Joining::Leave) => {
                    // 退出の変更が前に書かれていても、所有者は通さない
                    if owner_of(&txn, space).await? == Some(*actor) {
                        return Err(StoreError::NotAllowed("the owner does not leave"));
                    }
                    note_left(&txn, space, actor).await?;
                    topics.push(Topic::Person(*actor));
                }
            }
            topics.push(Topic::Space(space));
        }
        web_write::Entity::delete_many()
            .filter(web_write::Column::UserId.eq(actor.user.0))
            .filter(web_write::Column::Root.eq(actor.root.0.to_vec()))
            .filter(web_write::Column::CreatedAt.lt(now_ms().saturating_sub(WRITES_KEPT)))
            .exec(&txn)
            .await?;
        web_write::Entity::insert(web_write::ActiveModel {
            user_id: Set(actor.user.0),
            root: Set(actor.root.0.to_vec()),
            id: Set(id),
            digest: Set(digest.to_vec()),
            changes: Set(
                serde_json::to_string(&written).map_err(|e| StoreError::Corrupt(e.to_string()))?
            ),
            created_at: Set(now_ms()),
        })
        .exec_without_returning(&txn)
        .await?;
        self.commit(txn, topics).await?;
        Ok(written)
    }

    /// プロジェクト `doc` の置き場 `space` を、`owner` が自分の鍵で所有しているか
    pub async fn is_space_of(
        &self,
        owner: &Principal,
        space: SpaceId,
        doc: SignedDocumentId,
    ) -> Result<bool, StoreError> {
        let Some(row) = space::Entity::find_by_id(space.0).one(&self.db).await? else {
            return Ok(false);
        };
        let Some(list) = current_access(&self.db, &row).await? else {
            return Ok(false);
        };
        Ok(row.kind == DocumentKind::Project.as_str()
            && row.doc == doc.0
            && list.access.owner == *owner
            && list.is_from(&key_list(&self.db, owner).await?))
    }

    /// 自分のプロフィールの置き場 `space` を、今見ている人（`actor` を除く）と、これから見せられる人
    ///
    /// 見せられるのは、`people` のうち、まだ見ていなくて、このサーバに鍵の一覧のある人。
    pub async fn viewers(
        &self,
        actor: &Principal,
        space: SpaceId,
        people: &HashSet<Principal>,
    ) -> Result<(HashSet<Principal>, Vec<Principal>), StoreError> {
        let mut viewers: HashSet<Principal> = self.readers(space).await?.into_iter().collect();
        viewers.remove(actor);
        let mut others = Vec::new();
        for person in people
            .difference(&viewers)
            .filter(|person| *person != actor)
        {
            if is_known(&self.db, person).await? {
                others.push(*person);
            }
        }
        others.sort();
        Ok((viewers, others))
    }

    /// 中身を読めない方式では、Web を使えない
    pub async fn readable_only(&self) -> Result<(), StoreError> {
        match self.content().await?.content {
            ContentMode::Readable => Ok(()),
            ContentMode::Sealed => Err(StoreError::OtherMode),
        }
    }

    /// 委ねられた鍵をすべて消し、ブラウザをすべてサインアウトさせる。次に使うときは、新しい鍵を認めてもらう
    pub(super) async fn forget_web_keys(&self) -> Result<(), StoreError> {
        session::Entity::delete_many()
            .filter(session::Column::IsBrowser.eq(true))
            .exec(&self.db)
            .await?;
        web_key::Entity::delete_many().exec(&self.db).await?;
        web_write::Entity::delete_many().exec(&self.db).await?;
        Ok(())
    }

    /// `actor` が認めている鍵。まだ 1 度も使っていなければ `None`。新しく作らない
    pub async fn existing_web_key(&self, actor: &Principal) -> Result<Option<WebKey>, StoreError> {
        self.readable_only().await?;
        let Some(secret) = self.web_secret(&self.db, actor).await? else {
            return Ok(None);
        };
        let list = key_list(&self.db, actor).await?;
        Ok(Some(WebKey {
            public_key: secret.public_key(),
            is_approved: is_delegated(&list, &secret),
            has_devices: has_devices(&list),
        }))
    }

    pub(super) async fn web_public_key(
        &self,
        db: &impl ConnectionTrait,
        actor: &Principal,
    ) -> Result<Option<PublicKey>, StoreError> {
        let secret = self.web_secret(db, actor).await?;
        Ok(secret.map(|secret| secret.public_key()))
    }

    /// `actor` の代わりに署名することを、鍵の一覧で認められている
    pub(super) async fn may_write_for(
        &self,
        db: &impl ConnectionTrait,
        actor: &Principal,
    ) -> Result<bool, StoreError> {
        match self.web_secret(db, actor).await? {
            Some(secret) => Ok(is_delegated(&key_list(db, actor).await?, &secret)),
            None => Ok(false),
        }
    }

    async fn web_secret(
        &self,
        db: &impl ConnectionTrait,
        actor: &Principal,
    ) -> Result<Option<SecretKey>, StoreError> {
        let row = web_key::Entity::find_by_id((actor.user.0, actor.root.0.to_vec()))
            .one(db)
            .await?;
        row.map(|row| {
            let bytes = self.key.decrypt(&key_context(actor), &row.secret)?;
            Ok(SecretKey::from_bytes(&fixed(&bytes)?))
        })
        .transpose()
    }
}

/// `actor` の代わりに署名する鍵を覚える
pub(super) async fn insert_web_key(
    txn: &impl ConnectionTrait,
    key: &StorageKey,
    actor: &Principal,
    secret: &SecretKey,
) -> Result<(), StoreError> {
    web_key::Entity::insert(web_key::ActiveModel {
        user_id: Set(actor.user.0),
        root: Set(actor.root.0.to_vec()),
        secret: Set(key.encrypt(&key_context(actor), &secret.to_bytes())?),
        created_at: Set(now_ms()),
    })
    .exec_without_returning(txn)
    .await?;
    Ok(())
}

/// 新しい文書の置き場を作り、`actor` だけが読めるようにする
pub(super) async fn open_space(
    txn: &DatabaseTransaction,
    secret: &SecretKey,
    actor: &Principal,
    doc: SignedDocumentId,
    kind: DocumentKind,
) -> Result<SpaceId, StoreError> {
    let mode = ContentMode::Readable;
    let space = find_or_create(txn, actor, doc, kind, mode).await?;
    let row = lock_space(txn, space).await?;
    if row.access_seq.is_some() || row.kind != kind.as_str() {
        return Err(StoreError::Invalid("the document is already there".into()));
    }
    let list = AccessListDraft {
        space,
        doc,
        owner: *actor,
        members: Vec::new(),
        content: mode,
        key_epoch: None,
    };
    write_access(txn, &AccessList::sign(secret, None, list)?, actor).await?;
    Ok(space)
}

/// `owner` が載せている、文書 `doc` の置き場
async fn own_space(
    txn: &DatabaseTransaction,
    owner: &Principal,
    doc: SignedDocumentId,
) -> Result<SpaceId, StoreError> {
    let rows = space::Entity::find()
        .filter(space::Column::CreatorUserId.eq(owner.user.0))
        .filter(space::Column::CreatorRoot.eq(owner.root.0.to_vec()))
        .filter(space::Column::Doc.eq(doc.0.to_vec()))
        .filter(space::Column::AccessSeq.is_not_null())
        .one(txn)
        .await?;
    rows.map(|row| SpaceId(row.id)).ok_or_else(|| {
        StoreError::Invalid("the profile of the owner is not on the server yet".into())
    })
}

/// アクセスの一覧のうち `changes` の人だけを変え、続きの一覧を書く。知らせる相手を返す
///
/// 中身を読める置き場だけで行う。方式は変えない。
async fn change_members(
    txn: &DatabaseTransaction,
    secret: &SecretKey,
    actor: &Principal,
    space: SpaceId,
    changes: &[Membership],
) -> Result<Vec<Topic>, StoreError> {
    let row = lock_space(txn, space).await?;
    let current = current_access(txn, &row)
        .await?
        .ok_or(StoreError::NotFound)?;
    if current.access.owner != *actor {
        return Err(StoreError::NotAllowed(
            "only the owner changes who has access",
        ));
    }
    if current.access.content != ContentMode::Readable {
        return Err(StoreError::OtherMode);
    }
    let left: HashSet<Principal> = space_member::Entity::find()
        .filter(space_member::Column::SpaceId.eq(space.0))
        .filter(space_member::Column::HasLeft.eq(true))
        .all(txn)
        .await?
        .iter()
        .map(member_principal)
        .collect::<Result<_, _>>()?;
    let mut members = current.access.members.clone();
    // 退出した人を、読めるように戻さない
    members.retain(|member| !left.contains(&member.principal));
    for change in changes {
        let (person, role, was_member) = match change {
            Membership::Taken(user) => {
                members.retain(|member| member.principal.user != *user);
                continue;
            }
            Membership::Given {
                person,
                role,
                was_member,
            } => (person, role, was_member),
        };
        members.retain(|member| member.principal.user != person.user);
        // 退出したことを、ブラウザがまだ見ていない
        if *was_member && left.contains(person) {
            return Err(StoreError::StaleAccess);
        }
        if !is_known(txn, person).await? {
            return Err(StoreError::Invalid(
                "the server does not know the member".into(),
            ));
        }
        members.push(AccessMember {
            principal: *person,
            role: *role,
        });
    }
    members.sort_by_key(|member| member.principal);
    if members == current.access.members {
        return Ok(Vec::new());
    }
    let next = AccessListDraft {
        members,
        ..current.access.clone()
    };
    let next = AccessList::sign(secret, Some(&current), next)?;
    write_access(txn, &next, actor).await?;
    let gone = people_of(&current).filter(|person| people_of(&next).all(|other| other != *person));
    Ok(gone.map(Topic::Person).collect())
}

/// プロフィールの見せ方の変わる人。プロジェクトに足した人には、いつも見せる
fn show_profile(batch: &WebBatch) -> Vec<Membership> {
    let added = batch
        .changes
        .iter()
        .flat_map(|web| &web.members)
        .filter_map(|member| match member {
            Membership::Given {
                person,
                was_member: false,
                ..
            } => Some(person),
            _ => None,
        });
    let shown = added
        .chain(&batch.shown_to)
        .map(|person| Membership::Given {
            person: *person,
            role: MemberRole::Viewer,
            was_member: false,
        });
    let hidden = batch
        .hidden_from
        .iter()
        .map(|user| Membership::Taken(*user));
    hidden.chain(shown).collect()
}

/// サーバに鍵の一覧のある人か
async fn is_known(db: &impl ConnectionTrait, person: &Principal) -> Result<bool, StoreError> {
    let row = principal::Entity::find_by_id((person.user.0, person.root.0.to_vec()))
        .one(db)
        .await?;
    Ok(row.is_some())
}

async fn done_before(
    db: &impl ConnectionTrait,
    actor: &Principal,
    id: Uuid,
    digest: &[u8; 32],
) -> Result<Option<Vec<Option<String>>>, StoreError> {
    let Some(row) = web_write::Entity::find_by_id((actor.user.0, actor.root.0.to_vec(), id))
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    if row.digest != digest {
        return Err(StoreError::Invalid(
            "another change was sent with this id".into(),
        ));
    }
    serde_json::from_str(&row.changes)
        .map(Some)
        .map_err(|e| StoreError::Corrupt(e.to_string()))
}

/// 失効していない端末鍵がある
pub(super) fn has_devices(list: &KeyList) -> bool {
    list.keys()
        .any(|(_, key)| key.role == KeyRole::Device && key.cutoff.is_none())
}

fn is_delegated(list: &KeyList, secret: &SecretKey) -> bool {
    list.key(&secret.key_id())
        .is_some_and(|key| key.role == KeyRole::Server && key.cutoff.is_none())
}

fn is_revoked(list: &KeyList, secret: &SecretKey) -> bool {
    list.key(&secret.key_id())
        .is_some_and(|key| key.cutoff.is_some())
}

/// 暗号化した鍵を結び付ける相手。行を入れ替えると復号できない
fn key_context(actor: &Principal) -> Vec<u8> {
    let mut context = b"flequit/web-key/v1\0".to_vec();
    context.extend_from_slice(actor.user.0.as_bytes());
    context.extend_from_slice(&actor.root.0);
    context
}
