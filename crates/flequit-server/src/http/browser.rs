//! ログインを始めたブラウザの目印と、アカウントのページのクッキー

use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::Response;

use super::Shared;
use crate::secret::{random_token, token_hash};
use crate::store::StoreError;

/// ログインを始めたブラウザを見分ける乱数
const LOGIN: &str = "flequit-login";
const LOGIN_LIFETIME: u32 = 10 * 60;

/// アカウントのページを開ける値
pub const ACCOUNT: &str = "flequit-account";

/// 画面を使うログインの、認可コードを換えるための値（PKCE の `code_verifier`）
pub const VERIFIER: &str = "flequit-verifier";

/// 画面を使うブラウザのログインを続ける値
pub const SESSION: &str = "flequit-session";

/// クッキーを、ほかのサイトから来たときにも送るか
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SameSite {
    /// ID プロバイダから戻ってくる移動では送られ、ほかのサイトからの送信では送られない
    Lax,
    /// このサイトの中からの要求でだけ送られる
    Strict,
}

impl SameSite {
    fn as_str(self) -> &'static str {
        match self {
            Self::Lax => "Lax",
            Self::Strict => "Strict",
        }
    }
}

/// ログインを始めたブラウザ。預けるものには [`Browser::mark`] を入れ、戻ってきたときに同じかを確かめる
pub struct Browser(String);

impl Browser {
    /// 目印が無ければ付ける。いくつかのログインを並べて始めても、先のものが使えなくならない
    pub fn starting(app: &Shared, headers: &HeaderMap) -> Self {
        Self::returning(app, headers).unwrap_or_else(|| Self(random_token()))
    }

    pub fn returning(app: &Shared, headers: &HeaderMap) -> Option<Self> {
        read(app, headers, LOGIN)
            .filter(|value| value.len() == 43)
            .map(|value| Self(value.into()))
    }

    /// 預けるものに入れる値。クッキーの値は残さない
    pub fn mark(&self) -> String {
        hex::encode(token_hash(&self.0))
    }

    pub fn remember(&self, app: &Shared, response: &mut Response) -> Result<(), StoreError> {
        write(app, response, LOGIN, &self.0, LOGIN_LIFETIME)
    }
}

/// `__Host-` を付けると、別のサブドメインや暗号化していない接続からは書き換えられない
fn full_name(app: &Shared, name: &str) -> String {
    match app.public_url.scheme() {
        "https" => format!("__Host-{name}"),
        _ => name.into(),
    }
}

pub fn read<'a>(app: &Shared, headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let name = full_name(app, name);
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value)
}

pub fn write(
    app: &Shared,
    response: &mut Response,
    name: &str,
    value: &str,
    lifetime: u32,
) -> Result<(), StoreError> {
    write_for(app, response, name, value, lifetime, SameSite::Lax)
}

pub fn write_for(
    app: &Shared,
    response: &mut Response,
    name: &str,
    value: &str,
    lifetime: u32,
    same_site: SameSite,
) -> Result<(), StoreError> {
    let secure = match app.public_url.scheme() {
        "https" => "; Secure",
        _ => "",
    };
    let cookie = format!(
        "{}={value}; Path=/; Max-Age={lifetime}; HttpOnly; SameSite={}{secure}",
        full_name(app, name),
        same_site.as_str()
    );
    let cookie = HeaderValue::from_str(&cookie)
        .map_err(|error| StoreError::Invalid(format!("cookie: {error}")))?;
    response.headers_mut().append(header::SET_COOKIE, cookie);
    Ok(())
}
