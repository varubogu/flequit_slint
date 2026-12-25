//! ブラウザでのログイン（認可コード + PKCE）。戻り先はこの端末の中の一時的な待ち受け

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flequit_sync::api::{ServerInfo, Tokens};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use url::Url;
use uuid::Uuid;

use crate::{Client, RemoteError};

/// ログイン画面を開いてから戻るまで待つ長さ
const LOGIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// 戻り先への要求 1 つを読む長さ
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const HEAD_LIMIT: usize = 16 * 1024;

/// 進行中のログイン。破棄すると待ち受けも終わる
#[derive(Debug)]
pub struct LoginAttempt {
    client: Client,
    info: ServerInfo,
    listener: TcpListener,
    verifier: String,
    state: String,
    page: Url,
}

impl LoginAttempt {
    /// 戻り先の待ち受けを始め、ブラウザで開く URL を作る
    pub async fn start(
        client: Client,
        device_id: Uuid,
        device_name: &str,
    ) -> Result<Self, RemoteError> {
        let info = client.check_server().await?;
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|e| RemoteError::Unreachable(format!("login callback: {e}")))?;
        let port = listener
            .local_addr()
            .map_err(|e| RemoteError::Unreachable(format!("login callback: {e}")))?
            .port();
        let verifier = random();
        let state = random();
        let mut page = client.server().join("v1/auth/authorize");
        page.query_pairs_mut()
            .append_pair("redirect_uri", &format!("http://127.0.0.1:{port}/callback"))
            .append_pair("state", &state)
            .append_pair(
                "code_challenge",
                &URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier)),
            )
            .append_pair("code_challenge_method", "S256")
            .append_pair("device_id", &device_id.to_string())
            .append_pair("device_name", device_name);
        Ok(Self {
            client,
            info,
            listener,
            verifier,
            state,
            page,
        })
    }

    /// ログインする先のサーバ
    pub fn server_info(&self) -> &ServerInfo {
        &self.info
    }

    /// ブラウザで開く URL
    pub fn page(&self) -> &str {
        self.page.as_str()
    }

    /// ブラウザが戻るのを待ち、認可コードをトークンに換える
    pub async fn finish(self) -> Result<Tokens, RemoteError> {
        let code = tokio::time::timeout(LOGIN_TIMEOUT, self.wait_for_code())
            .await
            .map_err(|_| RemoteError::Unreachable("the login took too long".into()))??;
        self.client.redeem_code(&code, &self.verifier).await
    }

    async fn wait_for_code(&self) -> Result<String, RemoteError> {
        loop {
            let (mut stream, _) = self
                .listener
                .accept()
                .await
                .map_err(|e| RemoteError::Unreachable(format!("login callback: {e}")))?;
            let target = tokio::time::timeout(READ_TIMEOUT, request_target(&mut stream))
                .await
                .ok()
                .flatten();
            let code = target.and_then(|target| code_in(&target, &self.state));
            // ほかのページや古い画面からの要求では終わらせず、待ち続ける
            let (status, text) = match &code {
                Some(_) => (
                    "200 OK",
                    "Flequit に戻ってください。このページは閉じてかまいません。<br>\
                     Go back to Flequit. You can close this page.",
                ),
                None => ("404 Not Found", "Not found"),
            };
            answer(&mut stream, status, text).await;
            if let Some(code) = code {
                return Ok(code);
            }
        }
    }
}

fn random() -> String {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).expect("the OS provides random bytes");
    URL_SAFE_NO_PAD.encode(bytes)
}

/// `GET /callback?… HTTP/1.1` の、パスと `?` 以降
async fn request_target(stream: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut chunk = [0; 1024];
    while !head.windows(4).any(|end| end == b"\r\n\r\n") {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 || head.len() + read > HEAD_LIMIT {
            return None;
        }
        head.extend_from_slice(&chunk[..read]);
    }
    let head = String::from_utf8(head).ok()?;
    let mut line = head.lines().next()?.split(' ');
    (line.next()? == "GET").then(|| line.next().map(str::to_string))?
}

/// 自分が始めたログインへの応答なら、認可コード
fn code_in(target: &str, state: &str) -> Option<String> {
    let url = Url::parse("http://127.0.0.1").ok()?.join(target).ok()?;
    let value = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    (url.path() == "/callback" && value("state")? == state).then(|| value("code"))?
}

async fn answer(stream: &mut TcpStream, status: &str, text: &str) {
    let page = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>Flequit</title>\
         <meta name=\"color-scheme\" content=\"light dark\">\
         <body style=\"font-family:system-ui;padding:3rem 1rem;text-align:center\"><p>{text}</p>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{page}",
        page.len()
    );
    if let Err(error) = stream.write_all(response.as_bytes()).await {
        tracing::debug!(%error, "the browser left before the answer");
    }
    let _ = stream.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_answer_to_this_login_carries_a_code() {
        assert_eq!(
            code_in("/callback?code=a%2Bb&state=mine", "mine").as_deref(),
            Some("a+b")
        );
        for target in [
            "/callback?code=x&state=other",
            "/callback?code=x",
            "/callback?state=mine",
            "/favicon.ico",
            "/other?code=x&state=mine",
        ] {
            assert_eq!(code_in(target, "mine"), None, "{target}");
        }
    }
}
