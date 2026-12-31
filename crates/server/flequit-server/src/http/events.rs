//! 更新の通知（Server-Sent Events）
//!
//! 流すのは「同期する合図」だけで、中身は運ばない。流す直前にセッションを確かめ直すので、サインアウトした端末や
//! 失効した端末には流れない。
//!
//! 設計: `docs/ja/develop/design/data/server-events.md`

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderName, header};
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use flequit_sync::Principal;
use flequit_sync::api::CHANGED_EVENT;
use futures_util::stream;
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

use super::App;
use super::auth::Watcher;
use super::error::ApiError;
use crate::store::{Notice, Notices, Session, Store, StoreError, Topic};

/// 途中の機器に切られないよう、空のコメントを送る間隔
const KEEP_ALIVE: Duration = Duration::from_secs(25);

/// 同時につなげる数。1 つがファイル記述子を 1 つ使い、よくある上限（1024）に普通の要求の分を残す
const LIMIT: usize = 800;

/// つながりが多すぎるときに、待ってもらう時間
const RETRY_AFTER: Duration = Duration::from_secs(5 * 60);

/// 開いているつながり。セッションごとに 1 本
pub struct Connections {
    state: Mutex<Open>,
    limit: usize,
}

#[derive(Default)]
struct Open {
    by_session: HashMap<Uuid, Connection>,
    is_closing: bool,
}

struct Connection {
    account: Uuid,
    principal: Option<Principal>,
    is_approved: bool,
    /// 送り待ちは 1 つだけ。合図は 1 つでも 10 個でも同じ意味
    wake: mpsc::Sender<()>,
}

impl Connection {
    fn wake(&self) {
        let _ = self.wake.try_send(());
    }
}

impl Default for Connections {
    fn default() -> Self {
        Self::with_limit(LIMIT)
    }
}

impl Connections {
    fn with_limit(limit: usize) -> Self {
        Self {
            state: Mutex::default(),
            limit,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Open> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// つながりを加える。同じセッションの前のものは終わる。いっぱいか、止めるところなら `None`
    fn open(self: &Arc<Self>, session: &Session) -> Option<Opened> {
        let (wake, woken) = mpsc::channel(1);
        let mut open = self.lock();
        let is_full =
            open.by_session.len() >= self.limit && !open.by_session.contains_key(&session.id);
        if open.is_closing || is_full {
            return None;
        }
        open.by_session.insert(
            session.id,
            Connection {
                account: session.account,
                principal: session.principal,
                is_approved: session.is_approved,
                wake: wake.clone(),
            },
        );
        Some(Opened {
            connections: Arc::clone(self),
            session: session.id,
            wake: wake.downgrade(),
            woken,
        })
    }

    fn close_all(&self) {
        let mut open = self.lock();
        open.is_closing = true;
        open.by_session.clear();
    }

    async fn pass_on(&self, store: &Store, notice: &Notice) {
        if self.lock().by_session.is_empty() {
            return;
        }
        let readers: HashSet<Principal> = match &notice.topic {
            Topic::Space(space) => match store.readers(*space).await {
                Ok(readers) => readers.into_iter().collect(),
                Err(error) => {
                    // 端末は定期確認で追い付く
                    tracing::warn!(%error, "cannot tell who reads a space");
                    return;
                }
            },
            _ => HashSet::new(),
        };
        for (session, connection) in &self.lock().by_session {
            let is_concerned = match &notice.topic {
                Topic::Space(_) => {
                    connection.is_approved
                        && connection.principal.is_some_and(|p| readers.contains(&p))
                }
                Topic::Person(person) => connection.principal == Some(*person),
                Topic::Account(account) => connection.account == *account,
                Topic::Everyone => true,
            };
            if is_concerned && notice.except != Some(*session) {
                connection.wake();
            }
        }
    }
}

/// 知らせを、関わる端末のつながりへ配り続ける。サーバを止めるときに、すべて閉じて終わる
///
/// `relay` はほかのサーバの知らせを `notices` に足す（[`Store::relay_notices`]）。
pub async fn deliver(
    connections: Arc<Connections>,
    store: Store,
    mut notices: Notices,
    relay: impl Future<Output = ()> + Send,
) {
    let pass_on = async {
        while let Some(notice) = notices.next().await {
            connections.pass_on(&store, &notice).await;
        }
    };
    let relay = async {
        relay.await;
        // ほかのサーバが無い。自分の知らせだけを配る
        std::future::pending::<()>().await;
    };
    tokio::select! {
        () = pass_on => {}
        () = relay => {}
    }
    connections.close_all();
}

/// 開いているつながり 1 本。捨てると一覧から外れる
struct Opened {
    connections: Arc<Connections>,
    session: Uuid,
    wake: mpsc::WeakSender<()>,
    woken: mpsc::Receiver<()>,
}

impl Drop for Opened {
    fn drop(&mut self) {
        let mut open = self.connections.lock();
        // 後からつないだものに入れ替わっていれば、それは残す
        let is_mine = open.by_session.get(&self.session).is_some_and(|current| {
            self.wake
                .upgrade()
                .is_some_and(|wake| wake.same_channel(&current.wake))
        });
        if is_mine {
            open.by_session.remove(&self.session);
        }
    }
}

struct Listening {
    store: Store,
    session: Session,
    opened: Opened,
    /// アクセストークンの期限
    until: Instant,
    has_started: bool,
}

impl Listening {
    /// つないだときと同じ端末のままか。承認や失効があれば閉じ、端末につなぎ直してもらう
    async fn is_still_valid(&self) -> Result<bool, StoreError> {
        let now = self.store.session(self.session.id).await?;
        Ok(now.is_some_and(|now| {
            now.principal == self.session.principal && now.is_approved == self.session.is_approved
        }))
    }

    async fn next(mut self) -> Option<(Result<Event, Infallible>, Self)> {
        let event = if self.has_started {
            timeout_at(self.until, self.opened.woken.recv())
                .await
                .ok()??;
            Event::default().event(CHANGED_EVENT).data("{}")
        } else {
            // 端末は、これが届いて初めて通知が通ると分かる
            Event::default().comment("ready")
        };
        match self.is_still_valid().await {
            Ok(true) => {}
            Ok(false) => return None,
            Err(error) => {
                tracing::warn!(%error, "cannot check a session");
                return None;
            }
        }
        self.has_started = true;
        Some((Ok(event), self))
    }
}

pub async fn events(
    State(App(app)): State<App>,
    Watcher { session, lifetime }: Watcher,
) -> Result<impl IntoResponse, ApiError> {
    let opened = app
        .connections
        .open(&session)
        .ok_or_else(|| ApiError::unavailable(RETRY_AFTER))?;
    let listening = Listening {
        store: app.store.clone(),
        session,
        opened,
        until: Instant::now() + lifetime,
        has_started: false,
    };
    let events = Sse::new(stream::unfold(listening, Listening::next))
        .keep_alive(KeepAlive::new().interval(KEEP_ALIVE));
    Ok((
        [
            // axum が付ける `no-cache` では、中継が写しを持てる
            (header::CACHE_CONTROL, "no-store"),
            // nginx に、ためずに流させる
            (HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        events,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> Session {
        Session {
            id: Uuid::new_v4(),
            account: Uuid::new_v4(),
            device_id: Uuid::new_v4(),
            principal: None,
            device_key: None,
            is_browser: false,
            is_approved: false,
        }
    }

    #[tokio::test]
    async fn a_session_has_one_connection() {
        let connections = Arc::new(Connections::with_limit(1));
        let ann = session();
        let mut first = connections.open(&ann).unwrap();
        assert!(connections.open(&session()).is_none(), "full");

        let second = connections.open(&ann).unwrap();
        assert_eq!(first.woken.recv().await, None, "the earlier one ends");
        drop(first);
        assert_eq!(connections.lock().by_session.len(), 1);
        drop(second);
        assert!(connections.open(&session()).is_some());
    }

    #[tokio::test]
    async fn signals_do_not_pile_up() {
        let connections = Arc::new(Connections::default());
        let ann = session();
        let mut opened = connections.open(&ann).unwrap();
        for _ in 0..10 {
            connections.lock().by_session[&ann.id].wake();
        }
        assert_eq!(opened.woken.recv().await, Some(()));
        assert!(opened.woken.try_recv().is_err());
    }
}
