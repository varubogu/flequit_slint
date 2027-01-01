//! パスワードのハッシュ（Argon2id）

use std::sync::Arc;

use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use tokio::sync::Semaphore;

use crate::secret::random_bytes;
use crate::store::StoreError;

pub const MIN_LENGTH: usize = 10;
/// 長すぎる入力で時間を使わせないための上限
pub const MAX_LENGTH: usize = 200;

/// 同時に計算する数。1 つあたり約 19 MiB のメモリと CPU を使う
const CONCURRENT: usize = 4;

pub fn is_acceptable(password: &str) -> bool {
    (MIN_LENGTH..=MAX_LENGTH).contains(&password.chars().count())
}

#[derive(Clone)]
pub struct Passwords {
    permits: Arc<Semaphore>,
    /// 登録の無いアドレスのときに照合する、だれのものでもないハッシュ
    decoy: Arc<str>,
}

impl Passwords {
    pub fn new() -> Result<Self, StoreError> {
        Ok(Self {
            permits: Arc::new(Semaphore::new(CONCURRENT)),
            decoy: hash(&crate::secret::random_token())?.into(),
        })
    }

    pub async fn hash(&self, password: String) -> Result<String, StoreError> {
        self.compute(move || hash(&password)).await?
    }

    /// `stored` と合うか。`None`（登録が無い）でも同じだけ時間をかけ、応答の速さで登録の有無を知らせない
    pub async fn verify(
        &self,
        password: String,
        stored: Option<String>,
    ) -> Result<bool, StoreError> {
        let decoy = self.decoy.clone();
        self.compute(move || {
            let is_known = stored.is_some();
            let hash = stored.as_deref().unwrap_or(&decoy);
            let hash = PasswordHash::new(hash)
                .map_err(|e| StoreError::Corrupt(format!("password hash: {e}")))?;
            let matches = Argon2::default()
                .verify_password(password.as_bytes(), &hash)
                .is_ok();
            Ok(is_known && matches)
        })
        .await?
    }

    async fn compute<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, StoreError> {
        let stopped = || StoreError::Configuration("the server is stopping".into());
        let _permit = self.permits.acquire().await.map_err(|_| stopped())?;
        tokio::task::spawn_blocking(work)
            .await
            .map_err(|_| stopped())
    }
}

fn hash(password: &str) -> Result<String, StoreError> {
    let failed = |e| StoreError::Invalid(format!("password: {e}"));
    let salt = random_bytes::<16>();
    Argon2::default()
        .hash_password_with_salt(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_the_right_password_of_a_known_account_matches() {
        let passwords = Passwords::new().unwrap();
        let stored = passwords.hash("correct horse".into()).await.unwrap();
        assert!(stored.starts_with("$argon2id$"));
        let verify = async |password: &str, stored: Option<String>| {
            passwords.verify(password.into(), stored).await.unwrap()
        };
        assert!(verify("correct horse", Some(stored.clone())).await);
        assert!(!verify("wrong horse", Some(stored)).await);
        assert!(!verify("correct horse", None).await);
    }

    /// argon2 0.5.3 が既定のパラメータで作った PHC 文字列。更新後も照合できること。
    #[tokio::test]
    async fn a_hash_from_argon2_0_5_still_matches() {
        let passwords = Passwords::new().unwrap();
        let stored = "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHRzYWx0c2FsdA$AdweBLwcflnNX2HVW8i1Mtu7frrn4Ki7h/rYSGuU7Is";
        assert!(
            passwords
                .verify("correct horse".into(), Some(stored.into()))
                .await
                .unwrap()
        );
        assert!(
            !passwords
                .verify("wrong horse".into(), Some(stored.into()))
                .await
                .unwrap()
        );
    }
}
