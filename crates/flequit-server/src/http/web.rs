//! ブラウザのための読み書き（`docs/ja/develop/design/data/web-app.md`）。設定 `web` で有効にする

use std::time::Duration;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::routing::{delete, get, post};
use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_sync::api::Done;
use flequit_web_api::{
    DelegatedKey, Document, DocumentId, Documents, JoinRequests, WriteRequest, Written,
};
use uuid::Uuid;

use super::auth::{Approved, Writer};
use super::error::ApiError;
use super::members::principal;
use super::{App, Body, Reply, reply};
use crate::documents::DocumentError;
use crate::web::WebError;

/// 1 回の操作の上限。大きなプロジェクトをまるごとゴミ箱へ移しても収まる
const WRITE_BODY_LIMIT: usize = 16 * 1024 * 1024;

/// 組み立てが間に合わないときに、次に来てもらうまでの時間
const RETRY_AFTER: Duration = Duration::from_secs(5);

pub fn routes() -> Router<App> {
    Router::new()
        .route("/v1/web/key", post(key))
        .route("/v1/web/documents", get(list))
        .route("/v1/web/projects/{id}", get(project))
        .route("/v1/web/profiles/{id}", get(profile))
        .route("/v1/web/preferences", get(preferences))
        .route("/v1/web/requests", get(requests))
        .route(
            "/v1/web/projects/{id}/requests/{user}/{root}",
            delete(decline),
        )
        .route(
            "/v1/web/writes",
            post(write).layer(DefaultBodyLimit::max(WRITE_BODY_LIMIT)),
        )
}

impl From<WebError> for ApiError {
    fn from(error: WebError) -> Self {
        let message = error.to_string();
        match error {
            WebError::Invalid(_) | WebError::Document(DocumentError::Unfit(_)) => {
                Self::bad_request(message)
            }
            WebError::Document(DocumentError::Store(error)) => error.into(),
            WebError::Document(DocumentError::NotReady) => Self::unavailable(RETRY_AFTER),
            WebError::Document(DocumentError::UnknownVersion) => Self::unknown_version(),
            // 読める置き場だけを探した後で、切り替わった
            WebError::Document(DocumentError::Sealed) => crate::store::StoreError::OtherMode.into(),
            WebError::Document(DocumentError::Unreadable(reason)) => {
                crate::store::StoreError::Corrupt(reason).into()
            }
        }
    }
}

/// 自分の代わりに署名する鍵。アプリは、これを鍵の一覧に載せて認める
async fn key(State(App(app)): State<App>, Approved(actor): Approved) -> Reply<DelegatedKey> {
    let key = app.store.web_key(&actor).await?;
    reply(DelegatedKey {
        public_key: hex::encode(key.public_key.as_bytes()),
        is_approved: key.is_approved,
    })
}

async fn list(State(App(app)): State<App>, Approved(actor): Approved) -> Reply<Documents> {
    reply(app.web.list(&actor).await?)
}

async fn project(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path(id): Path<Uuid>,
) -> Reply<Document> {
    reply(
        app.web
            .read(&actor, DocumentId::Project(ProjectId(id)))
            .await?,
    )
}

async fn profile(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path(id): Path<Uuid>,
) -> Reply<Document> {
    reply(
        app.web
            .read(&actor, DocumentId::Profile(UserId(id)))
            .await?,
    )
}

async fn preferences(State(App(app)): State<App>, Approved(actor): Approved) -> Reply<Document> {
    reply(
        app.web
            .read(&actor, DocumentId::Preferences(actor.user))
            .await?,
    )
}

async fn requests(State(App(app)): State<App>, Approved(actor): Approved) -> Reply<JoinRequests> {
    reply(app.web.join_requests(&actor).await?)
}

async fn decline(
    State(App(app)): State<App>,
    Writer { actor, store }: Writer,
    Path((id, user, root)): Path<(Uuid, Uuid, String)>,
) -> Reply<Done> {
    let requester = principal(user, &root)?;
    app.web
        .decline(&store, &actor, ProjectId(id), &requester)
        .await?;
    reply(Done {})
}

async fn write(
    State(App(app)): State<App>,
    Writer { actor, store }: Writer,
    Body(request): Body<WriteRequest>,
) -> Reply<Written> {
    reply(app.web.write(&store, &actor, request).await?)
}
