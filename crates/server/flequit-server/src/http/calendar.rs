//! 予定表の配信（`docs/ja/develop/design/data/calendar-delivery.md`）

use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use flequit_sync::api::{
    CalendarFeed, CalendarFeedProblem, CalendarFeedSettings, CalendarFeedUrl, CalendarFeeds, Done,
    NewCalendarFeed,
};
use uuid::Uuid;

use super::auth::Approved;
use super::error::ApiError;
use super::{App, Body, Reply, Shared, reply};
use crate::calendar::Outcome;
use crate::store::StoreError;

/// 予定表の URL の、トークンの前
const PATH: &str = "/calendar/";

/// 予定表を取りに来たときに、文書の組み立てを待つ時間
const FETCH_PATIENCE: Duration = Duration::from_secs(10);

/// 設定画面に出すときに待つ時間
const LIST_PATIENCE: Duration = Duration::from_millis(500);

/// 配れないときに、次に来てもらうまでの時間
const RETRY_AFTER: Duration = Duration::from_secs(5 * 60);

/// 記録に残してよい形の `path`
pub fn without_token(path: &str) -> &str {
    if path.starts_with(PATH) {
        "/calendar/(secret)"
    } else {
        path
    }
}

pub async fn list(State(App(app)): State<App>, Approved(actor): Approved) -> Reply<CalendarFeeds> {
    let mut feeds = Vec::new();
    for feed in app.store.calendar_feeds(&actor).await? {
        let outcome = app.calendars.outcome(&feed, LIST_PATIENCE).await?;
        feeds.push(CalendarFeed {
            id: feed.id,
            settings: feed.settings,
            created_at: feed.created_at,
            last_fetched_at: feed.last_fetched_at,
            problem: outcome.problem(),
        });
    }
    reply(CalendarFeeds { feeds })
}

pub async fn create(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Body(settings): Body<CalendarFeedSettings>,
) -> Reply<NewCalendarFeed> {
    let (id, token) = app.store.create_calendar_feed(&actor, &settings).await?;
    reply(NewCalendarFeed {
        id,
        url: url_of(&app, &token),
    })
}

pub async fn change(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path(id): Path<Uuid>,
    Body(settings): Body<CalendarFeedSettings>,
) -> Reply<Done> {
    app.store
        .change_calendar_feed(&actor, id, &settings)
        .await?;
    reply(Done {})
}

pub async fn rotate(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path(id): Path<Uuid>,
) -> Reply<CalendarFeedUrl> {
    let token = app.store.rotate_calendar_feed(&actor, id).await?;
    reply(CalendarFeedUrl {
        url: url_of(&app, &token),
    })
}

pub async fn remove(
    State(App(app)): State<App>,
    Approved(actor): Approved,
    Path(id): Path<Uuid>,
) -> Reply<Done> {
    app.store.delete_calendar_feed(&actor, id).await?;
    reply(Done {})
}

fn url_of(app: &Shared, token: &str) -> String {
    format!(
        "{}{}{token}.ics",
        app.public_url,
        PATH.trim_start_matches('/')
    )
}

/// カレンダーアプリが取りに来る所。URL を知っている人はだれでも読める
///
/// 配れないときは、使えない URL とまだ作れないものを分ける。後のものに空の予定表を返すと、予定がすべて
/// 消えて見えるため、`503` を返して前の内容を残させる。
pub async fn fetch(
    State(App(app)): State<App>,
    Path(file): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let token = file.strip_suffix(".ics").ok_or(StoreError::NotFound)?;
    let feed = app.store.calendar_feed_at(token).await?;
    app.store.note_calendar_fetch(feed.id).await?;
    let calendar = match app.calendars.outcome(&feed, FETCH_PATIENCE).await? {
        Outcome::Ready { calendar, .. } => calendar,
        Outcome::Stopped(CalendarFeedProblem::Sealed) => return Err(StoreError::NotFound.into()),
        Outcome::Stopped(problem) => {
            tracing::warn!(calendar = %feed.id, ?problem, "a calendar cannot be handed out");
            return Err(ApiError::unavailable(RETRY_AFTER));
        }
    };
    let shared = [
        // 使う前に毎回確かめてもらう。`ETag` が効くように、残すことは許す
        (
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-cache"),
        ),
        (
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ),
        (
            HeaderName::from_static("x-robots-tag"),
            HeaderValue::from_static("noindex"),
        ),
        (
            header::ETAG,
            HeaderValue::from_str(&calendar.tag)
                .map_err(|e| StoreError::Corrupt(format!("entity tag: {e}")))?,
        ),
    ];
    if is_known(&headers, &calendar.tag) {
        return Ok((StatusCode::NOT_MODIFIED, shared).into_response());
    }
    Ok((
        shared,
        [(header::CONTENT_TYPE, "text/calendar; charset=utf-8")],
        calendar.text.clone(),
    )
        .into_response())
}

/// `If-None-Match` に `tag` があるか
fn is_known(headers: &HeaderMap, tag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|known| known.trim().trim_start_matches("W/"))
        .any(|known| known == tag || known == "*")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_secret_of_a_calendar_is_not_logged() {
        assert_eq!(without_token("/calendar/s3cret.ics"), "/calendar/(secret)");
        assert_eq!(without_token("/calendar/"), "/calendar/(secret)");
        assert_eq!(without_token("/v1/calendar-feeds"), "/v1/calendar-feeds");
    }

    #[test]
    fn a_known_tag_is_found_among_others() {
        let mut headers = HeaderMap::new();
        assert!(!is_known(&headers, "\"a\""));
        headers.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_static("\"b\", W/\"a\""),
        );
        assert!(is_known(&headers, "\"a\""));
        assert!(!is_known(&headers, "\"c\""));
    }
}
