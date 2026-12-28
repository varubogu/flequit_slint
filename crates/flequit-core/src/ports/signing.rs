//! 変更の署名のための口
//!
//! 鍵の生成と署名の暗号処理はインフラ層が持ち、秘密鍵を置く OS の資格情報ストアは
//! UI 層が `flequit-platform` をつないで渡す。core はどちらも直接は触らない。
//!
//! 設計: `docs/ja/develop/design/data/authentication.md`（署名によるなりすまし防止）、
//! `docs/ja/develop/design/data/change-signatures.md`

use flequit_model::types::id_types::{DeviceId, UserId};
use flequit_types::errors::repository_error::RepositoryError;

/// 秘密を置く場所（OS の資格情報ストア）。平文のファイルで代わりをしてはならない
pub trait SecretStore: Send + Sync {
    fn read_secret(&self, name: &str) -> Result<Option<Vec<u8>>, String>;
    fn write_secret(&self, name: &str, secret: &[u8]) -> Result<(), String>;
    /// 無ければ何もせず成功する
    fn delete_secret(&self, name: &str) -> Result<(), String>;
}

/// ②の署名の鍵を作った結果
#[derive(Debug, Clone)]
pub struct NewSigningIdentity {
    /// ②の指紋の元: 鍵の連鎖の起点（復旧鍵の鍵 ID、16 進）
    pub root: String,
    /// 鍵の一覧の項目（JSON）。起点、この端末の鍵の追加、この端末と復旧用の受け取り鍵
    pub entries: Vec<String>,
    /// 人が見比べる指紋
    pub fingerprint: String,
    /// 復旧鍵。1 度だけ利用者に見せ、端末には残さない
    pub recovery_code: String,
    /// この端末の鍵の公開鍵（16 進）
    pub device_public_key: String,
}

/// 署名の鍵を作り、端末鍵で変更への署名を始める
pub trait SigningPort: Send + Sync {
    /// 復旧鍵とこの端末の鍵を作り、端末の秘密鍵を `store` に置く。復旧鍵の秘密は返すだけで保存しない
    fn create_signing_identity<S: SecretStore>(
        &self,
        user_id: &UserId,
        device_id: &DeviceId,
        store: &S,
    ) -> Result<NewSigningIdentity, RepositoryError>;

    /// `store` にこの端末の鍵があれば、同期キューのワーカーが反映した変更への署名を始める。
    /// 鍵が無いか、署名する文書を持たない構成なら `false`
    fn activate_device_key<S: SecretStore>(
        &self,
        device_id: &DeviceId,
        store: &S,
    ) -> Result<bool, RepositoryError>;

    /// 起点（16 進の鍵 ID）を人が見比べる指紋にする。形が正しくなければ `None`
    fn fingerprint(&self, root: &str) -> Option<String>;

    /// 参加する端末の鍵を作り、`store` に置いて公開鍵（16 進）を返す。起点は作らない
    fn create_device_key<S: SecretStore>(
        &self,
        device_id: &DeviceId,
        store: &S,
    ) -> Result<String, RepositoryError>;

    /// この端末の鍵（有効にしたもの）で、`public_key` の端末鍵の追加に署名した項目（JSON）
    fn approve_device_key(
        &self,
        user_id: &UserId,
        public_key: &str,
    ) -> Result<String, RepositoryError>;

    /// この端末の鍵で、サーバの鍵 `public_key` が代わりに署名するのを認める項目（JSON）
    fn approve_server_key(
        &self,
        user_id: &UserId,
        public_key: &str,
    ) -> Result<String, RepositoryError>;

    /// 復旧鍵で、`public_key` の端末鍵の追加に署名した項目（JSON）。復旧鍵が起点と合わなければエラー
    fn approve_with_recovery(
        &self,
        user_id: &UserId,
        root: &str,
        recovery_code: &str,
        public_key: &str,
    ) -> Result<String, RepositoryError>;

    /// `device_id` の端末が、置き場の鍵を受け取る公開鍵に署名した項目（JSON）。秘密の方は `store` に置き、
    /// 何度呼んでも同じ項目になる。この端末の端末鍵が `store` に無ければ `None`
    fn receive_key_entry<S: SecretStore>(
        &self,
        user_id: &UserId,
        device_id: &DeviceId,
        store: &S,
    ) -> Result<Option<String>, RepositoryError>;

    /// 復旧鍵から作る受け取り鍵の公開鍵に、復旧鍵で署名した項目（JSON）
    fn recovery_receive_key_entry(
        &self,
        user_id: &UserId,
        root: &str,
        recovery_code: &str,
    ) -> Result<String, RepositoryError>;

    /// `entry` が、端末鍵 `public_key` の持ち主が公開した受け取り鍵の項目か
    fn is_receive_key_of(&self, user_id: &UserId, public_key: &str, entry: &str) -> bool;

    /// 鍵の一覧に、復旧用の受け取り鍵があるか
    fn has_recovery_receive_key(&self, user_id: &UserId, root: &str, entries: &[String]) -> bool;

    /// この端末の鍵で、`key_id` の鍵の失効に署名した項目（JSON）。失効の境目は手元の記録から決める
    fn revoke_device_key(&self, user_id: &UserId, key_id: &str) -> Result<String, RepositoryError>;

    /// 鍵の一覧の中身（画面に出す）
    fn describe_keys(&self, user_id: &UserId, root: &str, entries: &[String]) -> Vec<DeviceKey>;

    /// 2 台の画面で見比べる確認コード
    fn confirmation_code(&self, root: &str, public_key: &str) -> Option<String>;

    /// 公開鍵（16 進）の鍵 ID（16 進）
    fn key_id_of(&self, public_key: &str) -> Option<String>;
}

/// 鍵の一覧の 1 つ
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceKey {
    pub key_id: String,
    pub fingerprint: String,
    /// `device` / `server` / `recovery`
    pub role: String,
    pub revoked: bool,
    /// この端末の鍵（有効にしているもの）
    pub this_device: bool,
}

/// 端末の受け取り鍵（置き場の鍵を開ける秘密鍵）を資格情報ストアに置く名前
pub fn receive_key_secret_name(device_id: &DeviceId) -> String {
    format!("receive-device-{device_id}")
}

/// 端末の秘密鍵を資格情報ストアに置く名前
pub fn device_key_secret_name(device_id: &DeviceId) -> String {
    format!("signing-device-{device_id}")
}
