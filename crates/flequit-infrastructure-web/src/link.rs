//! サーバとの送受信
//!
//! 変更を操作の順に送り、変わった文書を取り直す。リポジトリの側からは [`Line`] で頼む。

use std::sync::Arc;
use std::time::Duration;

use flequit_core::facades::server_sync_facades::retry_delay;
use flequit_core::ports::server_sync::{ServerNotices, ServerSyncError, ServerSyncReport};
use flequit_model::types::id_types::ProjectId;
use flequit_platform::runtime::{Instant, sleep};
use flequit_web_api::{
    ApproveBrowser, AskToJoin, DocumentId, JoinRequest, Logins, WaitingBrowsers, WebAccess,
};
use futures_util::StreamExt;
use futures_util::stream;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::state::Shared;
use crate::transport::{Transport, TransportError, TransportNotices};

/// 同時に取りにいく文書の数
const PARALLEL_READS: usize = 4;

/// サーバが組み立てている文書を聞き直す間隔
const PREPARING: Duration = Duration::from_secs(1);

/// 続けて聞き直す回数。その間は変更を送れないので、区切る
const PREPARING_TRIES: usize = 5;

type Reply<T> = oneshot::Sender<Result<T, TransportError>>;

#[derive(Debug)]
pub(crate) enum Command {
    /// 残りを送り、変わったものを取り直す
    Sync(Reply<ServerSyncReport>),
    JoinRequests(Reply<Vec<JoinRequest>>),
    Decline(JoinRequest, Reply<()>),
    AskToJoin(AskToJoin, Reply<()>),
    Withdraw(ProjectId, Reply<()>),
    /// 残りを送ってから、退出する
    Leave(ProjectId, Reply<()>),
    WebAccess(Reply<WebAccess>),
    WaitingBrowsers(Reply<WaitingBrowsers>),
    ApproveBrowser(Uuid, ApproveBrowser, Reply<()>),
    Logins(Reply<Logins>),
    EndLogin(Uuid, Reply<()>),
    /// 残りを送ってから、サインアウトする
    SignOut(Reply<()>),
}

type Listen = Reply<WebNotices>;

/// 通信の側へ頼む口
#[derive(Debug)]
pub(crate) struct Line {
    commands: mpsc::UnboundedSender<Command>,
    listens: mpsc::UnboundedSender<Listen>,
}

#[derive(Debug)]
pub(crate) struct Inbox {
    commands: mpsc::UnboundedReceiver<Command>,
    listens: mpsc::UnboundedReceiver<Listen>,
}

pub(crate) fn line() -> (Line, Inbox) {
    let (commands, received) = mpsc::unbounded_channel();
    let (listens, listening) = mpsc::unbounded_channel();
    let inbox = Inbox {
        commands: received,
        listens: listening,
    };
    (Line { commands, listens }, inbox)
}

impl Line {
    pub async fn ask<T>(
        &self,
        command: impl FnOnce(Reply<T>) -> Command,
    ) -> Result<T, ServerSyncError> {
        let (reply, answer) = oneshot::channel();
        // 送れなければ、`reply` も捨てられて `answer` が終わる
        let _ = self.commands.send(command(reply));
        answered(answer).await
    }

    pub async fn listen(&self) -> Result<WebNotices, ServerSyncError> {
        let (reply, answer) = oneshot::channel();
        let _ = self.listens.send(reply);
        answered(answer).await
    }
}

async fn answered<T>(
    answer: oneshot::Receiver<Result<T, TransportError>>,
) -> Result<T, ServerSyncError> {
    match answer.await {
        Ok(result) => Ok(result?),
        Err(_) => Err(ServerSyncError::Unreachable("the link has ended".into())),
    }
}

/// サーバの合図と、手元の中身が変わったときの合図
#[derive(Debug)]
pub struct WebNotices(mpsc::Receiver<()>);

impl ServerNotices for WebNotices {
    async fn changed(&mut self) -> bool {
        self.0.recv().await.is_some()
    }
}

/// サーバとの送受信。ページを開いている間、[`Self::run`] を動かし続ける
#[derive(Debug)]
pub struct Link<T> {
    exchange: Exchange<T>,
    inbox: Inbox,
}

impl<T: Transport> Link<T> {
    pub(crate) fn new(shared: Arc<Shared>, inbox: Inbox, transport: T) -> Self {
        Self {
            exchange: Exchange { shared, transport },
            inbox,
        }
    }

    /// 読める文書をすべて受け取る。サーバが組み立て終えるまで待つ
    ///
    /// これが済むまで画面を始めない。始めると、まだ届いていないだけのものを、無いとみなして作ってしまう。
    pub async fn load(&self) -> Result<(), TransportError> {
        while !self.exchange.refresh().await? {}
        let shared = &self.exchange.shared;
        shared.with(|state| {
            state.take_report();
            match state.users.contains_key(&state.identity.user_id) {
                true => Ok(()),
                false => Err(TransportError::NotFound),
            }
        })
    }

    /// 送受信を続ける。リポジトリが捨てられると終わる
    pub async fn run(self) {
        let Self { exchange, inbox } = self;
        let Inbox { commands, listens } = inbox;
        tokio::select! {
            () = exchange.serve(commands) => {}
            () = exchange.split_operations() => {}
            () = exchange.listen(listens) => {}
        }
    }
}

#[derive(Debug)]
struct Exchange<T> {
    shared: Arc<Shared>,
    transport: T,
}

impl<T: Transport> Exchange<T> {
    /// 送っている間も、操作の区切りを付ける
    ///
    /// リポジトリは待つことがないので、1 つの操作の変更は、画面の側が次に待つまでに出揃う。ブラウザでは 1 つの
    /// スレッドで動くので、ここへ順番が回ってきたときには、起こした操作は終わっている。
    async fn split_operations(&self) {
        loop {
            self.shared.edited.notified().await;
            self.shared.with(|state| state.close_operation());
            self.shared.ready.notify_one();
        }
    }

    async fn serve(&self, mut commands: mpsc::UnboundedReceiver<Command>) {
        let mut failures = 0;
        let mut retry_at = Instant::now();
        loop {
            let retry = sleep(retry_at.saturating_duration_since(Instant::now()));
            let command = tokio::select! {
                command = commands.recv() => match command {
                    Some(command) => Some(command),
                    None => return,
                },
                () = self.shared.ready.notified(), if failures == 0 => None,
                () = retry, if failures > 0 => None,
            };
            let reply = match command {
                Some(Command::JoinRequests(reply)) => {
                    let asked = self.transport.join_requests().await;
                    let _ = reply.send(asked.map(|asked| asked.requests));
                    continue;
                }
                Some(Command::Decline(request, reply)) => {
                    let _ = reply.send(self.transport.decline(&request).await);
                    continue;
                }
                Some(Command::AskToJoin(request, reply)) => {
                    let _ = reply.send(self.transport.ask_to_join(&request).await);
                    continue;
                }
                Some(Command::Withdraw(id, reply)) => {
                    let _ = reply.send(self.transport.withdraw(id).await);
                    continue;
                }
                Some(Command::Leave(id, reply)) => {
                    let _ = reply.send(self.leave(id).await);
                    continue;
                }
                Some(Command::WebAccess(reply)) => {
                    let _ = reply.send(self.transport.web_access().await);
                    continue;
                }
                Some(Command::WaitingBrowsers(reply)) => {
                    let _ = reply.send(self.transport.waiting_browsers().await);
                    continue;
                }
                Some(Command::ApproveBrowser(id, request, reply)) => {
                    let _ = reply.send(self.transport.approve_browser(id, &request).await);
                    continue;
                }
                Some(Command::Logins(reply)) => {
                    let _ = reply.send(self.transport.logins().await);
                    continue;
                }
                Some(Command::EndLogin(id, reply)) => {
                    let _ = reply.send(self.transport.end_login(id).await);
                    continue;
                }
                Some(Command::SignOut(reply)) => {
                    let _ = reply.send(self.sign_out().await);
                    continue;
                }
                Some(Command::Sync(reply)) => Some(reply),
                None => None,
            };
            let done = self.exchange(reply.is_some() || failures > 0).await;
            match &done {
                Ok(()) => failures = 0,
                Err(error) => {
                    tracing::warn!(%error, "cannot exchange changes with the server");
                    failures += 1;
                    retry_at = Instant::now() + pause(retry_delay(failures, spread()));
                }
            }
            self.shared.with(|state| state.set_online(done.is_ok()));
            match reply {
                Some(reply) => {
                    let report = done.map(|()| self.shared.with(|state| state.take_report()));
                    let _ = reply.send(report);
                }
                None if self.shared.with(|state| state.has_news()) => {
                    self.shared.news.notify_one();
                }
                None => {}
            }
        }
    }

    /// 残りを送ってから、取り直す
    async fn exchange(&self, must_read: bool) -> Result<(), TransportError> {
        self.flush().await?;
        if must_read || self.shared.with(|state| state.is_outdated()) {
            if !self.refresh().await? {
                // 残りは、この間に足された変更を送ってから聞き直す
                self.shared.with(|state| state.note_behind());
                self.shared.ready.notify_one();
            }
            // 取り直す間に足された分
            self.flush().await?;
        }
        Ok(())
    }

    async fn leave(&self, id: ProjectId) -> Result<(), TransportError> {
        self.flush().await?;
        match self.transport.leave(id).await {
            // 応答が届かなかっただけで、もう退出している
            Err(TransportError::NotFound) => Ok(()),
            other => other,
        }
    }

    async fn sign_out(&self) -> Result<(), TransportError> {
        self.flush().await?;
        self.transport.sign_out().await
    }

    async fn flush(&self) -> Result<(), TransportError> {
        while let Some(request) = self.shared.with(|state| state.next_request()) {
            match self.transport.write(&request).await {
                Ok(written) => self
                    .shared
                    .with(|state| state.note_written(&request, written)),
                Err(error) if error.is_final() => {
                    tracing::warn!(%error, "a change was turned down");
                    self.shared
                        .with(|state| state.note_refused(error.to_string()));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// 変わった文書を取り直す。サーバがまだ組み立てているものが残れば `false`
    async fn refresh(&self) -> Result<bool, TransportError> {
        let mut has_settled = false;
        for attempt in 0..PREPARING_TRIES {
            if attempt > 0 {
                sleep(pause(PREPARING)).await;
            }
            let mut list = self.transport.documents().await?;
            if list.is_unsettled && !has_settled {
                has_settled = true;
                match self.transport.settle().await {
                    Ok(()) => list = self.transport.documents().await?,
                    // 読むことはできる。次に取り直すときに、また頼む
                    Err(error) => tracing::warn!(%error, "cannot finish what an approval began"),
                }
            }
            let wanted = self.shared.with(|state| state.wanted(&list));
            let mut reads = stream::iter(wanted)
                .map(|id| async move { (id, self.transport.document(id).await) })
                .buffer_unordered(PARALLEL_READS);
            while let Some((id, document)) = reads.next().await {
                self.take(id, document)?;
            }
            if !list.is_preparing {
                self.shared.with(|state| state.forget_missing(&list));
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn take(
        &self,
        id: DocumentId,
        document: Result<flequit_web_api::Document, TransportError>,
    ) -> Result<(), TransportError> {
        match document {
            Ok(document) => self.shared.with(|state| state.receive(id, document)),
            // 一覧を受け取った後に見せてもらえなくなった。次の一覧には無い
            Err(TransportError::NotFound) => {}
            Err(error) => return Err(error),
        }
        Ok(())
    }

    /// 頼まれるたびに、サーバの合図を受け取り直して中継する
    async fn listen(&self, mut listens: mpsc::UnboundedReceiver<Listen>) {
        let mut next = None;
        loop {
            let reply = match next.take() {
                Some(reply) => reply,
                None => match listens.recv().await {
                    Some(reply) => reply,
                    None => return,
                },
            };
            let mut notices = match self.transport.notices().await {
                Ok(notices) => notices,
                Err(error) => {
                    let _ = reply.send(Err(error));
                    continue;
                }
            };
            // 合図は中身を持たないので、1 つたまっていれば足りる
            let (sender, receiver) = mpsc::channel(1);
            if reply.send(Ok(WebNotices(receiver))).is_err() {
                continue;
            }
            let from_server = async {
                while notices.changed().await {
                    let _ = sender.try_send(());
                }
            };
            // 途中まで受け取った合図を失わないよう、終わるまで捨てずに待つ
            tokio::pin!(from_server);
            loop {
                tokio::select! {
                    again = listens.recv() => {
                        next = again;
                        break;
                    }
                    () = sender.closed() => break,
                    () = &mut from_server => break,
                    () = self.shared.news.notified() => {
                        let _ = sender.try_send(());
                    }
                }
            }
        }
    }
}

/// 待つ長さ。単体テストでは縮める
fn pause(length: Duration) -> Duration {
    if cfg!(test) { length / 100 } else { length }
}

/// 0 から 1 の、ページごとに違う値
fn spread() -> f64 {
    f64::from(Uuid::new_v4().as_fields().0) / f64::from(u32::MAX)
}
