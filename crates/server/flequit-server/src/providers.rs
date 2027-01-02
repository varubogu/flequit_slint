//! 外部の ID プロバイダ（IdP）にとってのクライアント
//!
//! 認可コード + PKCE で、だれがログインしたかだけを確かめる。受け取ったトークンは、確かめたら捨てる。

use std::collections::HashMap;
use std::io::Read;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::Semaphore;
use ureq::tls::{TlsConfig, TlsProvider};
use ureq::typestate::WithBody;
use ureq::{Agent, RequestBuilder};
use url::form_urlencoded::{Serializer, byte_serialize};
use url::{Host, Url};

use crate::store::Identity;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const RESPONSE_LIMIT: u64 = 1024 * 1024;

/// 同時に尋ねる数。IdP が遅いときに、ほかの仕事の分まで使い切らない
const CONCURRENT_REQUESTS: usize = 8;

/// 取り寄せた窓口の場所を使い続ける時間
const METADATA_LIFETIME: Duration = Duration::from_secs(60 * 60);

/// IdP の時計とのずれ
const CLOCK_SKEW: u64 = 60;

/// ログインし直してもらうとき、IdP でのログインがこれより前なら受け付けない
const FRESH_LOGIN: u64 = 5 * 60;

const MAX_SUBJECT: usize = 255;
const MAX_LABEL: usize = 200;

/// 設定した IdP
#[derive(Clone, Debug)]
pub struct Provider {
    /// URL に使う短い名前
    pub name: String,
    /// ボタンに出す名前
    pub label: String,
    pub kind: ProviderKind,
    pub client_id: String,
    pub client_secret: ClientSecret,
    /// この IdP の人は、サーバの登録の設定によらず、招待なしで登録できる
    pub is_open: bool,
}

#[derive(Clone, Debug)]
pub enum ProviderKind {
    /// 発行者。返ってくる `iss` と 1 文字も違わないこと
    Oidc { issuer: String },
    /// OpenID Connect ではログインできないので、API で尋ねる
    GitHub { web: Url, api: Url },
}

impl ProviderKind {
    pub fn github() -> Self {
        let url = |url| Url::parse(url).expect("a constant URL");
        Self::GitHub {
            web: url("https://github.com/"),
            api: url("https://api.github.com/"),
        }
    }
}

/// ログに出さない値
#[derive(Clone)]
pub struct ClientSecret(String);

impl ClientSecret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

impl std::fmt::Debug for ClientSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClientSecret(..)")
    }
}

impl Provider {
    /// 利用者の ID が重ならない範囲。`iss` と同じ
    pub fn issuer(&self) -> &str {
        match &self.kind {
            ProviderKind::Oidc { issuer } => issuer,
            ProviderKind::GitHub { web, .. } => web.as_str().trim_end_matches('/'),
        }
    }
}

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("cannot reach the identity provider: {0}")]
    Unreachable(String),
    /// 設定か、IdP の応答が合わない
    #[error("the identity provider answered in an unexpected way: {0}")]
    Unexpected(String),
    /// コードか ID トークンが正しくない
    #[error("the login at the identity provider is not valid: {0}")]
    Refused(String),
}

fn unexpected(what: impl ToString) -> ProviderError {
    ProviderError::Unexpected(what.to_string())
}

fn refused(what: impl Into<String>) -> ProviderError {
    ProviderError::Refused(what.into())
}

/// 送り出すときに決める値。戻ってきたときに同じものを使う
#[derive(Clone, Copy)]
pub struct Attempt<'a> {
    pub redirect_uri: &'a Url,
    pub verifier: &'a str,
    pub nonce: &'a str,
    /// 直前にログインし直したことを求める
    pub must_be_fresh: bool,
}

/// IdP の窓口（発行者の `/.well-known/openid-configuration`）
#[derive(Clone, Deserialize)]
struct Metadata {
    issuer: String,
    #[serde(deserialize_with = "url")]
    authorization_endpoint: Url,
    #[serde(deserialize_with = "url")]
    token_endpoint: Url,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
}

fn url<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Url, D::Error> {
    let text = String::deserialize(deserializer)?;
    Url::parse(&text).map_err(D::Error::custom)
}

/// 設定したすべての IdP
pub struct Providers {
    providers: Vec<Provider>,
    agent: Agent,
    metadata: Mutex<HashMap<String, (Instant, Metadata)>>,
    requests: Semaphore,
}

impl Providers {
    pub fn new(providers: Vec<Provider>) -> Self {
        // 非推奨の理由は耐量子暗号が無いことだけ。代わりの aws-lc-rs は CMake が要るので使わない
        #[allow(deprecated)]
        let ring = rustls::crypto::ring::default_provider();
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .unversioned_rustls_crypto_provider(Arc::new(ring))
            .build();
        let mut config = Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            // 秘密を付けた要求を、別の場所へ送り直さない
            .max_redirects(0)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_global(Some(REQUEST_TIMEOUT));
        if providers.iter().any(|p| p.issuer().starts_with("http:")) {
            // このコンピュータの IdP。環境変数のプロキシを通さない
            config = config.proxy(None);
        }
        Self {
            providers,
            agent: config.build().into(),
            metadata: Mutex::default(),
            requests: Semaphore::new(CONCURRENT_REQUESTS),
        }
    }

    pub fn all(&self) -> &[Provider] {
        &self.providers
    }

    pub fn named(&self, name: &str) -> Option<&Provider> {
        self.providers.iter().find(|provider| provider.name == name)
    }

    /// ブラウザを送り出す先
    pub async fn authorization_url(
        &self,
        provider: &Provider,
        attempt: Attempt<'_>,
        state: &str,
    ) -> Result<Url, ProviderError> {
        let mut url = match &provider.kind {
            ProviderKind::Oidc { issuer } => self.metadata(issuer).await?.authorization_endpoint,
            ProviderKind::GitHub { web, .. } => join(web, "login/oauth/authorize")?,
        };
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(attempt.verifier));
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &provider.client_id)
            .append_pair("redirect_uri", attempt.redirect_uri.as_str())
            .append_pair("state", state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        if let ProviderKind::Oidc { .. } = provider.kind {
            url.query_pairs_mut()
                .append_pair("scope", "openid email")
                .append_pair("nonce", attempt.nonce);
            if attempt.must_be_fresh {
                url.query_pairs_mut()
                    .append_pair("max_age", &FRESH_LOGIN.to_string());
            }
        }
        Ok(url)
    }

    /// 戻ってきたコードから、だれかを確かめる
    pub async fn identify(
        &self,
        provider: &Provider,
        attempt: Attempt<'_>,
        code: &str,
    ) -> Result<Identity, ProviderError> {
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", attempt.redirect_uri.as_str()),
            ("code_verifier", attempt.verifier),
        ];
        match &provider.kind {
            ProviderKind::Oidc { issuer } => {
                #[derive(Deserialize)]
                struct Tokens {
                    id_token: String,
                }

                let metadata = self.metadata(issuer).await?;
                let client = (&*provider.client_id, &*provider.client_secret.0);
                // 書いてなければ Basic（OpenID Connect Discovery 3）
                let uses_basic = metadata
                    .token_endpoint_auth_methods_supported
                    .is_none_or(|methods| methods.iter().any(|m| m == "client_secret_basic"));
                let mut request = self.token_request(metadata.token_endpoint.as_str());
                if uses_basic {
                    request = request.header("Authorization", basic(client));
                } else {
                    form.extend([("client_id", client.0), ("client_secret", client.1)]);
                }
                let body = encode(&form);
                let tokens: Tokens = self.ask(move || request.send(body)).await?;
                let subject = Expected {
                    issuer,
                    client_id: &provider.client_id,
                    nonce: attempt.nonce,
                    must_be_fresh: attempt.must_be_fresh,
                    now: now(),
                };
                subject.check(&tokens.id_token)
            }
            ProviderKind::GitHub { web, api } => {
                #[derive(Deserialize)]
                struct Tokens {
                    access_token: String,
                }
                #[derive(Deserialize)]
                struct User {
                    id: u64,
                    login: String,
                }

                form.extend([
                    ("client_id", &*provider.client_id),
                    ("client_secret", &*provider.client_secret.0),
                ]);
                let request = self.token_request(join(web, "login/oauth/access_token")?.as_str());
                let body = encode(&form);
                let tokens: Tokens = self.ask(move || request.send(body)).await?;
                let request = self
                    .agent
                    .get(join(api, "user")?.as_str())
                    .header("Accept", "application/vnd.github+json")
                    .header("Authorization", format!("Bearer {}", tokens.access_token));
                let user: User = self.ask(move || request.call()).await?;
                Ok(Identity {
                    issuer: provider.issuer().into(),
                    subject: user.id.to_string(),
                    label: label(&user.login),
                })
            }
        }
    }

    fn token_request(&self, url: &str) -> RequestBuilder<WithBody> {
        self.agent
            .post(url)
            .header("Accept", "application/json")
            .header("Content-Type", "application/x-www-form-urlencoded")
    }

    async fn metadata(&self, issuer: &str) -> Result<Metadata, ProviderError> {
        let lock = || self.metadata.lock().unwrap_or_else(PoisonError::into_inner);
        let known = lock()
            .get(issuer)
            .filter(|(at, _)| at.elapsed() < METADATA_LIFETIME)
            .map(|(_, metadata)| metadata.clone());
        if let Some(metadata) = known {
            return Ok(metadata);
        }
        let place = format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        );
        let request = self.agent.get(place);
        let metadata: Metadata = self.ask(move || request.call()).await?;
        // ほかの発行者の窓口を掴まされない（OpenID Connect Discovery 4.3）
        if metadata.issuer != issuer {
            return Err(unexpected(format!(
                "the issuer is {:?}, not {issuer:?} as configured",
                metadata.issuer
            )));
        }
        for url in [&metadata.authorization_endpoint, &metadata.token_endpoint] {
            if !is_trustworthy(url, issuer.starts_with("http:")) {
                return Err(unexpected(format!("{url} is not https")));
            }
        }
        lock().insert(issuer.into(), (Instant::now(), metadata.clone()));
        Ok(metadata)
    }

    /// 尋ねて、JSON の答えを読む
    async fn ask<T, F>(&self, send: F) -> Result<T, ProviderError>
    where
        T: DeserializeOwned + Send + 'static,
        F: FnOnce() -> Result<ureq::http::Response<ureq::Body>, ureq::Error> + Send + 'static,
    {
        let _permit = self.requests.acquire().await.map_err(unexpected)?;
        tokio::task::spawn_blocking(move || {
            let unreachable = |e: String| ProviderError::Unreachable(e);
            let mut response = send().map_err(|e| unreachable(e.to_string()))?;
            let status = response.status().as_u16();
            let mut text = Vec::new();
            response
                .body_mut()
                .as_reader()
                .take(RESPONSE_LIMIT)
                .read_to_end(&mut text)
                .map_err(|e| unreachable(e.to_string()))?;
            read_answer(status, &text)
        })
        .await
        .map_err(unexpected)?
    }
}

fn read_answer<T: DeserializeOwned>(status: u16, text: &[u8]) -> Result<T, ProviderError> {
    #[derive(Deserialize)]
    struct Failure {
        error: String,
    }

    // GitHub は、失敗も 200 で返す
    if let Ok(failure) = serde_json::from_slice::<Failure>(text) {
        let reason: String = failure.error.chars().take(100).collect();
        return Err(match reason.as_str() {
            "invalid_grant" | "bad_verification_code" => refused(reason),
            _ => unexpected(reason),
        });
    }
    if status != 200 {
        return Err(match status {
            429 | 500.. => ProviderError::Unreachable(format!("HTTP {status}")),
            _ => unexpected(format!("HTTP {status}")),
        });
    }
    serde_json::from_slice(text).map_err(unexpected)
}

/// ID トークンが示すべきもの
struct Expected<'a> {
    issuer: &'a str,
    client_id: &'a str,
    nonce: &'a str,
    must_be_fresh: bool,
    now: u64,
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    sub: String,
    aud: Audience,
    #[serde(default)]
    azp: Option<String>,
    exp: f64,
    #[serde(default)]
    nonce: Option<String>,
    #[serde(default)]
    auth_time: Option<f64>,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    preferred_username: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

impl Expected<'_> {
    /// 署名は確かめない。トークンの窓口から TLS で直接受け取ったものだけを渡すこと
    /// （OpenID Connect Core 3.1.3.7 の 6）
    fn check(&self, id_token: &str) -> Result<Identity, ProviderError> {
        let claims: Claims = id_token
            .split('.')
            .nth(1)
            .and_then(|claims| URL_SAFE_NO_PAD.decode(claims).ok())
            .and_then(|claims| serde_json::from_slice(&claims).ok())
            .ok_or_else(|| unexpected("the ID token cannot be read"))?;
        let is_for_us = match &claims.aud {
            Audience::One(audience) => audience == self.client_id,
            Audience::Many(audiences) => {
                audiences.iter().any(|audience| audience == self.client_id)
                    && (audiences.len() == 1 || claims.azp.is_some())
            }
        };
        let now = self.now as f64;
        let skew = CLOCK_SKEW as f64;
        for (is_right, problem) in [
            (claims.iss == self.issuer, "iss"),
            (is_for_us, "aud"),
            (
                claims.azp.as_deref().is_none_or(|p| p == self.client_id),
                "azp",
            ),
            (claims.exp > now - skew, "exp"),
            (claims.nonce.as_deref() == Some(self.nonce), "nonce"),
            (
                !self.must_be_fresh
                    || claims
                        .auth_time
                        .is_none_or(|at| at > now - FRESH_LOGIN as f64 - skew),
                "auth_time",
            ),
            (
                !claims.sub.is_empty() && claims.sub.len() <= MAX_SUBJECT,
                "sub",
            ),
        ] {
            if !is_right {
                return Err(refused(problem));
            }
        }
        let name = claims
            .email
            .or(claims.preferred_username)
            .unwrap_or_else(|| claims.sub.clone());
        Ok(Identity {
            issuer: claims.iss,
            label: label(&name),
            subject: claims.sub,
        })
    }
}

fn label(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_control())
        .take(MAX_LABEL)
        .collect()
}

/// HTTPS か、`allows_loopback` のときはこのコンピュータの HTTP
pub(crate) fn is_trustworthy(url: &Url, allows_loopback: bool) -> bool {
    match url.scheme() {
        "https" => true,
        "http" => allows_loopback && is_loopback(url),
        _ => false,
    }
}

pub(crate) fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        Some(Host::Domain(name)) => name == "localhost",
        None => false,
    }
}

fn join(base: &Url, path: &str) -> Result<Url, ProviderError> {
    base.join(path).map_err(unexpected)
}

fn encode(form: &[(&str, &str)]) -> Vec<u8> {
    Serializer::new(String::new())
        .extend_pairs(form)
        .finish()
        .into_bytes()
}

/// ID と秘密を、それぞれフォームの形にしてから入れる（RFC 6749 2.3.1）
fn basic((id, secret): (&str, &str)) -> String {
    let part = |value: &str| byte_serialize(value.as_bytes()).collect::<String>();
    format!(
        "Basic {}",
        STANDARD.encode(format!("{}:{}", part(id), part(secret)))
    )
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn check(change: impl FnOnce(&mut Value), must_be_fresh: bool) -> Result<Identity, String> {
        let mut claims = json!({
            "iss": "https://id.example", "sub": "42", "aud": "flequit", "exp": NOW + 60,
            "nonce": "n", "email": "ann@example.com",
        });
        change(&mut claims);
        let expected = Expected {
            issuer: "https://id.example",
            client_id: "flequit",
            nonce: "n",
            must_be_fresh,
            now: NOW,
        };
        let token = format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims.to_string()));
        expected.check(&token).map_err(|error| match error {
            ProviderError::Refused(claim) => claim,
            other => other.to_string(),
        })
    }

    #[test]
    fn an_id_token_for_us_names_the_person() {
        let person = check(|_| {}, false).unwrap();
        assert_eq!(person.subject, "42");
        assert_eq!(person.issuer, "https://id.example");
        assert_eq!(person.label, "ann@example.com");
        let nameless = check(|claims| claims["email"] = Value::Null, false);
        assert_eq!(nameless.unwrap().label, "42");
        let shared = |claims: &mut Value| {
            claims["aud"] = json!(["flequit", "other"]);
            claims["azp"] = json!("flequit");
        };
        assert!(check(shared, false).is_ok());
    }

    #[test]
    fn an_id_token_for_anything_else_is_refused() {
        for (claim, value) in [
            ("iss", json!("https://id.example/")),
            ("aud", json!("other")),
            ("aud", json!([])),
            ("aud", json!(["flequit", "other"])),
            ("azp", json!("other")),
            ("exp", json!(NOW - 61)),
            ("nonce", json!("m")),
            ("nonce", Value::Null),
            ("sub", json!("")),
            ("sub", json!("x".repeat(256))),
        ] {
            let result = check(|claims| claims[claim] = value.clone(), false);
            assert_eq!(result, Err(claim.to_string()), "{value}");
        }
        let old = |claims: &mut Value| claims["auth_time"] = json!(NOW - 3600);
        assert!(check(old, false).is_ok());
        assert_eq!(check(old, true), Err("auth_time".into()));
    }

    #[test]
    fn failures_are_told_apart() {
        let read = |status, text: &str| read_answer::<Value>(status, text.as_bytes());
        assert!(read(200, r#"{"a":1}"#).is_ok());
        assert!(matches!(
            read(200, r#"{"error":"bad_verification_code"}"#),
            Err(ProviderError::Refused(_))
        ));
        assert!(matches!(
            read(401, r#"{"error":"invalid_client"}"#),
            Err(ProviderError::Unexpected(_))
        ));
        assert!(matches!(
            read(503, "busy"),
            Err(ProviderError::Unreachable(_))
        ));
    }

    #[test]
    fn a_secret_is_escaped_and_not_logged() {
        let header = basic(("a:b", "c d"));
        assert_eq!(header, format!("Basic {}", STANDARD.encode("a%3Ab:c+d")));
        let secret = ClientSecret::new("hush");
        assert!(!format!("{secret:?}").contains("hush"));
    }
}
