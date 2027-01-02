//! API の呼び出し。1 つの関数が 1 つの要求にあたる

use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

use flequit_sync::api::{
    AccessLists, AddKeyWraps, Added, AskForApproval, AskToJoin, CalendarFeedSettings,
    CalendarFeedUrl, CalendarFeeds, Challenge, CreateSpace, CreatedSpace, DeviceRequests, Done,
    Failure, Keys, LinkRequest, Me, MemberRequests, ModeChange, ModeChangeStep, NewCalendarFeed,
    PushItems, PushResults, PutAccess, ReceivedItems, RevokeRequest, SYNC_FORMAT, ServerInfo,
    SpaceKeys, Success, SyncStatus, TokenRequest, Tokens,
};
use flequit_sync::{Principal, SpaceId};
use flequit_web_api::{ApproveBrowser, DelegatedKey, Logins, WaitingBrowsers, WebAccess};
use serde::Serialize;
use serde::de::DeserializeOwned;
use ureq::Agent;
use ureq::tls::{TlsConfig, TlsProvider};
use url::{Host, Url};
use uuid::Uuid;

use crate::RemoteError;
use crate::events::{Events, FIRST_SIGN};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// 要求 1 つの全体の上限。大きな荷を遅い回線で送れる長さにする
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// 応答の大きさの上限。サーバは荷 1 つだけなら 8 MiB を超えて返す
const RESPONSE_LIMIT: u64 = 128 * 1024 * 1024;

/// サーバの公開 URL。末尾は必ず `/`
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ServerUrl(Url);

impl ServerUrl {
    /// 利用者が入力した URL。`https://` は省ける
    ///
    /// トークンとタスクが流れるので、暗号化しない `http://` は自分の端末の中（ループバック）だけ認める。
    pub fn parse(input: &str) -> Result<Self, RemoteError> {
        let bad = |why: &str| RemoteError::BadAddress(why.into());
        let input = input.trim();
        let text = if input.contains("://") {
            input.to_string()
        } else {
            format!("https://{input}")
        };
        let mut url = Url::parse(&text).map_err(|e| bad(&e.to_string()))?;
        let is_loopback = match url.host() {
            Some(Host::Domain(name)) => name == "localhost",
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            None => return Err(bad("no host name")),
        };
        if url.scheme() != "https" && !(url.scheme() == "http" && is_loopback) {
            return Err(bad("the address has to start with https://"));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(bad("the address must not contain a user name"));
        }
        url.set_query(None);
        url.set_fragment(None);
        if !url.path().ends_with('/') {
            url.set_path(&format!("{}/", url.path()));
        }
        Ok(Self(url))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    pub(crate) fn join(&self, path: &str) -> Url {
        self.0.join(path).expect("API paths are valid URLs")
    }
}

/// 1 つのサーバへの接続。通信は専用のスレッドで行い、呼び出した側を止めない
#[derive(Clone, Debug)]
pub struct Client {
    agent: Agent,
    server: ServerUrl,
}

enum Method<B> {
    Get,
    Post(B),
    Put(B),
    Delete,
}

type Nothing = ();

impl Client {
    pub fn new(server: ServerUrl) -> Self {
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
            // トークンを付けた要求を、別の場所へ送り直さない
            .max_redirects(0)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_global(Some(REQUEST_TIMEOUT));
        if server.0.scheme() == "http" {
            // ループバック。環境変数のプロキシを通さない
            config = config.proxy(None);
        }
        Self {
            agent: config.build().into(),
            server,
        }
    }

    pub fn server(&self) -> &ServerUrl {
        &self.server
    }

    /// サーバが Flequit のもので、同期の形式の版が合うことを確かめる
    pub async fn check_server(&self) -> Result<ServerInfo, RemoteError> {
        let info: ServerInfo = self.get("v1/server", None).await?;
        if info.sync_format != SYNC_FORMAT {
            return Err(RemoteError::Unexpected(format!(
                "the server uses sync format {}, this app {SYNC_FORMAT}",
                info.sync_format
            )));
        }
        Ok(info)
    }

    pub async fn redeem_code(&self, code: &str, verifier: &str) -> Result<Tokens, RemoteError> {
        self.token(TokenRequest::AuthorizationCode {
            code: code.into(),
            code_verifier: verifier.into(),
        })
        .await
    }

    pub async fn refresh(&self, refresh_token: &str) -> Result<Tokens, RemoteError> {
        self.token(TokenRequest::RefreshToken {
            refresh_token: refresh_token.into(),
        })
        .await
    }

    async fn token(&self, request: TokenRequest) -> Result<Tokens, RemoteError> {
        self.post("v1/auth/token", None, request).await
    }

    pub async fn revoke(&self, refresh_token: &str) -> Result<(), RemoteError> {
        let request = RevokeRequest {
            refresh_token: refresh_token.into(),
        };
        let _: Done = self.post("v1/auth/revoke", None, request).await?;
        Ok(())
    }

    pub async fn challenge(&self, token: &str) -> Result<Challenge, RemoteError> {
        self.post("v1/users/challenge", Some(token), Done {}).await
    }

    pub async fn link(&self, token: &str, request: LinkRequest) -> Result<Me, RemoteError> {
        self.post("v1/users/link", Some(token), request).await
    }

    pub async fn me(&self, token: &str) -> Result<Me, RemoteError> {
        self.get("v1/users/me", Some(token)).await
    }

    pub async fn keys(&self, token: &str) -> Result<Keys, RemoteError> {
        self.get("v1/users/me/keys", Some(token)).await
    }

    pub async fn add_keys(&self, token: &str, keys: Keys) -> Result<Added, RemoteError> {
        self.post("v1/users/me/keys", Some(token), keys).await
    }

    pub async fn request_approval(
        &self,
        token: &str,
        request: AskForApproval,
    ) -> Result<(), RemoteError> {
        let _: Done = self
            .post("v1/device-requests", Some(token), request)
            .await?;
        Ok(())
    }

    pub async fn device_requests(&self, token: &str) -> Result<DeviceRequests, RemoteError> {
        self.get("v1/device-requests", Some(token)).await
    }

    pub async fn remove_device_request(&self, token: &str, id: Uuid) -> Result<(), RemoteError> {
        self.delete(&format!("v1/device-requests/{id}"), token)
            .await
    }

    pub async fn status(&self, token: &str) -> Result<SyncStatus, RemoteError> {
        self.post("v1/sync/status", Some(token), Done {}).await
    }

    /// 更新の通知を開く
    pub async fn events(&self, token: &str) -> Result<Events, RemoteError> {
        let url = self.server.join("v1/sync/events");
        Events::open(
            self.agent.clone(),
            url,
            format!("Bearer {token}"),
            FIRST_SIGN,
        )
        .await
    }

    pub async fn create_space(
        &self,
        token: &str,
        request: CreateSpace,
    ) -> Result<CreatedSpace, RemoteError> {
        self.post("v1/spaces", Some(token), request).await
    }

    pub async fn delete_space(&self, token: &str, space: SpaceId) -> Result<(), RemoteError> {
        self.delete(&format!("v1/spaces/{}", space.0), token).await
    }

    pub async fn access_lists(
        &self,
        token: &str,
        space: SpaceId,
        from: u64,
    ) -> Result<AccessLists, RemoteError> {
        let path = format!("v1/spaces/{}/access?from={from}", space.0);
        self.get(&path, Some(token)).await
    }

    pub async fn put_access(
        &self,
        token: &str,
        space: SpaceId,
        request: PutAccess,
    ) -> Result<(), RemoteError> {
        let path = format!("v1/spaces/{}/access", space.0);
        let _: Done = self.post(&path, Some(token), request).await?;
        Ok(())
    }

    pub async fn space_keys(&self, token: &str, space: SpaceId) -> Result<SpaceKeys, RemoteError> {
        let path = format!("v1/spaces/{}/key-wraps", space.0);
        self.get(&path, Some(token)).await
    }

    pub async fn add_key_wraps(
        &self,
        token: &str,
        space: SpaceId,
        request: AddKeyWraps,
    ) -> Result<(), RemoteError> {
        let path = format!("v1/spaces/{}/key-wraps", space.0);
        let _: Done = self.post(&path, Some(token), request).await?;
        Ok(())
    }

    pub async fn items(
        &self,
        token: &str,
        space: SpaceId,
        after: u64,
    ) -> Result<ReceivedItems, RemoteError> {
        let path = format!("v1/spaces/{}/items?after={after}", space.0);
        self.get(&path, Some(token)).await
    }

    pub async fn push(
        &self,
        token: &str,
        space: SpaceId,
        items: PushItems,
    ) -> Result<PushResults, RemoteError> {
        let path = format!("v1/spaces/{}/items", space.0);
        self.post(&path, Some(token), items).await
    }

    pub async fn mode_change(
        &self,
        token: &str,
        space: SpaceId,
    ) -> Result<ModeChange, RemoteError> {
        let path = format!("v1/spaces/{}/mode-change", space.0);
        self.get(&path, Some(token)).await
    }

    pub async fn change_mode(
        &self,
        token: &str,
        space: SpaceId,
        step: ModeChangeStep,
    ) -> Result<(), RemoteError> {
        let path = format!("v1/spaces/{}/mode-change", space.0);
        let _: Done = self.post(&path, Some(token), step).await?;
        Ok(())
    }

    /// 退出する。`items` は退出の変更まで
    pub async fn leave(
        &self,
        token: &str,
        space: SpaceId,
        items: PushItems,
    ) -> Result<(), RemoteError> {
        let path = format!("v1/spaces/{}/leave", space.0);
        let _: Done = self.post(&path, Some(token), items).await?;
        Ok(())
    }

    pub async fn ask_to_join(
        &self,
        token: &str,
        space: SpaceId,
        request: AskToJoin,
    ) -> Result<(), RemoteError> {
        let path = format!("v1/spaces/{}/member-requests", space.0);
        let _: Done = self.post(&path, Some(token), request).await?;
        Ok(())
    }

    pub async fn member_requests(
        &self,
        token: &str,
        space: SpaceId,
    ) -> Result<MemberRequests, RemoteError> {
        let path = format!("v1/spaces/{}/member-requests", space.0);
        self.get(&path, Some(token)).await
    }

    pub async fn remove_member_request(
        &self,
        token: &str,
        space: SpaceId,
        requester: &Principal,
    ) -> Result<(), RemoteError> {
        let path = format!(
            "v1/spaces/{}/member-requests/{}/{}",
            space.0,
            requester.user,
            requester.root.to_hex()
        );
        self.delete(&path, token).await
    }

    /// 共有している相手か、参加を頼んだ（頼まれた）相手の鍵の一覧
    pub async fn keys_of(&self, token: &str, person: &Principal) -> Result<Keys, RemoteError> {
        self.get(&keys_path(person), Some(token)).await
    }

    pub async fn add_keys_of(
        &self,
        token: &str,
        person: &Principal,
        keys: Keys,
    ) -> Result<Added, RemoteError> {
        self.post(&keys_path(person), Some(token), keys).await
    }

    pub async fn calendar_feeds(&self, token: &str) -> Result<CalendarFeeds, RemoteError> {
        self.get("v1/calendar-feeds", Some(token)).await
    }

    pub async fn create_calendar_feed(
        &self,
        token: &str,
        settings: CalendarFeedSettings,
    ) -> Result<NewCalendarFeed, RemoteError> {
        self.post("v1/calendar-feeds", Some(token), settings).await
    }

    pub async fn change_calendar_feed(
        &self,
        token: &str,
        id: Uuid,
        settings: CalendarFeedSettings,
    ) -> Result<(), RemoteError> {
        let path = format!("v1/calendar-feeds/{id}");
        let _: Done = self.call(Method::Put(settings), &path, Some(token)).await?;
        Ok(())
    }

    pub async fn rotate_calendar_feed(
        &self,
        token: &str,
        id: Uuid,
    ) -> Result<CalendarFeedUrl, RemoteError> {
        let path = format!("v1/calendar-feeds/{id}/rotate");
        self.post(&path, Some(token), Done {}).await
    }

    pub async fn delete_calendar_feed(&self, token: &str, id: Uuid) -> Result<(), RemoteError> {
        self.delete(&format!("v1/calendar-feeds/{id}"), token).await
    }

    /// ブラウザの画面が無いサーバは「無い」と答える
    pub async fn web_access(&self, token: &str) -> Result<WebAccess, RemoteError> {
        self.get("v1/web/access", Some(token)).await
    }

    pub async fn make_web_key(&self, token: &str) -> Result<DelegatedKey, RemoteError> {
        self.post("v1/web/key", Some(token), ()).await
    }

    pub async fn waiting_browsers(&self, token: &str) -> Result<WaitingBrowsers, RemoteError> {
        self.get("v1/web/browsers", Some(token)).await
    }

    pub async fn approve_browser(
        &self,
        token: &str,
        id: Uuid,
        confirmation_code: String,
    ) -> Result<(), RemoteError> {
        let path = format!("v1/web/browsers/{id}/approve");
        let request = ApproveBrowser { confirmation_code };
        let _: Done = self.post(&path, Some(token), request).await?;
        Ok(())
    }

    pub async fn sessions(&self, token: &str) -> Result<Logins, RemoteError> {
        self.get("v1/auth/sessions", Some(token)).await
    }

    pub async fn end_session(&self, token: &str, id: Uuid) -> Result<(), RemoteError> {
        self.delete(&format!("v1/auth/sessions/{id}"), token).await
    }

    async fn get<T: DeserializeOwned + Send + 'static>(
        &self,
        path: &str,
        token: Option<&str>,
    ) -> Result<T, RemoteError> {
        self.call::<Nothing, T>(Method::Get, path, token).await
    }

    async fn post<B: Serialize + Send + 'static, T: DeserializeOwned + Send + 'static>(
        &self,
        path: &str,
        token: Option<&str>,
        body: B,
    ) -> Result<T, RemoteError> {
        self.call(Method::Post(body), path, token).await
    }

    async fn delete(&self, path: &str, token: &str) -> Result<(), RemoteError> {
        let _: Done = self
            .call::<Nothing, _>(Method::Delete, path, Some(token))
            .await?;
        Ok(())
    }

    async fn call<B: Serialize + Send + 'static, T: DeserializeOwned + Send + 'static>(
        &self,
        method: Method<B>,
        path: &str,
        token: Option<&str>,
    ) -> Result<T, RemoteError> {
        let agent = self.agent.clone();
        let url = self.server.join(path);
        let authorization = token.map(|token| format!("Bearer {token}"));
        tokio::task::spawn_blocking(move || send(&agent, method, &url, authorization.as_deref()))
            .await
            .map_err(|e| RemoteError::Unreachable(e.to_string()))?
    }
}

fn keys_path(person: &Principal) -> String {
    format!("v1/users/{}/{}/keys", person.user, person.root.to_hex())
}

fn send<B: Serialize, T: DeserializeOwned>(
    agent: &Agent,
    method: Method<B>,
    url: &Url,
    authorization: Option<&str>,
) -> Result<T, RemoteError> {
    let url = url.as_str();
    let response = match method {
        Method::Get => with_token(agent.get(url), authorization).call(),
        Method::Delete => with_token(agent.delete(url), authorization).call(),
        Method::Post(body) => with_token(agent.post(url), authorization)
            .content_type("application/json")
            .send(&json(&body)?[..]),
        Method::Put(body) => with_token(agent.put(url), authorization)
            .content_type("application/json")
            .send(&json(&body)?[..]),
    };
    let mut response = response.map_err(|e| RemoteError::Unreachable(e.to_string()))?;
    let status = response.status().as_u16();
    let mut text = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(RESPONSE_LIMIT)
        .read_to_end(&mut text)
        .map_err(|e| RemoteError::Unreachable(e.to_string()))?;
    if status == 200 {
        return serde_json::from_slice::<Success<T>>(&text)
            .map(|success| success.data)
            .map_err(|e| RemoteError::Unexpected(e.to_string()));
    }
    Err(failure(status, &text))
}

fn json(body: &impl Serialize) -> Result<Vec<u8>, RemoteError> {
    serde_json::to_vec(body).map_err(|e| RemoteError::Unexpected(format!("request: {e}")))
}

fn with_token<B>(
    request: ureq::RequestBuilder<B>,
    authorization: Option<&str>,
) -> ureq::RequestBuilder<B> {
    match authorization {
        Some(value) => request.header("Authorization", value),
        None => request,
    }
}

pub(crate) fn failure(status: u16, text: &[u8]) -> RemoteError {
    // 混んでいるときの応答も含めて、後でやり直せるもの
    if status >= 500 || status == 429 || status == 408 {
        return RemoteError::Unreachable(format!("HTTP {status}"));
    }
    let Ok(failure) = serde_json::from_slice::<Failure>(text) else {
        return RemoteError::Unexpected(format!("HTTP {status}"));
    };
    match failure.error.code.as_str() {
        "AUTH_001" | "AUTH_002" | "AUTH_003" => RemoteError::LoginRequired,
        "AUTH_004" => RemoteError::NotApproved,
        _ => RemoteError::Refused {
            code: failure.error.code,
            message: failure.error.message,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_completed_and_kept_encrypted() {
        for (input, expected) in [
            ("sync.example", "https://sync.example/"),
            (
                " https://sync.example/flequit ",
                "https://sync.example/flequit/",
            ),
            ("http://127.0.0.1:8080", "http://127.0.0.1:8080/"),
            ("http://[::1]:8080", "http://[::1]:8080/"),
            ("https://sync.example/?a=1#b", "https://sync.example/"),
        ] {
            assert_eq!(ServerUrl::parse(input).unwrap().as_str(), expected);
        }
        for input in [
            "",
            "http://sync.example",
            "http://localhost.example",
            "ftp://sync.example",
            "https://user:password@sync.example",
        ] {
            assert!(ServerUrl::parse(input).is_err(), "{input}");
        }
    }

    #[test]
    fn api_paths_stay_under_the_address() {
        let server = ServerUrl::parse("https://example.com/flequit").unwrap();
        assert_eq!(
            server.join("v1/server").as_str(),
            "https://example.com/flequit/v1/server"
        );
    }

    #[test]
    fn failures_say_what_to_do_next() {
        let body = |code: &str| serde_json::to_vec(&Failure::new(code, "why")).unwrap();
        assert_eq!(failure(401, &body("AUTH_003")), RemoteError::LoginRequired);
        assert_eq!(failure(403, &body("AUTH_004")), RemoteError::NotApproved);
        assert!(matches!(
            failure(500, &body("GENERAL_001")),
            RemoteError::Unreachable(_)
        ));
        assert!(matches!(
            failure(409, &body("SYNC_007")),
            RemoteError::Refused { .. }
        ));
        assert!(matches!(
            failure(404, b"<html>"),
            RemoteError::Unexpected(_)
        ));
    }
}
