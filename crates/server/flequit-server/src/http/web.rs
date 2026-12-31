//! ブラウザのための読み書き（`docs/ja/develop/design/data/web-app.md`）。設定 `web` で有効にする

use std::time::Duration;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::routing::{delete, get, post};
use flequit_model::types::id_types::{ProjectId, UserId};
use flequit_sync::api::Done;
use flequit_web_api::{
    ApproveBrowser, AskToJoin, DelegatedKey, Document, DocumentId, Documents, JoinRequests,
    WaitingBrowser, WaitingBrowsers, WebAccess, WriteRequest, Written,
};
use uuid::Uuid;

use super::auth::{Approved, Member};
use super::error::ApiError;
use super::members::principal;
use super::{App, Body, Reply, reply};
use crate::documents::DocumentError;
use crate::store::WebKey;
use crate::web::WebError;

/// 1 回の操作の上限。大きなプロジェクトをまるごとゴミ箱へ移しても収まる
const WRITE_BODY_LIMIT: usize = 16 * 1024 * 1024;

/// 組み立てが間に合わないときに、次に来てもらうまでの時間
const RETRY_AFTER: Duration = Duration::from_secs(5);

pub fn routes() -> Router<App> {
    Router::new()
        .route("/v1/web/access", get(access))
        .route("/v1/web/key", post(key))
        .route("/v1/web/browsers", get(browsers))
        .route("/v1/web/browsers/{id}/approve", post(approve_browser))
        .route("/v1/web/documents", get(list))
        .route("/v1/web/projects/{id}", get(project))
        .route("/v1/web/profiles/{id}", get(profile))
        .route("/v1/web/preferences", get(preferences))
        .route("/v1/web/requests", get(requests))
        .route("/v1/web/joins", post(join))
        .route("/v1/web/joins/{project}", delete(withdraw))
        .route("/v1/web/projects/{id}/leave", post(leave))
        .route("/v1/web/settle", post(settle))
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

fn to_key(key: &WebKey) -> DelegatedKey {
    DelegatedKey {
        public_key: hex::encode(key.public_key.as_bytes()),
        is_approved: key.is_approved,
    }
}

/// Web で使うことの様子。見るだけでは鍵を作らない
async fn access(State(App(app)): State<App>, Member { actor, .. }: Member) -> Reply<WebAccess> {
    let key = app.store.existing_web_key(&actor).await?;
    reply(WebAccess {
        is_web_only: key
            .as_ref()
            .is_some_and(|key| key.is_approved && !key.has_devices),
        key: key.as_ref().map(to_key),
    })
}

async fn browsers(
    State(App(app)): State<App>,
    Member { session, .. }: Member,
) -> Reply<WaitingBrowsers> {
    let browsers = app.store.waiting_browsers(&session).await?;
    reply(WaitingBrowsers {
        browsers: browsers
            .into_iter()
            .map(|browser| WaitingBrowser {
                id: browser.id,
                name: browser.name,
                confirmation_code: browser.confirmation_code,
                created_at: browser.created_at,
            })
            .collect(),
    })
}

async fn approve_browser(
    State(App(app)): State<App>,
    Member { session, .. }: Member,
    Path(id): Path<Uuid>,
    Body(request): Body<ApproveBrowser>,
) -> Reply<Done> {
    app.store
        .approve_browser(&session, id, &request.confirmation_code)
        .await?;
    reply(Done {})
}

/// 自分の代わりに署名する鍵。アプリは、これを鍵の一覧に載せて認める
async fn key(State(App(app)): State<App>, Approved(actor): Approved) -> Reply<DelegatedKey> {
    reply(to_key(&app.store.web_key(&actor).await?))
}

async fn list(State(App(app)): State<App>, Member { actor, .. }: Member) -> Reply<Documents> {
    reply(app.web.list(&actor).await?)
}

async fn project(
    State(App(app)): State<App>,
    Member { actor, .. }: Member,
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
    Member { actor, .. }: Member,
    Path(id): Path<Uuid>,
) -> Reply<Document> {
    reply(
        app.web
            .read(&actor, DocumentId::Profile(UserId(id)))
            .await?,
    )
}

async fn preferences(State(App(app)): State<App>, Member { actor, .. }: Member) -> Reply<Document> {
    reply(
        app.web
            .read(&actor, DocumentId::Preferences(actor.user))
            .await?,
    )
}

async fn requests(
    State(App(app)): State<App>,
    Member { actor, .. }: Member,
) -> Reply<JoinRequests> {
    reply(app.web.join_requests(&actor).await?)
}

async fn decline(
    State(App(app)): State<App>,
    Member { actor, session }: Member,
    Path((id, user, root)): Path<(Uuid, Uuid, String)>,
) -> Reply<Done> {
    let store = app.store.acting_in(session.id);
    let requester = principal(user, &root)?;
    app.web
        .decline(&store, &actor, ProjectId(id), &requester)
        .await?;
    reply(Done {})
}

async fn join(
    State(App(app)): State<App>,
    Member { actor, session }: Member,
    Body(request): Body<AskToJoin>,
) -> Reply<Done> {
    let store = app.store.acting_in(session.id);
    app.web.ask_to_join(&store, &actor, &request).await?;
    reply(Done {})
}

async fn withdraw(
    State(App(app)): State<App>,
    Member { actor, session }: Member,
    Path(project): Path<Uuid>,
) -> Reply<Done> {
    let store = app.store.acting_in(session.id);
    app.web.withdraw(&store, &actor, ProjectId(project)).await?;
    reply(Done {})
}

async fn leave(
    State(App(app)): State<App>,
    Member { actor, session }: Member,
    Path(id): Path<Uuid>,
) -> Reply<Done> {
    let store = app.store.acting_in(session.id);
    app.web.leave(&store, &actor, ProjectId(id)).await?;
    reply(Done {})
}

async fn settle(State(App(app)): State<App>, Member { actor, session }: Member) -> Reply<Done> {
    let store = app.store.acting_in(session.id);
    app.web.settle(&store, &actor).await?;
    reply(Done {})
}

async fn write(
    State(App(app)): State<App>,
    Member { actor, session }: Member,
    Body(request): Body<WriteRequest>,
) -> Reply<Written> {
    let store = app.store.acting_in(session.id);
    reply(app.web.write(&store, &actor, request).await?)
}
