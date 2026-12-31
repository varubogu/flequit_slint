//! 方式の変更（`readable` / `sealed`）のために端末がすること
//!
//! 変えるのは、置き場の所有者が署名した一覧が有効になったときだけ。サーバの言うことだけでは、送る中身も
//! 鍵も変えない。ここでの失敗は同期を止めず、次の同期でもう一度行う。
//!
//! 設計: `docs/ja/develop/design/data/server-content-modes.md`「所有者の準備」

use flequit_core::ports::server_sync::ServerSyncError;
use flequit_core::ports::signing::SecretStore;
use flequit_infrastructure_automerge::signatures::ReceiveKey;
use flequit_sync::api::{
    ChangeNeed, ConversionKey, ModeChange, ModeChangeStep, NewKeys, Preparation, PreparedChange,
    WireChangeReport, WirePreviousKey,
};
use flequit_sync::{AccessList, ChangeReport, ContentMode, KeyRing};
use flequit_types::errors::repository_error::RepositoryError;
use serde_json::Value;

use super::invalid;
use super::keys::{is_signed_by_valid_device, people_of, wraps_for};
use super::run::Run;
use crate::infrastructure_repositories::InfrastructureRepositories;
use crate::infrastructure_repositories::signing::receive_secret;

fn refused(what: impl ToString) -> ServerSyncError {
    ServerSyncError::Refused(what.to_string())
}

impl InfrastructureRepositories {
    /// サーバの頼みに応える。鍵を替えて一覧が新しくなったら、それを返す
    ///
    /// `may_reveal` は、運営者に中身を見せてよいと利用者が決めたか。
    pub(super) async fn answer_change<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        need: ChangeNeed,
        access: &AccessList,
        may_reveal: bool,
    ) -> Result<Option<AccessList>, ServerSyncError> {
        let is_mine = access.access.owner == run.me;
        let result = match need {
            ChangeNeed::Prepare if is_mine => self
                .prepare_change(run, access, may_reveal)
                .await
                .map(|()| None),
            ChangeNeed::Confirm => self.confirm_change(run, access).await.map(|()| None),
            ChangeNeed::RenewKey if is_mine => self.renew_key(run, access).await,
            _ => Ok(None),
        };
        match result {
            Err(
                error @ (ServerSyncError::Outdated
                | ServerSyncError::ContentChanged
                | ServerSyncError::NotThere(_)
                | ServerSyncError::Refused(_)),
            ) => {
                tracing::warn!(space = %access.access.space.0, ?need, %error, "could not take part in a content change yet");
                Ok(None)
            }
            other => other,
        }
    }

    async fn mode_change<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        access: &AccessList,
    ) -> Result<ModeChange, ServerSyncError> {
        let space = access.access.space;
        self.server_sessions
            .call(
                &run.identity.connection,
                run.store,
                |client, token| async move { client.mode_change(&token, space).await },
            )
            .await
    }

    async fn send_step<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        access: &AccessList,
        step: ModeChangeStep,
    ) -> Result<(), ServerSyncError> {
        let space = access.access.space;
        self.server_sessions
            .call(&run.identity.connection, run.store, |client, token| {
                let step = step.clone();
                async move { client.change_mode(&token, space, step).await }
            })
            .await
    }

    /// 切り替えたときに有効になる一覧と、変換に要る鍵を預ける
    async fn prepare_change<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        access: &AccessList,
        may_reveal: bool,
    ) -> Result<(), ServerSyncError> {
        let change = self.mode_change(run, access).await?;
        let space = access.access.space;
        if change.target == access.access.content {
            return Ok(());
        }
        let mut draft = access.access.clone();
        draft.content = change.target;
        let (for_server, keys) = match change.target {
            ContentMode::Readable => {
                if !may_reveal {
                    return Ok(());
                }
                let epoch = access
                    .access
                    .key_epoch
                    .ok_or_else(|| invalid("a sealed space has no key"))?;
                let Some(ring) = self
                    .open_keys(run.identity, space, &epoch, run.store)
                    .await?
                else {
                    return Ok(());
                };
                draft.key_epoch = None;
                (ring, None)
            }
            ContentMode::Sealed => {
                if change.next_epoch == 0 || change.next_epoch == u32::MAX {
                    return Err(refused("the server sent a bad key epoch"));
                }
                let people = people_of(&access.access);
                let recipients = self.recipients(run.identity, &people, run.store).await?;
                self.check_included(run.identity, &recipients, run.store)?;
                // サーバに渡すのは、今も読める中身を写すための鍵だけ。切り替えた後に書く中身は次の鍵で封じる
                let first = KeyRing::create_at(space, change.next_epoch);
                let (next, previous) = first.next();
                draft.key_epoch = Some(next.epoch());
                let keys = NewKeys {
                    previous: Some(WirePreviousKey::new(&previous)),
                    wraps: wraps_for(&next, &recipients),
                };
                (first, Some(keys))
            }
        };
        let server_key = ReceiveKey::from_hex(&change.server_key).map_err(refused)?;
        let wrap = for_server
            .wrap_for(&server_key)
            .ok_or_else(|| refused("the server sent a bad key"))?;
        let list = self.sign_list(Some(access), draft)?;
        let preparation = Preparation {
            list: to_value(&list)?,
            keys,
            key: ConversionKey::new(&for_server.epoch(), &wrap),
        };
        self.send_step(run, access, ModeChangeStep::Prepare(preparation))
            .await
    }

    /// 切り替えた後の鍵で写しを開けることを確かめて、報告する
    async fn confirm_change<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        access: &AccessList,
    ) -> Result<(), ServerSyncError> {
        let Some(prepared) = self.mode_change(run, access).await?.prepared else {
            return Ok(());
        };
        let list = AccessList::from_json(&prepared.list.to_string()).map_err(refused)?;
        let owner = access.access.owner;
        let keys = self.key_list_of(run.identity, &owner, run.store).await?;
        if !list.follows(Some(access)) || !is_signed_by_valid_device(&list, &keys) {
            return Err(refused("the prepared list is not from the owner"));
        }
        let Some(secret) = receive_secret(&run.identity.key_device_id, run.store)? else {
            return Ok(());
        };
        let opened = open_copy(&list, &prepared, &secret).map_err(refused)?;
        let key = self
            .signing_state()
            .and_then(|signing| signing.key())
            .ok_or_else(|| invalid("this device has no signing key yet"))?;
        let report = ChangeReport::sign(&key, access.access.space, list.hash(), opened);
        self.send_step(
            run,
            access,
            ModeChangeStep::Confirm(WireChangeReport::new(&report)),
        )
        .await
    }

    /// 変更をやめたサーバが知ってしまった鍵を、新しい世代に替える
    async fn renew_key<S: SecretStore>(
        &self,
        run: &Run<'_, S>,
        access: &AccessList,
    ) -> Result<Option<AccessList>, ServerSyncError> {
        let Some(epoch) = access.access.key_epoch else {
            return Ok(None);
        };
        let space = access.access.space;
        let ring = self
            .open_keys(run.identity, space, &epoch, run.store)
            .await?;
        if ring.is_none() {
            return Ok(None);
        }
        let wanted = access.access.clone();
        let (list, _) = self
            .put_access(run.identity, access, true, wanted, ring, run.store)
            .await?;
        Ok(Some(list))
    }
}

fn to_value(list: &AccessList) -> Result<Value, RepositoryError> {
    serde_json::from_str(&list.to_json()).map_err(|e| invalid(e.to_string()))
}

/// 預けてある包みから鍵を開け、写しの荷を開ける。開けた荷の通し番号（荷が無ければ 0）
fn open_copy(
    list: &AccessList,
    prepared: &PreparedChange,
    secret: &flequit_sync::ReceiveSecret,
) -> Result<u64, String> {
    let space = list.access.space;
    let epoch = list.access.key_epoch.ok_or("the list has no key")?;
    let keys = prepared.keys.as_ref().ok_or("there are no keys")?;
    let wraps: Vec<_> = keys.wraps.iter().flat_map(|wrap| wrap.parse()).collect();
    let previous: Vec<_> = keys.previous.iter().flat_map(|key| key.parse()).collect();
    let ring =
        KeyRing::open(space, &epoch, &wraps, &previous, secret).ok_or("the key does not open")?;
    if !previous.iter().all(|key| ring.has(key.epoch)) || previous.is_empty() {
        return Err("the key of the copy does not open".into());
    }
    let Some(sample) = &prepared.sample else {
        return Ok(0);
    };
    let item = sample.item.parse().map_err(|e| e.to_string())?;
    if item.record.doc != list.access.doc {
        return Err("the copy is of another document".into());
    }
    ring.unseal(item)
        .and_then(|item| item.check_readable())
        .map_err(|e| e.to_string())?;
    Ok(sample.seq)
}
