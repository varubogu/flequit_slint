//! マシンユーザーアカウント（①）
//!
//! 端末 × OS ユーザーごとに自動で 1 つ作るアカウント。端末の外へは同期せず、
//! 公開用ユーザーアカウント（②、`User`）を登録した記録（[`AccountUser`]）を一覧で持つ。
//! タスクは持たない。
//!
//! 設計: `docs/ja/develop/design/data/authentication.md`

use crate::models::accounts::account_user::AccountUser;
use crate::types::id_types::{AccountId, UserId};
use chrono::{DateTime, Utc};
use partially::Partial;
use serde::{Deserialize, Serialize};

/// マシンユーザーアカウント（①）
///
/// `id` は端末の外へ出さない内部識別子。`users` が登録した②の一覧で、
/// 先頭（`order_index` の小さい順）が既定の②になる。
///
/// `user_id`・`email`・`display_name`・`avatar_url`・`provider`・`provider_id` は
/// ①と②が 1 対 1 だった頃の項目。既存のデータを `users` へ移すために読み、
/// 古い版のアプリが読めるよう既定の②と同じ値を書き続ける。移行が行き渡ったら外す
/// （`plans/plan.md` 5.5）。
#[derive(Debug, Clone, Serialize, Deserialize, Partial)]
#[partially(derive(Debug, Clone, Serialize, Deserialize, Default,))]
pub struct Account {
    /// アカウントの内部識別子（機密、外部公開禁止）
    #[partially(omit)] // IDは更新対象外
    pub id: AccountId,
    /// 公開ユーザー識別子（他者から参照可能、プロジェクト共有用）
    #[partially(omit)] // IDは更新対象外
    pub user_id: UserId,
    /// メールアドレス（プロバイダーによっては取得不可）
    pub email: Option<String>,
    /// プロバイダーから提供される表示名
    pub display_name: Option<String>,
    /// プロフィール画像URL（プロバイダー提供）
    pub avatar_url: Option<String>,
    /// 認証プロバイダー名（"google", "github", "local"等）
    pub provider: String,
    /// プロバイダー側でのユーザーID（OAuth等で使用）
    pub provider_id: Option<String>,
    /// アカウントの有効性フラグ
    pub is_active: bool,
    /// アカウント作成日時
    pub created_at: DateTime<Utc>,
    /// 最終更新日時
    pub updated_at: DateTime<Utc>,
    /// 削除フラグ（論理削除）
    pub deleted: bool,
    /// 最終更新者のユーザーID
    pub updated_by: UserId,
    /// 登録した②の一覧。古いデータには無いため、読み込み時は空になる
    #[serde(default)]
    pub users: Vec<AccountUser>,
}

impl Account {
    /// 既定の②（`order_index` が最も小さい登録）
    pub fn primary_user(&self) -> Option<&AccountUser> {
        self.users.iter().min_by_key(|user| user.order_index)
    }

    /// 登録した②を表示する順に並べたもの
    pub fn users_in_order(&self) -> Vec<&AccountUser> {
        let mut users: Vec<&AccountUser> = self.users.iter().collect();
        users.sort_by_key(|user| user.order_index);
        users
    }
}
