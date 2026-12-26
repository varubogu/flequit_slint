//! 書き込みがあったことの知らせ
//!
//! 載せるのは宛先だけ。だれに流すかは、受け取ったサーバが今の一覧から決める。SQLite ではサーバは 1 台なので
//! プロセスの中で配り、PostgreSQL では `NOTIFY` で全部のサーバへ配る。
//!
//! 設計: `docs/ja/develop/design/data/server-events.md`

#[cfg(any(test, feature = "postgres"))]
use flequit_infrastructure_automerge::signatures::KeyId;
#[cfg(any(test, feature = "postgres"))]
use flequit_model::types::id_types::UserId;
use flequit_sync::{Principal, SpaceId};
use sea_orm::{
    ConnectionTrait, DatabaseTransaction, DbBackend, Statement, TransactionTrait, Value,
};
use tokio::sync::broadcast;
use uuid::Uuid;

use super::{Store, StoreError};

/// PostgreSQL のチャネル
const CHANNEL: &str = "flequit_changes";

/// 配り終える前にためておく数。あふれたら、全員へ 1 度流して済ませる
const BACKLOG: usize = 1024;

/// 何について書き込みがあったか
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Topic {
    /// 置き場。今読める人に関わる
    Space(SpaceId),
    /// ②のすべての端末
    Person(Principal),
    /// アカウントのすべての端末。まだ②の無い端末や、承認を待つ端末も
    Account(Uuid),
    Everyone,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Notice {
    pub topic: Topic,
    /// 書いた本人のセッション。自分の書き込みは知っているので、流さない
    pub except: Option<Uuid>,
}

impl Notice {
    fn encode(&self) -> String {
        let topic = match &self.topic {
            Topic::Space(space) => format!("space/{}", space.0),
            Topic::Person(person) => format!("person/{}/{}", person.user.0, person.root.to_hex()),
            Topic::Account(account) => format!("account/{account}"),
            Topic::Everyone => "everyone".into(),
        };
        match self.except {
            Some(session) => format!("{topic} {session}"),
            None => topic,
        }
    }

    #[cfg(any(test, feature = "postgres"))]
    fn decode(text: &str) -> Option<Self> {
        let (topic, except) = match text.split_once(' ') {
            Some((topic, session)) => (topic, Some(session.parse().ok()?)),
            None => (text, None),
        };
        let parts: Vec<&str> = topic.split('/').collect();
        let topic = match parts[..] {
            ["space", id] => Topic::Space(SpaceId(id.parse().ok()?)),
            ["person", user, root] => Topic::Person(Principal {
                user: UserId(user.parse().ok()?),
                root: KeyId::from_hex(root).ok()?,
            }),
            ["account", id] => Topic::Account(id.parse().ok()?),
            ["everyone"] => Topic::Everyone,
            _ => return None,
        };
        Some(Self { topic, except })
    }

    fn to_everyone() -> Self {
        Self {
            topic: Topic::Everyone,
            except: None,
        }
    }
}

#[derive(Clone, Debug)]
enum Message {
    Notice(Notice),
    Closing,
}

/// 同じプロセスの中で配る口。[`Store`] の写しで共有する
#[derive(Clone, Debug)]
pub(super) struct Board(broadcast::Sender<Message>);

impl Board {
    pub(super) fn new() -> Self {
        Self(broadcast::channel(BACKLOG).0)
    }

    fn post(&self, message: Message) {
        // 聞いている人がいなければ、捨ててよい
        let _ = self.0.send(message);
    }
}

/// 届いた知らせ
pub struct Notices(broadcast::Receiver<Message>);

impl Notices {
    /// 次の知らせ。サーバを止めるときは `None`
    pub async fn next(&mut self) -> Option<Notice> {
        match self.0.recv().await {
            Ok(Message::Notice(notice)) => Some(notice),
            Ok(Message::Closing) | Err(broadcast::error::RecvError::Closed) => None,
            Err(broadcast::error::RecvError::Lagged(_)) => Some(Notice::to_everyone()),
        }
    }
}

impl Store {
    /// `session` の端末として書く。その端末には、自分の書き込みを知らせない
    pub fn acting_in(&self, session: Uuid) -> Self {
        Self {
            acting: Some(session),
            ..self.clone()
        }
    }

    pub fn notices(&self) -> Notices {
        Notices(self.board.0.subscribe())
    }

    /// 知らせを聞いているところをすべて終わらせる。サーバを止めるときに使う
    pub fn stop_notices(&self) {
        self.board.post(Message::Closing);
    }

    /// 書き込みを確定し、`topics` に関わる端末へ知らせる
    pub(super) async fn commit(
        &self,
        txn: DatabaseTransaction,
        topics: impl IntoIterator<Item = Topic> + Send,
    ) -> Result<(), StoreError> {
        let notices: Vec<Notice> = topics
            .into_iter()
            .map(|topic| Notice {
                topic,
                except: self.acting,
            })
            .collect();
        let is_postgres = self.db.get_database_backend() == DbBackend::Postgres;
        if is_postgres {
            // 同じトランザクションで出すので、確定しなければ届かない
            for notice in &notices {
                txn.execute_raw(Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    "SELECT pg_notify($1, $2)",
                    [Value::from(CHANNEL), Value::from(notice.encode())],
                ))
                .await?;
            }
        }
        txn.commit().await?;
        if !is_postgres {
            for notice in notices {
                self.board.post(Message::Notice(notice));
            }
        }
        Ok(())
    }

    /// 確定するものの無い知らせ
    pub(super) async fn announce(&self, topic: Topic) -> Result<(), StoreError> {
        let txn = self.db.begin().await?;
        self.commit(txn, [topic]).await
    }

    /// ほかのサーバの知らせも届くようにする。返す処理は、サーバが動いている間ずっと走らせる
    pub async fn relay_notices(
        &self,
    ) -> Result<impl Future<Output = ()> + Send + use<>, StoreError> {
        let relay = relay::Relay::start(self).await?;
        Ok(relay.run(self.board.clone()))
    }
}

#[cfg(feature = "postgres")]
mod relay {
    use std::time::Duration;

    use sea_orm::sqlx::postgres::{PgConnectOptions, PgListener, PgPoolOptions};
    use sea_orm::{DbBackend, RuntimeErr};

    use super::{Board, CHANNEL, Message, Notice, Store, StoreError};

    const RETRY_INTERVAL: Duration = Duration::from_secs(5);

    pub(super) struct Relay(Option<(PgListener, PgConnectOptions)>);

    impl Relay {
        pub(super) async fn start(store: &Store) -> Result<Self, StoreError> {
            if store.db.get_database_backend() != DbBackend::Postgres {
                return Ok(Self(None));
            }
            let options = store.db.get_postgres_connection_pool().connect_options();
            let options = PgConnectOptions::clone(&options);
            let listener = listen(&options)
                .await
                .map_err(|e| sea_orm::DbErr::Conn(RuntimeErr::SqlxError(e.into())))?;
            Ok(Self(Some((listener, options))))
        }

        pub(super) async fn run(self, board: Board) {
            let Some((mut listener, options)) = self.0 else {
                return;
            };
            loop {
                match listener.try_recv().await {
                    Ok(Some(received)) => match Notice::decode(received.payload()) {
                        Some(notice) => board.post(Message::Notice(notice)),
                        // 版の新しいサーバの、知らない宛先
                        None => board.post(Message::Notice(Notice::to_everyone())),
                    },
                    // 切れて、つなぎ直した。その間の分は分からない
                    Ok(None) => board.post(Message::Notice(Notice::to_everyone())),
                    Err(error) => {
                        tracing::warn!(%error, "lost the change notices of the other servers");
                        listener = loop {
                            tokio::time::sleep(RETRY_INTERVAL).await;
                            if let Ok(listener) = listen(&options).await {
                                break listener;
                            }
                        };
                        board.post(Message::Notice(Notice::to_everyone()));
                    }
                }
            }
        }
    }

    /// 要求を処理する接続の数を減らさないよう、専用の接続で聞く
    async fn listen(options: &PgConnectOptions) -> Result<PgListener, sea_orm::sqlx::Error> {
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .max_lifetime(None)
            .idle_timeout(None)
            .connect_with(options.clone())
            .await?;
        let mut listener = PgListener::connect_with(&pool).await?;
        listener.ignore_pool_close_event(true);
        listener.listen(CHANNEL).await?;
        Ok(listener)
    }
}

#[cfg(not(feature = "postgres"))]
mod relay {
    use super::{Board, Store, StoreError};

    pub(super) struct Relay;

    impl Relay {
        pub(super) async fn start(_: &Store) -> Result<Self, StoreError> {
            Ok(Self)
        }

        pub(super) async fn run(self, _: Board) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_survive_the_way_between_servers() {
        let person = Principal {
            user: UserId::new(),
            root: KeyId([9; 32]),
        };
        for topic in [
            Topic::Space(SpaceId(Uuid::new_v4())),
            Topic::Person(person),
            Topic::Account(Uuid::new_v4()),
            Topic::Everyone,
        ] {
            for except in [None, Some(Uuid::new_v4())] {
                let notice = Notice {
                    topic: topic.clone(),
                    except,
                };
                assert_eq!(Notice::decode(&notice.encode()), Some(notice));
            }
        }
        for text in ["", "space/1", "everyone nobody", "somebody/else"] {
            assert_eq!(Notice::decode(text), None, "{text}");
        }
    }
}
