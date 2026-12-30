//! ブラウザでのログイン（認可コード + PKCE）
//!
//! 戻り先は、この端末の中の一時的な待ち受けか、OS がアプリへ渡すアドレス（モバイル）。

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

/// ログイン画面から戻る道
#[derive(Debug)]
enum WayBack {
    Loopback(TcpListener),
    /// `redirect` へのアドレスを OS が受け取り、[`LoginAttempt::accept`] に渡される
    App {
        redirect: Url,
        code: Option<String>,
    },
}

/// 進行中のログイン。破棄すると待ち受けも終わる
#[derive(Debug)]
pub struct LoginAttempt {
    client: Client,
    info: ServerInfo,
    way_back: WayBack,
    verifier: String,
    state: String,
    page: Url,
}

impl LoginAttempt {
    /// ブラウザで開く URL を作る。`redirect` が無ければ、戻り先の待ち受けを始める
    pub async fn start(
        client: Client,
        device_id: Uuid,
        device_name: &str,
        redirect: Option<&str>,
    ) -> Result<Self, RemoteError> {
        let info = client.check_server().await?;
        let (way_back, redirect) = match redirect {
            Some(redirect) => (app_way_back(redirect)?, redirect.to_string()),
            None => listen().await?,
        };
        let verifier = random();
        let state = random();
        let mut page = client.server().join("v1/auth/authorize");
        page.query_pairs_mut()
            .append_pair("redirect_uri", &redirect)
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
            way_back,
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

    /// OS がアプリへ渡したアドレスを受け取る。このログインへの応答でなければ `false` で、次を待つ
    ///
    /// ほかのアプリも同じ宛先のアドレスを開けるので、応答かどうかは `state` で見分ける。
    pub fn accept(&mut self, address: &str) -> bool {
        let WayBack::App { redirect, code } = &mut self.way_back else {
            return false;
        };
        let answer = Url::parse(address)
            .ok()
            .and_then(|address| code_in(&address, redirect, &self.state));
        let is_mine = answer.is_some();
        if is_mine {
            *code = answer;
        }
        is_mine
    }

    /// ブラウザが戻るのを待ち、認可コードをトークンに換える。戻り先がアプリなら、[`Self::accept`] の後に呼ぶ
    pub async fn finish(self) -> Result<Tokens, RemoteError> {
        let code = match self.way_back {
            WayBack::App { code, .. } => {
                code.ok_or_else(|| RemoteError::Unexpected("the browser did not come back".into()))?
            }
            WayBack::Loopback(listener) => {
                tokio::time::timeout(LOGIN_TIMEOUT, wait_for_code(&listener, &self.state))
                    .await
                    .map_err(|_| RemoteError::Unreachable("the login took too long".into()))??
            }
        };
        self.client.redeem_code(&code, &self.verifier).await
    }
}

fn app_way_back(redirect: &str) -> Result<WayBack, RemoteError> {
    let redirect = Url::parse(redirect)
        .map_err(|e| RemoteError::Unexpected(format!("login redirect: {e}")))?;
    Ok(WayBack::App {
        redirect,
        code: None,
    })
}

/// 空いているポートで待ち受けを始める。戻り先の URL も返す
async fn listen() -> Result<(WayBack, String), RemoteError> {
    let failed = |e: std::io::Error| RemoteError::Unreachable(format!("login callback: {e}"));
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(failed)?;
    let port = listener.local_addr().map_err(failed)?.port();
    let redirect = format!("http://127.0.0.1:{port}/callback");
    Ok((WayBack::Loopback(listener), redirect))
}

async fn wait_for_code(listener: &TcpListener, state: &str) -> Result<String, RemoteError> {
    loop {
        let (mut stream, _) = listener
            .accept()
            .await
            .map_err(|e| RemoteError::Unreachable(format!("login callback: {e}")))?;
        let target = tokio::time::timeout(READ_TIMEOUT, request_target(&mut stream))
            .await
            .ok()
            .flatten();
        let code = target.and_then(|target| code_in_target(&target, state));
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

/// 待ち受けへの要求が自分の始めたログインへの応答なら、認可コード
fn code_in_target(target: &str, state: &str) -> Option<String> {
    let redirect = Url::parse("http://127.0.0.1/callback").ok()?;
    code_in(&redirect.join(target).ok()?, &redirect, state)
}

/// `url` が `redirect` へ戻った、自分の始めたログインへの応答なら、認可コード
fn code_in(url: &Url, redirect: &Url, state: &str) -> Option<String> {
    let value = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    let is_redirect = url.scheme() == redirect.scheme() && url.path() == redirect.path();
    (is_redirect && value("state")? == state).then(|| value("code"))?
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
            code_in_target("/callback?code=a%2Bb&state=mine", "mine").as_deref(),
            Some("a+b")
        );
        for target in [
            "/callback?code=x&state=other",
            "/callback?code=x",
            "/callback?state=mine",
            "/favicon.ico",
            "/other?code=x&state=mine",
        ] {
            assert_eq!(code_in_target(target, "mine"), None, "{target}");
        }
    }

    #[test]
    fn the_app_waits_for_the_answer_to_this_login() {
        let redirect = Url::parse("com.varubogu.flequit:/callback").unwrap();
        let read = |address: &str| code_in(&Url::parse(address).unwrap(), &redirect, "mine");
        assert_eq!(
            read("com.varubogu.flequit:/callback?code=a%2Bb&state=mine").as_deref(),
            Some("a+b")
        );
        for address in [
            "com.varubogu.flequit:/callback?code=x&state=other",
            "com.varubogu.flequit:/callback?code=x",
            "com.varubogu.flequit:/callback",
            "com.varubogu.flequit:/other?code=x&state=mine",
            "https://evil.example/callback?code=x&state=mine",
        ] {
            assert_eq!(read(address), None, "{address}");
        }
    }
}
