//! 更新の通知（Server-Sent Events）の受け手
//!
//! 設計: `docs/ja/develop/design/data/server-events.md`

use std::io::{BufRead, BufReader, Read};
use std::time::Duration;

use flequit_sync::api::CHANGED_EVENT;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, timeout, timeout_at};
use ureq::Agent;
use url::Url;

use crate::RemoteError;
use crate::client::failure;

/// これだけ何も届かなければ、切れたとみなす。サーバは 25 秒ごとに空のコメントを送る
const SILENCE: Duration = Duration::from_secs(60);

/// つないでから、最初のものが届くまで。途中の機器が応答をためていると届かない
pub(crate) const FIRST_SIGN: Duration = Duration::from_secs(15);

/// 応答が始まるまで
const ANSWER: Duration = Duration::from_secs(30);

/// 1 本のつながりで読む上限。サーバはアクセストークンの期限（15 分）で閉じるので、これより短く済む
const LIMIT: u64 = 4 * 1024 * 1024;

/// 1 本のつながりを開いておく上限。`SILENCE` で見限った後に、読んでいるスレッドが残り続けないようにする
const LONGEST: Duration = Duration::from_secs(20 * 60);

#[derive(Debug)]
enum Line {
    Changed,
    /// 空のコメント等。つながっていることだけが分かる
    Other,
}

/// 開いている通知。捨てると閉じる
#[derive(Debug)]
pub struct Events {
    lines: mpsc::Receiver<Line>,
    heard_at: Instant,
}

impl Events {
    fn new(lines: mpsc::Receiver<Line>) -> Self {
        Self {
            lines,
            heard_at: Instant::now(),
        }
    }

    /// 読み続けるスレッドを始め、通知が実際に通ると分かるまで待つ
    ///
    /// 読んでいる間は止められないので、Tokio のスレッドは使わない（使うと、アプリを終えるときに待たされる）。
    pub(crate) async fn open(
        agent: Agent,
        url: Url,
        authorization: String,
        first_sign: Duration,
    ) -> Result<Self, RemoteError> {
        let unreachable = |why: &str| RemoteError::Unreachable(why.into());
        let (opened, opening) = oneshot::channel();
        let (sender, receiver) = mpsc::channel(16);
        std::thread::Builder::new()
            .name("server-events".into())
            .spawn(move || match connect(&agent, &url, &authorization) {
                Ok(body) => {
                    if opened.send(Ok(())).is_ok() {
                        read(body, &sender);
                    }
                }
                Err(error) => {
                    let _ = opened.send(Err(error));
                }
            })
            .map_err(|e| unreachable(&e.to_string()))?;
        opening
            .await
            .map_err(|_| unreachable("the connection was lost"))??;
        let mut events = Self::new(receiver);
        match timeout(first_sign, events.lines.recv()).await {
            Ok(Some(_)) => Ok(events),
            _ => Err(unreachable("no change notices come through")),
        }
    }

    /// 次の合図を待つ。つながりが終わったら `false`。途中でやめても、届いた合図は失わない
    pub async fn changed(&mut self) -> bool {
        loop {
            // 前に届いたときから数える。短く区切って呼ばれても、見限るまでの時間は延びない
            let line = match timeout_at(self.heard_at + SILENCE, self.lines.recv()).await {
                Ok(Some(line)) => line,
                Ok(None) | Err(_) => return false,
            };
            self.heard_at = Instant::now();
            if matches!(line, Line::Changed) {
                return true;
            }
        }
    }
}

fn connect(
    agent: &Agent,
    url: &Url,
    authorization: &str,
) -> Result<impl Read + use<>, RemoteError> {
    let mut response = agent
        .get(url.as_str())
        .config()
        .timeout_global(Some(LONGEST))
        .timeout_recv_response(Some(ANSWER))
        .build()
        .header("Authorization", authorization)
        .header("Accept", "text/event-stream")
        .call()
        .map_err(|e| RemoteError::Unreachable(e.to_string()))?;
    let status = response.status().as_u16();
    if status != 200 {
        let mut text = Vec::new();
        let _ = response
            .body_mut()
            .as_reader()
            .take(LIMIT)
            .read_to_end(&mut text);
        return Err(failure(status, &text));
    }
    Ok(response.into_body().into_reader())
}

fn read(body: impl Read, sender: &mpsc::Sender<Line>) {
    let changed = format!("event: {CHANGED_EVENT}");
    for line in BufReader::new(body.take(LIMIT)).lines() {
        let line = match line {
            Ok(line) if line == changed => Line::Changed,
            // 空行はイベントの区切り
            Ok(line) if line.is_empty() => continue,
            Ok(_) => Line::Other,
            Err(_) => return,
        };
        // 受け手がいなくなっていれば閉じる
        if sender.blocking_send(line).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    /// 応答を始めるが、中身をためたままにする中継
    #[tokio::test]
    async fn a_relay_that_holds_back_the_stream_does_not_count() {
        let relay = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", relay.local_addr().unwrap());
        let holding = std::thread::spawn(move || {
            let (mut stream, _) = relay.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]).unwrap();
            let head = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
            stream.write_all(head.as_bytes()).unwrap();
            stream
        });
        let agent = Agent::config_builder().proxy(None).build().into();
        let url = url.parse().unwrap();
        let opened = Events::open(agent, url, String::new(), Duration::from_millis(200)).await;
        assert!(matches!(opened, Err(RemoteError::Unreachable(_))));
        drop(holding.join().unwrap());
    }

    #[tokio::test]
    async fn only_signals_are_told() {
        let (sender, receiver) = mpsc::channel(16);
        let mut events = Events::new(receiver);
        let stream = ": ready\n\nevent: changed\ndata: {}\n\nevent: later\ndata: {}\n\n:\n\n\
                      event: changed\ndata: {}\n\n";
        std::thread::spawn(move || read(stream.as_bytes(), &sender));
        assert!(events.changed().await);
        assert!(events.changed().await);
        assert!(!events.changed().await);
    }
}
