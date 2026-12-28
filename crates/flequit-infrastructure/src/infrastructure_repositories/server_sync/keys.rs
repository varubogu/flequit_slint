//! 封をする置き場（`sealed`）の鍵の受け渡し
//!
//! 鍵は、所有者が署名した一覧の照合値と合うときだけ使う。渡す相手は、起点から確かめた鍵の一覧だけから決め、
//! サーバの言うとおりにはしない。
//!
//! 設計: `docs/ja/develop/design/data/server-content-modes.md`「封の形」

use std::collections::BTreeSet;

use flequit_core::ports::server_sync::{ServerConnection, ServerIdentity, ServerSyncError};
use flequit_core::ports::signing::SecretStore;
use flequit_infrastructure_automerge::signatures::{KeyEntry, KeyList, KeyRole, ReceiveKey};
use flequit_infrastructure_remote::{Client, ServerUrl};
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_sync::api::{
    AddKeyWraps, Keys, NewKeys, PutAccess, SpaceSummary, WireKeyWrap, WirePreviousKey,
};
use flequit_sync::{
    AccessList, AccessListDraft, ContentMode, KeyEpoch, KeyRing, KeyWrap, PreviousKey, Principal,
    ReceiveSecret, SpaceId,
};
use flequit_types::errors::repository_error::RepositoryError;
use serde_json::Value;

use super::session::remote;
use super::state::{ServerState, SpaceState};
use super::{invalid, keys_in_effect, principal};
use crate::infrastructure_repositories::InfrastructureRepositories;
use crate::infrastructure_repositories::signing::receive_secret;

/// サーバが預かっている、置き場の鍵
struct Kept {
    epoch: u32,
    previous: Vec<PreviousKey>,
    wraps: Vec<KeyWrap>,
}

impl Kept {
    fn open(&self, space: SpaceId, epoch: &KeyEpoch, secret: &ReceiveSecret) -> Option<KeyRing> {
        KeyRing::open(space, epoch, &self.wraps, &self.previous, secret)
    }

    fn recipients(&self) -> BTreeSet<ReceiveKey> {
        self.wraps.iter().map(|wrap| wrap.recipient).collect()
    }
}

/// 置き場を読める人
pub(super) fn people_of(list: &AccessListDraft) -> Vec<Principal> {
    std::iter::once(list.owner)
        .chain(list.members.iter().map(|member| member.principal))
        .collect()
}

pub(super) fn wraps_for<'a>(
    ring: &KeyRing,
    recipients: impl IntoIterator<Item = &'a ReceiveKey>,
) -> Vec<WireKeyWrap> {
    recipients
        .into_iter()
        // 公開鍵として使えない値を載せた人には渡せない
        .filter_map(|key| ring.wrap_for(key))
        .map(|wrap| WireKeyWrap::new(&wrap))
        .collect()
}

/// 送る前に作り直さなくてよい、所有者の一覧か
///
/// 封をする置き場の一覧は、失効した端末の署名では信じない。失効させると所有者のほかの端末が鍵を作り直して
/// 署名し直すので、古い一覧のままになるのはその間だけ。Web のためにサーバへ委ねた鍵の署名は、委ねるのを
/// やめた後は信じない。
pub(super) fn is_trusted(list: &AccessList, keys: &KeyList) -> bool {
    list.is_from(keys)
        && keys.key(&list.key).is_some_and(|key| {
            key.cutoff.is_none()
                || (key.role == KeyRole::Device && list.access.content == ContentMode::Readable)
        })
}

/// 一覧に、`keys` の失効していない端末鍵の正しい署名があるか。方式によらない
pub(super) fn is_signed_by_valid_device(list: &AccessList, keys: &KeyList) -> bool {
    list.is_from_device_of(keys) && keys.key(&list.key).is_some_and(|key| key.cutoff.is_none())
}

impl InfrastructureRepositories {
    /// 新しい置き場を作る方式。ログインしたときに見せたもので、`sealed` へは自動で、`readable` へは利用者の
    /// 同意で変わる。覚えていなければ（前の版でログインした）サーバに聞いて覚える
    pub(super) async fn content_of(
        &self,
        connection: &ServerConnection,
    ) -> Result<ContentMode, ServerSyncError> {
        let dir = self.server_dir()?;
        let mut state = ServerState::load(&dir, &connection.device_id)?;
        if let Some(content) = state.content {
            return Ok(content);
        }
        let client = Client::new(ServerUrl::parse(&connection.url).map_err(remote)?);
        let content = client.check_server().await.map_err(remote)?.content;
        state.content = Some(content);
        state.save(&dir, &connection.device_id)?;
        Ok(content)
    }

    /// 起点から確かめた鍵の一覧。手元にある項目とサーバにある項目を合わせる
    pub(super) async fn key_list_of<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        person: &Principal,
        store: &S,
    ) -> Result<KeyList, ServerSyncError> {
        let mut entries = self.entries_on_server(identity, person, store).await?;
        entries.extend(self.entries_at_hand(person).await?);
        Ok(KeyList::evaluate(person.user, person.root, &entries))
    }

    async fn entries_on_server<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        person: &Principal,
        store: &S,
    ) -> Result<Vec<KeyEntry>, ServerSyncError> {
        let is_me = *person == principal(identity)?;
        let on_server = self
            .server_sessions
            .call(&identity.connection, store, |client, token| async move {
                if is_me {
                    client.keys(&token).await
                } else {
                    client.keys_of(&token, person).await
                }
            })
            .await;
        match on_server {
            Ok(keys) => Ok(keys
                .keys
                .iter()
                .filter_map(|entry| KeyEntry::from_json(&entry.to_string()).ok())
                .collect()),
            // サーバに登録していない人か、まだ同じ置き場を読んでいない人
            Err(ServerSyncError::NotThere(_)) => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }

    pub(super) async fn entries_at_hand(
        &self,
        person: &Principal,
    ) -> Result<Vec<KeyEntry>, RepositoryError> {
        let user = self.users.find_by_id(&person.user).await?;
        Ok(user
            .iter()
            .flat_map(|user| &user.signing_keys)
            .filter_map(|entry| KeyEntry::from_json(entry).ok())
            .collect())
    }

    /// `person` の鍵の一覧の項目のうち、効いているものをサーバへ届ける。受け取られなければ `false`
    pub(super) async fn hand_in_keys<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        person: &Principal,
        entries: &[KeyEntry],
        store: &S,
    ) -> Result<bool, ServerSyncError> {
        let keys = keys_in_effect(person, entries)?;
        let added = self
            .server_sessions
            .call(&identity.connection, store, |client, token| {
                let keys = Keys { keys: keys.clone() };
                async move { client.add_keys_of(&token, person, keys).await }
            })
            .await;
        match added {
            Ok(_) => Ok(true),
            // 本人が届けた後で失効した鍵の承認などを含むと、サーバは受け取らない
            Err(ServerSyncError::Refused(reason)) => {
                tracing::warn!(%reason, "the server did not take a member's keys");
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    async fn kept_keys<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        space: SpaceId,
        store: &S,
    ) -> Result<Kept, ServerSyncError> {
        let keys = self
            .server_sessions
            .call(connection, store, |client, token| async move {
                client.space_keys(&token, space).await
            })
            .await?;
        Ok(Kept {
            epoch: keys.epoch,
            previous: keys.previous.iter().flat_map(|key| key.parse()).collect(),
            wraps: keys.wraps.iter().flat_map(|wrap| wrap.parse()).collect(),
        })
    }

    /// 署名を確かめた一覧の示す鍵を開ける。この端末あての包みがまだ無ければ `None`
    pub(super) async fn open_keys<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        space: SpaceId,
        epoch: &KeyEpoch,
        store: &S,
    ) -> Result<Option<KeyRing>, ServerSyncError> {
        let rings = &self.server_sessions.key_rings;
        if let Some(ring) = rings.get(space, epoch) {
            return Ok(Some(ring));
        }
        let Some(secret) = receive_secret(&identity.key_device_id, store)? else {
            return Ok(None);
        };
        let kept = self.kept_keys(&identity.connection, space, store).await?;
        let ring = kept.open(space, epoch, &secret);
        if let Some(ring) = &ring {
            rings.keep(space, ring);
        }
        Ok(ring)
    }

    /// `people` の受け取り鍵。サーバの返事ではなく、それぞれの起点から確かめる
    ///
    /// サーバは、預かっている一覧に無い鍵あての包みを断る。手元にしか無い鍵は、先に一覧を届ける。
    /// 届けられなければ除く。包みが足りないことはサーバが知らせるので、後の同期で足す。
    pub(super) async fn recipients<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        people: &[Principal],
        store: &S,
    ) -> Result<BTreeSet<ReceiveKey>, ServerSyncError> {
        let mut recipients = BTreeSet::new();
        for person in people {
            let on_server = self.entries_on_server(identity, person, store).await?;
            let mut entries = on_server.clone();
            entries.extend(self.entries_at_hand(person).await?);
            let evaluate = |entries: &[KeyEntry]| -> BTreeSet<ReceiveKey> {
                KeyList::evaluate(person.user, person.root, entries)
                    .receive_keys()
                    .collect()
            };
            let mut keys = evaluate(&entries);
            let known = evaluate(&on_server);
            if !keys.is_subset(&known)
                && !self.hand_in_keys(identity, person, &entries, store).await?
            {
                keys.retain(|key| known.contains(key));
            }
            recipients.extend(keys);
        }
        Ok(recipients)
    }

    /// 新しい置き場の最初の鍵。自分の端末と復旧鍵あてに包む
    pub(super) async fn first_keys<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        space: SpaceId,
        store: &S,
    ) -> Result<(KeyRing, NewKeys), ServerSyncError> {
        let ring = KeyRing::create(space);
        let recipients = self.own_recipients(identity, store).await?;
        let keys = NewKeys {
            previous: None,
            wraps: wraps_for(&ring, &recipients),
        };
        Ok((ring, keys))
    }

    /// 自分の受け取り鍵。この端末のものを含まなければ、自分の締め出しになるので失敗する
    async fn own_recipients<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        store: &S,
    ) -> Result<BTreeSet<ReceiveKey>, ServerSyncError> {
        let recipients = self
            .recipients(identity, &[principal(identity)?], store)
            .await?;
        self.check_included(identity, &recipients, store)?;
        Ok(recipients)
    }

    pub(super) fn check_included<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        recipients: &BTreeSet<ReceiveKey>,
        store: &S,
    ) -> Result<(), RepositoryError> {
        let own = receive_secret(&identity.key_device_id, store)?.map(|key| key.public_key());
        if own.is_some_and(|own| recipients.contains(&own)) {
            Ok(())
        } else {
            Err(invalid("this device has no published receive key yet"))
        }
    }

    /// 所有する置き場の一覧と鍵を `wanted` に合わせる
    ///
    /// 読めなくなる人がいるか、もう読めない端末あての包みが残っていれば、鍵の世代を新しくして、新しい一覧と
    /// 一緒に送る。足りない包みは後から足す。`is_handed`（自分の有効な鍵の署名が無い）なら、
    /// 前の鍵を誰が知っているか分からないので必ず作り直す。
    pub(super) async fn put_access<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        previous: &AccessList,
        is_handed: bool,
        mut wanted: AccessListDraft,
        mut ring: Option<KeyRing>,
        store: &S,
    ) -> Result<(AccessList, Option<KeyRing>), ServerSyncError> {
        let connection = &identity.connection;
        let space = wanted.space;
        let mut keys = None;
        let mut missing = Vec::new();
        if let Some(current) = &ring {
            let people = people_of(&wanted);
            let recipients = self.recipients(identity, &people, store).await?;
            self.check_included(identity, &recipients, store)?;
            let kept = self.kept_keys(connection, space, store).await?;
            if kept.epoch != current.epoch().epoch {
                return Err(ServerSyncError::Outdated);
            }
            let kept = kept.recipients();
            let has_lost_someone = people_of(&previous.access)
                .iter()
                .any(|person| !people.contains(person));
            if is_handed || has_lost_someone || !kept.is_subset(&recipients) {
                let (next, before) = current.next();
                wanted.key_epoch = Some(next.epoch());
                keys = Some(NewKeys {
                    previous: Some(WirePreviousKey::new(&before)),
                    wraps: wraps_for(&next, &recipients),
                });
                ring = Some(next);
            } else {
                missing = wraps_for(current, recipients.difference(&kept));
            }
        }

        let mut access = previous.clone();
        if is_handed || wanted != previous.access {
            access = self
                .sign_and_send(identity, Some(previous), wanted, keys, store)
                .await?;
            if let Some(ring) = &ring {
                self.server_sessions.key_rings.keep(space, ring);
            }
        }
        if let Some(ring) = &ring {
            self.send_wraps(connection, space, ring, missing, store)
                .await?;
        }
        Ok((access, ring))
    }

    /// `previous` に続くアクセスの一覧を、この端末の鍵で署名する
    pub(super) fn sign_list(
        &self,
        previous: Option<&AccessList>,
        wanted: AccessListDraft,
    ) -> Result<AccessList, RepositoryError> {
        let key = self
            .signing_state()
            .and_then(|signing| signing.key())
            .ok_or_else(|| invalid("this device has no signing key yet"))?;
        AccessList::sign(&key, previous, wanted).map_err(|e| invalid(e.to_string()))
    }

    /// `previous` に続くアクセスの一覧を署名して送る
    pub(super) async fn sign_and_send<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        previous: Option<&AccessList>,
        wanted: AccessListDraft,
        keys: Option<NewKeys>,
        store: &S,
    ) -> Result<AccessList, ServerSyncError> {
        let space = wanted.space;
        let access = self.sign_list(previous, wanted)?;
        let list: Value =
            serde_json::from_str(&access.to_json()).map_err(|e| invalid(e.to_string()))?;
        self.server_sessions
            .call(&identity.connection, store, |client, token| {
                let request = PutAccess {
                    list: list.clone(),
                    keys: keys.clone(),
                };
                async move { client.put_access(&token, space, request).await }
            })
            .await?;
        Ok(access)
    }

    async fn send_wraps<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        space: SpaceId,
        ring: &KeyRing,
        wraps: Vec<WireKeyWrap>,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        if wraps.is_empty() {
            return Ok(());
        }
        let epoch = ring.epoch().epoch;
        self.server_sessions
            .call(connection, store, |client, token| {
                let request = AddKeyWraps {
                    epoch,
                    wraps: wraps.clone(),
                };
                async move { client.add_key_wraps(&token, space, request).await }
            })
            .await
    }

    /// 自分の端末のうち、まだ持っていないものに鍵を渡す
    pub(super) async fn share_with_own_devices<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        space: SpaceId,
        ring: &KeyRing,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        let recipients = self
            .recipients(identity, &[principal(identity)?], store)
            .await?;
        let kept = self.kept_keys(&identity.connection, space, store).await?;
        let missing = wraps_for(ring, recipients.difference(&kept.recipients()));
        self.send_wraps(&identity.connection, space, ring, missing, store)
            .await
    }

    /// 前の同期で確かめた一覧の置き場すべての鍵を、自分のほかの端末に渡す
    pub(super) async fn share_all_keys<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        let connection = &identity.connection;
        let state = ServerState::load(&self.server_dir()?, &connection.device_id)?;
        for space in self.space_status(connection, store).await?.spaces {
            let known = state
                .spaces
                .get(&space.space_id.0)
                .and_then(SpaceState::access);
            let Some(epoch) = known
                .filter(|list| space.are_keys_due && list.seq == space.access_seq)
                .and_then(|list| list.access.key_epoch)
            else {
                continue;
            };
            let id = space.space_id;
            if let Some(ring) = self.open_keys(identity, id, &epoch, store).await? {
                self.share_with_own_devices(identity, id, &ring, store)
                    .await?;
            }
        }
        Ok(())
    }

    /// `secret`（復旧用の受け取り鍵）で開けた鍵を、自分の端末に渡す
    ///
    /// ここでは一覧の署名を確かめない。鍵を使うのは、同期で一覧を確かめてから。
    pub(super) async fn recover_keys<S: SecretStore>(
        &self,
        identity: &ServerIdentity,
        secret: &ReceiveSecret,
        store: &S,
    ) -> Result<(), ServerSyncError> {
        let connection = &identity.connection;
        for space in self.space_status(connection, store).await?.spaces {
            let id = space.space_id;
            let list = self.current_list(connection, &space, store).await?;
            let Some(epoch) = list.and_then(|list| list.access.key_epoch) else {
                continue;
            };
            let kept = self.kept_keys(connection, id, store).await?;
            if let Some(ring) = kept.open(id, &epoch, secret) {
                self.share_with_own_devices(identity, id, &ring, store)
                    .await?;
            }
        }
        Ok(())
    }

    /// サーバの言う連番のアクセスの一覧。見られなくなっていれば `None`
    pub(super) async fn current_list<S: SecretStore>(
        &self,
        connection: &ServerConnection,
        space: &SpaceSummary,
        store: &S,
    ) -> Result<Option<AccessList>, ServerSyncError> {
        let id = space.space_id;
        let seq = space.access_seq;
        let lists = self
            .server_sessions
            .call(connection, store, |client, token| async move {
                client.access_lists(&token, id, seq).await
            })
            .await;
        let lists = match lists {
            Ok(lists) => lists.lists,
            Err(ServerSyncError::NotThere(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(lists
            .iter()
            .filter_map(|list| AccessList::from_json(&list.to_string()).ok())
            .find(|list| {
                list.seq == seq
                    && list.access.space == id
                    && list.access.doc.to_hex() == space.doc
                    && list.access.content == space.mode
            }))
    }
}
