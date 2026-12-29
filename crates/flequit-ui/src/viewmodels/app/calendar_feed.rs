//! Settings > Data sync > Calendar export: keeps the tasks of saved searches
//! in `.ics` files other calendar apps can subscribe to.
//!
//! The files are brought up to date every few seconds rather than after each
//! edit: a query such as `@today` changes its answer without one, and a burst
//! of edits is written once. A file whose contents would not change is left
//! alone, so cloud storage has nothing to upload
//! (`docs/ja/develop/design/data/calendar-export.md`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use flequit_platform::{Capability, FileHandle, Platform, PlatformResult};
use slint::{ComponentHandle, Model, ModelRc, VecModel, Weak};
use tokio::runtime::Handle;

use super::query::{settled_query, stored_query_tasks, stored_query_text, ui_lang};
use super::{SharedState, report_error};
use crate::adapters::datetime::DisplayTimezone;
use crate::bindings::{Actions, AppWindow, CalendarFeedItem, CalendarFeedProblem, SettingsState};
use crate::viewmodels::calendar_feed::{Event, events_of, file_name, render};
use crate::viewmodels::search::EvalContext;
use crate::viewmodels::settings::{CalendarFeed, SearchMemory};

/// How often the files are brought up to date.
const EXPORT_INTERVAL: Duration = Duration::from_secs(10);

/// What became of the last attempt to write one calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Written {
        events: usize,
    },
    /// The query names something that no longer exists.
    Condition,
    WriteFailed,
}

#[derive(Clone)]
struct Context {
    weak: Weak<AppWindow>,
    state: Arc<Mutex<SharedState>>,
    platform: Arc<dyn Platform>,
    runtime: Handle,
    memory: SearchMemory,
    timezone: DisplayTimezone,
    /// By calendar id. Locked for a whole export, so two never overlap.
    outcomes: Arc<tokio::sync::Mutex<HashMap<String, Outcome>>>,
}

pub(super) fn bind(
    window: &AppWindow,
    state: &Arc<Mutex<SharedState>>,
    platform: &Arc<dyn Platform>,
    runtime: &Handle,
    memory: SearchMemory,
    timezone: DisplayTimezone,
) {
    if !platform.capabilities().has(Capability::ArbitraryFilePath) {
        return;
    }
    let context = Context {
        weak: window.as_weak(),
        state: Arc::clone(state),
        platform: Arc::clone(platform),
        runtime: runtime.clone(),
        memory,
        timezone,
        outcomes: Arc::default(),
    };
    let actions = window.global::<Actions>();

    {
        let context = context.clone();
        actions.on_add_calendar_feed(move |name| {
            let name = name.trim().to_string();
            let query = match current_query(&context) {
                Some(query) if !name.is_empty() => query,
                _ => return report_error(&context.weak, "input.validation-failed"),
            };
            let context = context.clone();
            context.runtime.clone().spawn(async move {
                let folder = match context.platform.pick_folder().await {
                    Ok(Some(folder)) => folder,
                    Ok(None) => return,
                    Err(error) => {
                        tracing::warn!(%error, "could not open the folder picker");
                        return report_error(&context.weak, "platform.unavailable");
                    }
                };
                let taken: Vec<PathBuf> = context
                    .memory
                    .calendar_feeds()
                    .into_iter()
                    .map(|feed| feed.file.into())
                    .collect();
                let file = match unused_file(context.platform.as_ref(), &folder, &name, &taken) {
                    Ok(file) => file,
                    Err(error) => {
                        tracing::warn!(%error, "could not look into the chosen folder");
                        return report_error(&context.weak, "platform.unavailable");
                    }
                };
                // Settings are text; a path that is not would name another file.
                let Some(file) = file.to_str() else {
                    return report_error(&context.weak, "input.validation-failed");
                };
                context.memory.add_calendar_feed(CalendarFeed {
                    id: uuid::Uuid::new_v4().to_string(),
                    name,
                    query,
                    file: file.to_string(),
                });
                export(&context).await;
            });
        });
    }

    {
        let context = context.clone();
        actions.on_use_search_for_calendar_feed(move |id| {
            let Some(query) = current_query(&context) else {
                return report_error(&context.weak, "input.validation-failed");
            };
            context.memory.set_calendar_feed_query(&id, query);
            let context = context.clone();
            context
                .runtime
                .clone()
                .spawn(async move { export(&context).await });
        });
    }

    {
        let context = context.clone();
        actions.on_remove_calendar_feed(move |id| {
            context.memory.remove_calendar_feed(&id);
            let context = context.clone();
            context
                .runtime
                .clone()
                .spawn(async move { export(&context).await });
        });
    }

    context.runtime.clone().spawn(async move {
        loop {
            export(&context).await;
            tokio::time::sleep(EXPORT_INTERVAL).await;
            if context.weak.upgrade_in_event_loop(|_| {}).is_err() {
                break;
            }
        }
    });
}

/// The search box's query in its stored form. `None` when a condition of it
/// cannot be read, which would export tasks the user did not mean to.
fn current_query(context: &Context) -> Option<String> {
    let state = context.state.lock().expect("shared state poisoned");
    let query = settled_query(&state);
    stored_query_tasks(&state, &query, &eval_context(context)).map(|_| query)
}

fn eval_context(context: &Context) -> EvalContext {
    let stored = context.memory.timezone();
    EvalContext {
        now: Utc::now(),
        timezone: if stored.is_empty() {
            context.timezone
        } else {
            DisplayTimezone::from_setting(&stored)
        },
    }
}

/// Brings every file up to date and shows how it went.
async fn export(context: &Context) {
    let mut outcomes = context.outcomes.lock().await;
    let feeds = context.memory.calendar_feeds();
    outcomes.retain(|id, _| feeds.iter().any(|feed| feed.id == *id));
    for feed in &feeds {
        let events = {
            let state = context.state.lock().expect("shared state poisoned");
            if !is_loaded(&state) {
                break;
            }
            events_for(&state, &feed.query, &eval_context(context))
        };
        let outcome = match events {
            None => Outcome::Condition,
            Some(events) => {
                let contents = render(&feed.name, &events);
                let file = Path::new(&feed.file);
                match write_if_changed(context.platform.as_ref(), file, contents.as_bytes()).await {
                    Ok(_) => Outcome::Written {
                        events: events.len(),
                    },
                    Err(error) => {
                        tracing::warn!(%error, "could not write a calendar file");
                        Outcome::WriteFailed
                    }
                }
            }
        };
        outcomes.insert(feed.id.clone(), outcome);
    }
    publish(context, feeds, outcomes.clone());
}

/// Whether the tasks and what the queries look at are all there. Before that
/// a calendar would come out empty, or with tasks its query leaves out.
fn is_loaded(state: &SharedState) -> bool {
    state.pending_search.is_none()
        && state
            .live_projects()
            .all(|project| state.tags_by_project.contains_key(&project.id))
}

/// The events of the tasks `query` finds, in a fixed order. `None` when the
/// query cannot be read.
fn events_for(state: &SharedState, query: &str, context: &EvalContext) -> Option<Vec<Event>> {
    let mut events: Vec<Event> = stored_query_tasks(state, query, context)?
        .into_iter()
        .flat_map(|(task, parent)| events_of(task, parent, context.timezone, &context.now))
        .collect();
    events.sort_by(|a, b| (a.start, &a.uid).cmp(&(b.start, &b.uid)));
    Some(events)
}

/// Writes `contents` unless the file already says so. Returns whether it did.
async fn write_if_changed(
    platform: &dyn Platform,
    file: &Path,
    contents: &[u8],
) -> PlatformResult<bool> {
    // A file that cannot be read is written: it may be missing.
    let current = platform
        .read_file(&FileHandle::Path(file.to_path_buf()))
        .await;
    if current.is_ok_and(|current| current == contents) {
        return Ok(false);
    }
    platform.replace_file(file, contents)?;
    Ok(true)
}

/// A file in `folder` named after the calendar that nothing uses yet, so a
/// file the user already has is never overwritten.
fn unused_file(
    platform: &dyn Platform,
    folder: &Path,
    name: &str,
    taken: &[PathBuf],
) -> PlatformResult<PathBuf> {
    let mut attempt = 0;
    loop {
        let file = folder.join(file_name(name, attempt));
        if !taken.contains(&file) && !platform.path_exists(&file)? {
            return Ok(file);
        }
        attempt += 1;
    }
}

fn publish(context: &Context, feeds: Vec<CalendarFeed>, outcomes: HashMap<String, Outcome>) {
    let state = Arc::clone(&context.state);
    // Fails only once the window is gone; the export loop stops by itself then.
    let _ = context.weak.upgrade_in_event_loop(move |window| {
        let lang = ui_lang(&window);
        let items: Vec<CalendarFeedItem> = {
            let state = state.lock().expect("shared state poisoned");
            feeds
                .into_iter()
                .map(|feed| {
                    let (events, problem) = match outcomes.get(&feed.id) {
                        Some(Outcome::Written { events }) => (*events, CalendarFeedProblem::None),
                        Some(Outcome::Condition) => (0, CalendarFeedProblem::Condition),
                        Some(Outcome::WriteFailed) => (0, CalendarFeedProblem::Write),
                        None => (0, CalendarFeedProblem::Waiting),
                    };
                    CalendarFeedItem {
                        query: stored_query_text(&state, &feed.query, lang).into(),
                        id: feed.id.into(),
                        name: feed.name.into(),
                        file: feed.file.into(),
                        event_count: i32::try_from(events).unwrap_or(i32::MAX),
                        problem,
                    }
                })
                .collect()
        };
        // Replacing the rows would take the focus from a button in one.
        let settings = window.global::<SettingsState>();
        if !settings
            .get_calendar_feeds()
            .iter()
            .eq(items.iter().cloned())
        {
            settings.set_calendar_feeds(ModelRc::new(VecModel::from(items)));
        }
    });
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, TimeZone};
    use flequit_model::models::task_projects::project::ProjectTree;
    use flequit_model::models::task_projects::task::TaskTree;

    use super::super::query::build_index;
    use super::super::tests::{list_named, project_named, task_named};
    use super::*;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 3, 1, 12, 0, 0).unwrap()
    }

    fn due(title: &str) -> TaskTree {
        TaskTree {
            plan_end_date: Some(now()),
            ..task_named(title)
        }
    }

    fn state(projects: Vec<ProjectTree>) -> SharedState {
        let mut state = SharedState {
            trees: projects,
            ..SharedState::default()
        };
        state.search_index = build_index(&state);
        state
    }

    fn titles(state: &SharedState, query: &str) -> Option<Vec<String>> {
        let context = EvalContext {
            now: now(),
            timezone: DisplayTimezone::Utc,
        };
        let mut titles: Vec<String> = events_for(state, query, &context)?
            .into_iter()
            .map(|event| event.summary)
            .collect();
        titles.sort();
        Some(titles)
    }

    #[test]
    fn a_calendar_holds_the_dated_tasks_its_query_finds() {
        let parent = TaskTree {
            sub_tasks: vec![due("Pack")],
            ..task_named("Trip")
        };
        let work = project_named("Work", vec![list_named("Inbox", vec![due("Review")])]);
        let home = project_named("Home", vec![list_named("Inbox", vec![parent])]);
        let query = format!("@project:{{{}}}", home.id);
        let state = state(vec![work, home]);

        assert_eq!(titles(&state, "").unwrap(), ["Pack (Trip)", "Review"]);
        assert_eq!(titles(&state, &query).unwrap(), ["Pack (Trip)"]);
    }

    #[test]
    fn a_query_naming_a_deleted_project_exports_nothing_rather_than_everything() {
        let mut home = project_named("Home", vec![]);
        home.deleted = true;
        let query = format!("@project:{{{}}}", home.id);
        let work = project_named("Work", vec![list_named("Inbox", vec![due("Review")])]);
        let state = state(vec![work, home]);

        assert_eq!(titles(&state, &query), None);
        assert_eq!(titles(&state, "Review)"), None, "a stray bracket");
    }

    #[test]
    fn a_name_still_being_typed_is_kept_as_what_it_names() {
        let home = project_named("Home", vec![]);
        let reference = format!("@project:{{{}}}", home.id);
        let mut state = state(vec![home]);
        let index = build_index(&state);
        state.search.edit("@Home", &index);
        assert_eq!(settled_query(&state), reference);
    }

    #[test]
    fn archived_projects_stay_out_even_while_the_sidebar_shows_them() {
        let mut old = project_named("Old", vec![list_named("Inbox", vec![due("Review")])]);
        old.is_archived = true;
        let mut state = state(vec![old]);
        state.show_archived_projects = true;
        assert!(titles(&state, "").unwrap().is_empty());
    }

    #[test]
    fn nothing_is_exported_before_the_tasks_and_their_tags_are_loaded() {
        let work = project_named("Work", vec![]);
        let id = work.id;
        let mut state = state(vec![work]);
        assert!(!is_loaded(&state), "the tags are missing");
        state.tags_by_project.insert(id, Vec::new());
        assert!(is_loaded(&state));
        state.pending_search = Some(String::new());
        assert!(!is_loaded(&state));
    }

    #[tokio::test]
    async fn a_file_is_written_only_when_it_changes_and_never_over_another() {
        let platform = flequit_platform::current().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let free = |taken: &[PathBuf]| {
            unused_file(platform.as_ref(), folder.path(), "Work", taken).unwrap()
        };
        let file = free(&[]);
        assert_eq!(file, folder.path().join("Work.ics"));
        assert_eq!(
            free(std::slice::from_ref(&file)),
            folder.path().join("Work (2).ics")
        );

        let write =
            async |contents: &[u8]| write_if_changed(platform.as_ref(), &file, contents).await;
        assert!(write(b"one").await.unwrap());
        assert!(!write(b"one").await.unwrap());
        assert!(write(b"two").await.unwrap());
        assert_eq!(std::fs::read(&file).unwrap(), b"two");
        assert_eq!(free(&[]), folder.path().join("Work (2).ics"));
    }
}
