//! 使う人と、プロジェクトを共有している人

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use flequit_model::models::accounts::account::Account;
use flequit_model::models::users::user::User;
use flequit_model::types::id_types::{AccountId, UserId};
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_web_api::Edits;

use super::Result;
use crate::state::{Shared, invalid};

/// ログインしている間だけの、①の登録。サーバへは送らない
#[derive(Debug)]
pub struct Accounts(pub(crate) Arc<Shared>);

#[async_trait]
impl Repository<Account, AccountId> for Accounts {
    async fn save(
        &self,
        account: &Account,
        _user_id: &UserId,
        _timestamp: &DateTime<Utc>,
    ) -> Result<()> {
        self.0.with(|state| {
            if state.account.id != account.id {
                return Err(invalid("a browser has one account"));
            }
            state.account = account.clone();
            Ok(())
        })
    }

    async fn find_by_id(&self, id: &AccountId) -> Result<Option<Account>> {
        let accounts = self.find_all().await?;
        Ok(accounts.into_iter().find(|account| account.id == *id))
    }

    async fn find_all(&self) -> Result<Vec<Account>> {
        Ok(vec![self.0.with(|state| state.account.clone())])
    }

    async fn delete(&self, _id: &AccountId) -> Result<()> {
        Err(invalid("a browser has one account"))
    }

    async fn exists(&self, id: &AccountId) -> Result<bool> {
        Ok(self.0.with(|state| state.account.id == *id))
    }

    async fn count(&self) -> Result<u64> {
        Ok(1)
    }
}

#[derive(Debug)]
pub struct Users(pub(crate) Arc<Shared>);

#[async_trait]
impl Repository<User, UserId> for Users {
    async fn save(&self, user: &User, _user_id: &UserId, _timestamp: &DateTime<Utc>) -> Result<()> {
        self.0.write(|state| {
            if user.id != state.identity.user_id {
                return Err(invalid("only one's own profile can be changed"));
            }
            state.write(vec![Edits::Profile {
                user: Box::new(user.clone()),
            }])
        })
    }

    async fn find_by_id(&self, id: &UserId) -> Result<Option<User>> {
        Ok(self.0.with(|state| state.users.get(id).cloned()))
    }

    async fn find_all(&self) -> Result<Vec<User>> {
        let all = |users: &mut crate::state::State| users.users.values().cloned().collect();
        let mut users: Vec<User> = self.0.with(all);
        users.sort_by_key(|user| user.created_at);
        Ok(users)
    }

    async fn delete(&self, _id: &UserId) -> Result<()> {
        Err(invalid("a profile cannot be deleted in a browser"))
    }

    async fn exists(&self, id: &UserId) -> Result<bool> {
        Ok(self.0.with(|state| state.users.contains_key(id)))
    }

    async fn count(&self) -> Result<u64> {
        Ok(self.0.with(|state| state.users.len()) as u64)
    }
}
