//! 予定表の配信: 条件を今の文書で評価し、`.ics` を作る
//!
//! 設計: `docs/ja/develop/design/data/calendar-delivery.md`

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_infrastructure_automerge::infrastructure::server_spaces::{JoinStage, ServerSpace};
use flequit_infrastructure_automerge::signatures::SignedDocumentId;
use flequit_model::types::id_types::UserId;
use flequit_query::calendar::{events_for, render};
use flequit_query::datetime::DisplayTimezone;
use flequit_query::search::eval::EvalContext;
use flequit_query::search::resolve::UserEntry;
use flequit_query::search::stored::users_named;
use flequit_query::tasks::{Library, TagNames, build_index};
use flequit_sync::api::{CalendarFeedProblem, CalendarFeedSettings};
use flequit_sync::{ContentMode, DocumentKind, Principal};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::documents::{Contents, DocumentError, Documents};
use crate::store::{CalendarFeedRecord, Store, StoreError, VisibleSpace};

/// 作った予定表を使い回す時間
const LIFETIME: Duration = Duration::from_secs(60);

/// 止まっている理由を使い回す時間。直った後、長く待たせない
const PROBLEM_LIFETIME: Duration = Duration::from_secs(5);

/// 配信 1 つの、今の結果
#[derive(Clone, Debug)]
pub enum Outcome {
    Ready {
        calendar: Arc<Calendar>,
        /// サーバが読めないプロジェクトの分が欠けている
        is_incomplete: bool,
    },
    Stopped(CalendarFeedProblem),
}

impl Outcome {
    pub fn problem(&self) -> Option<CalendarFeedProblem> {
        match self {
            Self::Ready { is_incomplete, .. } => {
                is_incomplete.then_some(CalendarFeedProblem::Incomplete)
            }
            Self::Stopped(problem) => Some(*problem),
        }
    }
}

#[derive(Debug)]
pub struct Calendar {
    /// iCalendar の全文
    pub text: String,
    /// `ETag` の値（引用符を含む）
    pub tag: String,
}

/// 配信を作る所
pub struct Calendars {
    store: Store,
    documents: Documents,
    made: Mutex<HashMap<Uuid, Made>>,
}

/// 前に作った結果と、そのときの前提
#[derive(Clone)]
struct Made {
    settings: CalendarFeedSettings,
    /// 読めた置き場（荷の番号を除く）。メンバーから外れたら、使い回さずに作り直す
    access: Vec<VisibleSpace>,
    at: Instant,
    outcome: Outcome,
}

impl Made {
    fn is_fresh(&self) -> bool {
        let lifetime = match self.outcome {
            Outcome::Ready { .. } => LIFETIME,
            Outcome::Stopped(_) => PROBLEM_LIFETIME,
        };
        self.at.elapsed() < lifetime
    }
}

impl Calendars {
    pub fn new(store: Store) -> Self {
        Self {
            documents: Documents::new(store.clone()),
            store,
            made: Mutex::default(),
        }
    }

    /// `feed` の今の結果。文書の組み立てを待つのは、置き場ごとに `patience` まで
    pub async fn outcome(
        &self,
        feed: &CalendarFeedRecord,
        patience: Duration,
    ) -> Result<Outcome, StoreError> {
        let spaces = self.store.visible_spaces(&feed.owner).await?;
        let access = access_of(&spaces);
        let reused = self
            .made()
            .get(&feed.id)
            .filter(|made| {
                made.is_fresh() && made.settings == feed.settings && made.access == access
            })
            .map(|made| made.outcome.clone());
        if let Some(outcome) = reused {
            return Ok(outcome);
        }
        let outcome = self.make(feed, spaces, patience).await?;
        if !matches!(outcome, Outcome::Stopped(CalendarFeedProblem::NotReady)) {
            let mut made = self.made();
            made.retain(|_, made| made.is_fresh());
            made.insert(
                feed.id,
                Made {
                    settings: feed.settings.clone(),
                    access,
                    at: Instant::now(),
                    outcome: outcome.clone(),
                },
            );
        }
        Ok(outcome)
    }

    fn made(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Made>> {
        self.made.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn make(
        &self,
        feed: &CalendarFeedRecord,
        spaces: Vec<VisibleSpace>,
        patience: Duration,
    ) -> Result<Outcome, StoreError> {
        let stopped = |problem| Ok(Outcome::Stopped(problem));
        let (mut projects, others): (Vec<_>, Vec<_>) = spaces
            .into_iter()
            .partition(|space| space.version.kind == DocumentKind::Project);
        let mut is_incomplete = false;

        // 自分で載せたのでない置き場は、自分が参加を頼んだものだけを使う。だれでも、相手に断りなく
        // 一覧に載せられるため（端末の判定と同じ）
        if projects.iter().any(|space| !space.is_own) {
            let preferences = others
                .iter()
                .find(|space| space.is_own && is_preferences_of(space, &feed.owner));
            let asked = match preferences {
                None => Err(DocumentError::NotReady),
                Some(space) => self.documents.contents(space.version.space, patience).await,
            };
            match asked {
                Ok(contents) => {
                    projects.retain(|space| space.is_own || has_asked(&contents, space))
                }
                Err(DocumentError::Sealed) => {
                    is_incomplete = true;
                    projects.retain(|space| space.is_own);
                }
                Err(error) => return stop(error).map(Outcome::Stopped),
            }
        }

        let count = projects.len();
        projects.retain(|space| space.version.mode == ContentMode::Readable);
        is_incomplete |= projects.len() < count;
        if projects.is_empty() {
            let is_sealed =
                is_incomplete || self.store.content().await?.content == ContentMode::Sealed;
            return stopped(match is_sealed {
                true => CalendarFeedProblem::Sealed,
                false => CalendarFeedProblem::NoProjects,
            });
        }
        let mut documents = Vec::with_capacity(projects.len());
        for space in projects {
            match self.documents.contents(space.version.space, patience).await {
                Ok(contents) => documents.push(contents),
                // 尋ねた後で切り替わったか、消された
                Err(DocumentError::Sealed) => is_incomplete = true,
                Err(DocumentError::Store(StoreError::NotFound)) => {}
                Err(error) => return stop(error).map(Outcome::Stopped),
            }
        }
        // 中身がまだ 1 つも届いていないプロジェクトがあれば、欠けた予定表になる
        if documents.iter().any(|contents| contents.project.is_none()) {
            return stopped(CalendarFeedProblem::NotReady);
        }

        let settings = feed.settings.clone();
        let made = tokio::task::spawn_blocking(move || evaluate(&settings, &documents)).await;
        match made {
            Ok(Some(calendar)) => Ok(Outcome::Ready {
                calendar: Arc::new(calendar),
                is_incomplete,
            }),
            Ok(None) => stopped(CalendarFeedProblem::Condition),
            Err(error) => {
                tracing::error!(%error, calendar = %feed.id, "cannot make a calendar");
                stopped(CalendarFeedProblem::NotReady)
            }
        }
    }
}

/// 荷が増えただけなら同じになるもの
fn access_of(spaces: &[VisibleSpace]) -> Vec<VisibleSpace> {
    let mut spaces = spaces.to_vec();
    for space in &mut spaces {
        space.version.last_seq = 0;
    }
    spaces
}

fn stop(error: DocumentError) -> Result<CalendarFeedProblem, StoreError> {
    match error {
        DocumentError::NotReady => Ok(CalendarFeedProblem::NotReady),
        DocumentError::Sealed => Ok(CalendarFeedProblem::Sealed),
        DocumentError::Unreadable(error) => {
            tracing::error!(%error, "cannot put a document together");
            Ok(CalendarFeedProblem::NotReady)
        }
        DocumentError::Store(error) => Err(error),
    }
}

fn is_preferences_of(space: &VisibleSpace, owner: &Principal) -> bool {
    space.version.kind == DocumentKind::Preferences
        && space.version.doc == doc_id(&DocumentType::Preferences(owner.user))
}

fn has_asked(preferences: &Contents, space: &VisibleSpace) -> bool {
    preferences.asked.iter().any(|entry: &ServerSpace| {
        entry.space_id == space.version.space.0
            && entry.stage != JoinStage::Left
            && space.version.doc == doc_id(&DocumentType::Project(entry.project_id))
    })
}

fn doc_id(doc_type: &DocumentType) -> SignedDocumentId {
    SignedDocumentId::for_filename(&doc_type.filename())
}

/// 条件が読めなければ `None`
fn evaluate(settings: &CalendarFeedSettings, documents: &[Arc<Contents>]) -> Option<Calendar> {
    let projects: Vec<_> = documents
        .iter()
        .filter_map(|contents| contents.project.clone())
        .collect();
    let tag_names: TagNames = documents
        .iter()
        .flat_map(|contents| contents.tag_names.clone())
        .collect();
    // サーバは人の一覧を持たない。条件はタスクの担当者の ID と比べるだけなので、名前は要らない
    let users = users_named(&settings.query)
        .into_iter()
        .filter(|id| UserId::try_from_str(id).is_ok())
        .map(|id| UserEntry {
            id: id.into(),
            display_name: id.into(),
            handle: id.into(),
        })
        .collect();
    let index = build_index(&projects, users);
    let library = Library {
        projects: &projects,
        tag_names: &tag_names,
    };
    let context = EvalContext {
        now: chrono::Utc::now(),
        timezone: DisplayTimezone::named(&settings.timezone)?,
    };
    let events = events_for(&library, &settings.query, &index, &context)?;
    let text = render(&settings.name, &events);
    let tag = format!("\"{}\"", hex::encode(&Sha256::digest(&text)[..16]));
    Some(Calendar { text, tag })
}
