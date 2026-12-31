//! ①に②を登録した記録
//!
//! マシンユーザーアカウント（①、`Account`）が、公開用ユーザーアカウント（②、`User`）を
//! どの方法で認証して使うかを表す。①の中に一覧として持ち、端末の外へは同期しない。
//!
//! 設計: `docs/ja/develop/design/data/authentication.md`

use crate::types::id_types::{DeviceId, UserId};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// ②をどう認証するか。②を置く場所で決まる
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    /// 端末内だけの②。認証は①（OS のユーザーログイン）に任せる
    Local,
    /// 同期フォルダの②。誰が読めるかはストレージ側が決める
    CloudStorage,
    /// Flequit のサーバの②。サーバにログインする
    Server,
}

/// ②とサーバのつながり。同じ②を複数のサーバに登録できる
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerLink {
    /// サーバの公開 URL
    pub url: String,
    /// このサーバへ名乗る端末の ID。サーバごとに別の乱数にする。
    /// リフレッシュトークンは、これをキーにして資格情報ストアに置く
    pub device_id: DeviceId,
    /// ログイン方法（`password` 等）。表示用
    pub provider: Option<String>,
    /// 表示用のメールアドレス
    pub email: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// ①に②を登録した記録
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountUser {
    /// 登録した②
    pub user_id: UserId,
    /// 認証方法
    pub auth_method: AuthMethod,
    /// サーバでのログイン方法（`password` / `google` 等）。表示用
    pub provider: Option<String>,
    /// サーバの URL、または同期フォルダの場所
    pub location: Option<String>,
    /// 表示用のメールアドレス
    pub email: Option<String>,
    /// 同期先へ名乗る端末の ID。登録ごとに別の乱数にし、別々の同期先が
    /// 同じ端末だと突き合わせられないようにする
    pub device_id: DeviceId,
    /// 画面で②を並べる順。最も小さいものが既定の②
    pub order_index: i32,
    /// この登録の端末鍵の公開鍵（16 進）。署名の鍵を作るまでは無い
    #[serde(default)]
    pub public_key: Option<String>,
    /// 登録しているサーバ
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub servers: Vec<ServerLink>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl AccountUser {
    /// 端末内だけの②の登録を作る
    pub fn local(user_id: UserId, order_index: i32, now: DateTime<Utc>) -> Self {
        Self {
            user_id,
            auth_method: AuthMethod::Local,
            provider: None,
            location: None,
            email: None,
            device_id: DeviceId::new(),
            order_index,
            public_key: None,
            servers: Vec::new(),
            created_at: now,
            updated_at: now,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_method_is_stored_in_snake_case() {
        assert_eq!(
            serde_json::to_string(&AuthMethod::CloudStorage).unwrap(),
            "\"cloud_storage\""
        );
    }

    #[test]
    fn registrations_saved_before_servers_existed_still_load() {
        let user = AccountUser::local(UserId::new(), 0, Utc::now());
        let saved = serde_json::to_value(&user).unwrap();
        assert!(saved.get("servers").is_none());
        assert_eq!(serde_json::from_value::<AccountUser>(saved).unwrap(), user);
    }

    #[test]
    fn each_registration_gets_its_own_device_id() {
        let now = Utc::now();
        let user = UserId::new();
        assert_ne!(
            AccountUser::local(user, 0, now).device_id,
            AccountUser::local(user, 0, now).device_id
        );
    }
}
