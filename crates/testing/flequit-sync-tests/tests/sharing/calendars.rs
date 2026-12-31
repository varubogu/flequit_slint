//! サーバによる予定表の配信のテスト

use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use flequit_core::facades::server_calendar_facades::{
    self as server_calendars, ServerCalendar, ServerCalendarProblem, ServerCalendarSettings,
};
use flequit_core::facades::{
    initialization_facades, recurrence_facades, tag_facades, task_facades, task_list_facades,
};
use flequit_core::ports::signing::SecretStore;
use flequit_model::models::task_projects::recurrence_rule::RecurrenceRule;
use flequit_model::models::task_projects::task::{PartialTask, Task};
use flequit_model::models::task_projects::task_list::TaskList;
use flequit_model::types::datetime_calendar_types::RecurrenceUnit;
use flequit_model::types::id_types::{RecurrenceRuleId, TaskId, TaskListId};
use flequit_model::types::task_types::TaskStatus;
use flequit_query::calendar::{events_for, render};
use flequit_query::datetime::DisplayTimezone;
use flequit_query::search::eval::EvalContext;
use flequit_query::search::resolve::UserEntry;
use flequit_query::tasks::{Library, build_index};
use flequit_server::store::AssembledCopy;
use uuid::Uuid;

use super::*;

const TIMEZONE: &str = "Asia/Tokyo";

/// カレンダーアプリが受け取ったもの
struct Fetched {
    status: u16,
    headers: HashMap<String, String>,
    text: String,
}

async fn fetch(url: &str) -> Fetched {
    fetch_unless(url, "").await
}

async fn fetch_unless(url: &str, tag: &str) -> Fetched {
    let (url, tag) = (url.to_string(), tag.to_string());
    tokio::task::spawn_blocking(move || {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .proxy(None)
            .http_status_as_error(false)
            .build()
            .into();
        let mut answer = agent
            .get(&url)
            .header("If-None-Match", &tag)
            .call()
            .unwrap();
        let headers = answer
            .headers()
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_string()))
            .collect();
        Fetched {
            status: answer.status().as_u16(),
            headers,
            text: answer.body_mut().read_to_string().unwrap(),
        }
    })
    .await
    .unwrap()
}

/// 今の予定表。使い回しに当たらないよう、同じ条件の配信を新しく作って受け取る
async fn fresh(device: &Device, query: &str) -> Fetched {
    let url = create(device, query).await.unwrap();
    let fetched = fetch(&url).await;
    let calendars = list(device).await;
    server_calendars::delete(
        &device.repositories,
        &device.store,
        &calendars.last().unwrap().id,
    )
    .await
    .unwrap();
    fetched
}

async fn create(device: &Device, query: &str) -> Result<String, ServerSyncError> {
    let settings = ServerCalendarSettings {
        name: "Work".into(),
        query: query.into(),
        timezone: TIMEZONE.into(),
    };
    server_calendars::create(&device.repositories, &device.store, &settings).await
}

async fn list(device: &Device) -> Vec<ServerCalendar> {
    server_calendars::calendars(&device.repositories, &device.store)
        .await
        .unwrap()
}

async fn problem(device: &Device) -> Option<ServerCalendarProblem> {
    list(device).await[0].problem
}

/// アプリが書き出す `.ics`
async fn exported(device: &Device, query: &str) -> String {
    let repositories = &device.repositories;
    let projects = initialization_facades::load_all_project_trees(repositories)
        .await
        .unwrap();
    let mut tag_names = HashMap::new();
    for project in &projects {
        let tags = tag_facades::search_tags(repositories, &project.id, None, None, None)
            .await
            .unwrap();
        tag_names.extend(tags.into_iter().map(|tag| (tag.id, tag.name)));
    }
    let users = repositories.users.find_all().await.unwrap();
    let users = users
        .into_iter()
        .map(|user| UserEntry {
            id: user.id.to_string(),
            display_name: user.display_name,
            handle: user.handle_id,
        })
        .collect();
    let index = build_index(&projects, users);
    let library = Library {
        projects: &projects,
        tag_names: &tag_names,
    };
    let context = EvalContext {
        now: Utc::now(),
        timezone: DisplayTimezone::named(TIMEZONE).unwrap(),
    };
    render(
        "Work",
        &events_for(&library, query, &index, &context).unwrap(),
    )
}

fn tomorrow() -> DateTime<Utc> {
    Utc::now() + TimeDelta::days(1)
}

pub async fn task(device: &Device, project: &ProjectId, title: &str) -> Task {
    let now = Utc::now();
    Task {
        id: TaskId::new(),
        project_id: *project,
        list_id: None,
        parent_task_id: None,
        title: title.into(),
        description: Some("a secret note".into()),
        status: TaskStatus::NotStarted,
        priority: 0,
        plan_start_date: None,
        plan_end_date: Some(tomorrow()),
        do_start_date: None,
        do_end_date: None,
        series_id: None,
        is_habit: false,
        is_range_date: None,
        recurrence_rule: None,
        reminders: Vec::new(),
        order_index: 0,
        is_archived: false,
        assigned_user_ids: Vec::new(),
        tag_ids: Vec::new(),
        created_at: now,
        updated_at: now,
        deleted: false,
        updated_by: device.user().await,
    }
}

pub async fn save(device: &Device, task: &Task) {
    let user = device.user().await;
    task_facades::create_task(&device.repositories, &task.project_id, task, &user)
        .await
        .unwrap();
}

async fn add(device: &Device, project: &ProjectId, title: &str) {
    save(device, &task(device, project, title).await).await;
}

/// プロジェクトのタスクが配信に現れることを確かめる
pub async fn shows_a_task_of(server: &Server, device: &Device, project: &ProjectId) {
    assert_eq!(server.content, ContentMode::Readable);
    add(device, project, "Pack the bags").await;
    device.sync().await;
    let fetched = fresh(device, "").await;
    assert_eq!(fetched.status, 200, "{}", fetched.text);
    assert!(fetched.text.contains("Pack the bags"), "{}", fetched.text);
}

/// いろいろなタスクのあるプロジェクトを作る
async fn fill(device: &Device, project: &ProjectId, assignee: UserId) {
    let repositories = &device.repositories;
    let user = device.user().await;
    let list = |name: &str, is_archived| TaskList {
        id: TaskListId::new(),
        project_id: *project,
        name: name.into(),
        description: None,
        color: None,
        order_index: 0,
        is_archived,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        deleted: false,
        updated_by: user,
    };
    let (inbox, old) = (list("Inbox", false), list("Old", true));
    for list in [&inbox, &old] {
        task_list_facades::create_task_list(repositories, project, list, &user)
            .await
            .unwrap();
    }

    let trip = Task {
        list_id: Some(inbox.id),
        assigned_user_ids: vec![assignee],
        ..task(device, project, "Trip; with, signs\\ and\nlines").await
    };
    let pack = Task {
        parent_task_id: Some(trip.id),
        ..task(device, project, "Pack").await
    };
    let archived = Task {
        list_id: Some(inbox.id),
        ..task(device, project, "Archived").await
    };
    let tasks = [
        Task {
            plan_start_date: Some(Utc::now()),
            is_range_date: Some(true),
            ..task(device, project, "Festival").await
        },
        Task {
            status: TaskStatus::Completed,
            do_end_date: Some(Utc::now()),
            ..task(device, project, "Done").await
        },
        Task {
            plan_end_date: None,
            ..task(device, project, "Someday").await
        },
        Task {
            parent_task_id: Some(archived.id),
            ..task(device, project, "Under an archived task").await
        },
        Task {
            list_id: Some(old.id),
            ..task(device, project, "In an archived list").await
        },
    ];
    for task in [&trip, &pack, &archived].into_iter().chain(&tasks) {
        save(device, task).await;
    }
    let archive = PartialTask {
        is_archived: Some(true),
        ..PartialTask::default()
    };
    task_facades::update_task(repositories, project, &archived.id, &archive, &user)
        .await
        .unwrap();
    task_facades::add_task_tag(repositories, project, &trip.id, "outside", &user)
        .await
        .unwrap();
    let gone = task(device, project, "Deleted").await;
    save(device, &gone).await;
    task_facades::delete_task(repositories, project, &gone.id, &user, &Utc::now())
        .await
        .unwrap();

    let weekly = task(device, project, "Weekly").await;
    save(device, &weekly).await;
    let rule = RecurrenceRule {
        id: RecurrenceRuleId::new(),
        unit: RecurrenceUnit::Week,
        interval: 1,
        days_of_week: None,
        details: None,
        adjustment: None,
        end_date: None,
        max_occurrences: Some(5),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        deleted: false,
        updated_by: user,
    };
    let rule_id = rule.id;
    recurrence_facades::create_recurrence_rule(repositories, project, rule, &user)
        .await
        .unwrap();
    recurrence_facades::create_task_recurrence(repositories, project, &weekly.id, &rule_id, &user)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_hands_out_what_the_app_would_export() {
    let server = Server::start(ContentMode::Readable).await;
    let (ann, bob, _, project) = three_people(&server).await;
    fill(&ann, &project, bob.user().await).await;
    ann.sync().await;
    bob.sync().await;
    let mut later = task(&bob, &project, "From Bob").await;
    later.plan_end_date = Some(tomorrow() + TimeDelta::days(300));
    save(&bob, &later).await;
    bob.sync().await;
    ann.sync().await;

    for query in [
        String::new(),
        format!("@project:{{{project}}}"),
        format!("-@project:{{{project}}}"),
        format!("@user:{{{}}}", bob.user().await),
        format!("-@user:{{{}}}", bob.user().await),
        "#outside".into(),
        "@due:today | pack".into(),
        "(festival | weekly) -trip".into(),
    ] {
        for device in [&ann, &bob] {
            let (expected, fetched) = (exported(device, &query).await, fresh(device, &query).await);
            assert_eq!(fetched.status, 200, "{query}: {}", fetched.text);
            assert_eq!(fetched.text, expected, "{query}");
        }
    }
    let all = fresh(&bob, "").await.text;
    for title in ["Pack", "Festival", "Weekly", "From Bob", "an archived list"] {
        assert!(all.contains(title), "{title} is missing: {all}");
    }
    for title in ["Someday", "SUMMARY:Archived", "Deleted", "a secret note"] {
        assert!(!all.contains(title), "{title} is there: {all}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn calendar_apps_keep_what_has_not_changed() {
    let server = Server::start(ContentMode::Readable).await;
    let (ann, _, _, project) = three_people(&server).await;
    add(&ann, &project, "Pack").await;
    ann.sync().await;
    let url = create(&ann, "").await.unwrap();
    assert_eq!(list(&ann).await[0].last_fetched_at, None);

    let first = fetch(&url).await;
    let header = |name: &str| first.headers[name].as_str();
    assert_eq!(first.status, 200);
    assert_eq!(header("content-type"), "text/calendar; charset=utf-8");
    assert_eq!(header("cache-control"), "private, no-cache");
    assert_eq!(header("referrer-policy"), "no-referrer");
    assert_eq!(header("x-robots-tag"), "noindex");
    let again = fetch_unless(&url, header("etag")).await;
    assert_eq!((again.status, again.text.as_str()), (304, ""));
    assert_eq!(fetch_unless(&url, "\"other\"").await.status, 200);

    let calendars = list(&ann).await;
    assert_eq!(calendars.len(), 1);
    assert_eq!(calendars[0].problem, None);
    assert!(calendars[0].last_fetched_at.is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_stops_working_at_once() {
    let server = Server::start(ContentMode::Readable).await;
    let (ann, bob, _, project) = three_people(&server).await;
    add(&ann, &project, "Pack").await;
    ann.sync().await;
    let old = create(&ann, "").await.unwrap();
    assert_eq!(fetch(&old).await.status, 200);

    let id = list(&ann).await[0].id.clone();
    // ほかの人のものは変えられない
    let stolen = server_calendars::rotate(&bob.repositories, &bob.store, &id).await;
    assert!(matches!(stolen, Err(ServerSyncError::NotThere(_))));
    let new = server_calendars::rotate(&ann.repositories, &ann.store, &id)
        .await
        .unwrap();
    assert_ne!(old, new);
    let refused = fetch(&old).await;
    assert_eq!(refused.status, 404);
    assert_eq!(fetch(&new).await.status, 200);
    server_calendars::delete(&ann.repositories, &ann.store, &id)
        .await
        .unwrap();
    // 使えない理由は見せない
    let made_up = format!("{}calendar/{}.ics", server.url, "A".repeat(43));
    for url in [&new, &made_up] {
        let answer = fetch(url).await;
        assert_eq!((answer.status, &answer.text), (404, &refused.text));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_member_gets_no_more_of_the_project() {
    let server = Server::start(ContentMode::Readable).await;
    let (ann, bob, _, project) = three_people(&server).await;
    add(&ann, &project, "Pack").await;
    ann.sync().await;
    let own = bob.own_project().await.id;
    add(&bob, &own, "Mine").await;
    bob.put_on_server(&own, true).await;
    bob.sync().await;
    let url = create(&bob, "").await.unwrap();
    let before = fetch(&url).await.text;
    assert!(before.contains("Pack") && before.contains("Mine"));

    ann.set_role(&project, &bob, None).await;
    ann.sync().await;
    let after = fetch(&url).await;
    assert_eq!(after.status, 200);
    assert!(!after.text.contains("Pack") && after.text.contains("Mine"));

    // 読めるものが無くなっても、空の予定表は返さない
    bob.put_on_server(&own, false).await;
    assert_eq!(fetch(&url).await.status, 503);
    assert_eq!(problem(&bob).await, Some(ServerCalendarProblem::NoProjects));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_calendar_that_cannot_be_made_is_not_empty() {
    let server = Server::start(ContentMode::Readable).await;
    let (ann, _, _, project) = three_people(&server).await;
    add(&ann, &project, "Pack").await;
    ann.sync().await;
    for query in [
        format!("@project:{{{}}}", ProjectId::new()),
        "pack @project:nowhere".into(),
    ] {
        let url = create(&ann, &query).await.unwrap();
        let answer = fetch(&url).await;
        assert_eq!(answer.status, 503, "{query}");
        assert!(answer.headers.contains_key("retry-after"));
        assert!(!answer.text.contains("VCALENDAR"));
    }
    let calendars = list(&ann).await;
    assert_eq!(calendars.len(), 2);
    for calendar in &calendars {
        assert_eq!(calendar.problem, Some(ServerCalendarProblem::Condition));
    }

    // 条件を直すと、同じ URL で続く
    let url = create(&ann, &format!("@project:{{{}}}", ProjectId::new()))
        .await
        .unwrap();
    let id = list(&ann).await[2].id.clone();
    let (query, timezone) = ("pack".to_string(), TIMEZONE.to_string());
    server_calendars::use_query(&ann.repositories, &ann.store, &id, query, timezone)
        .await
        .unwrap();
    assert!(fetch(&url).await.text.contains("Pack"));

    // 届いた中身がまだ無い
    let dan = {
        let bob = registered(&server, "Dan", "dan@example.com").await;
        let project = bob.own_project().await.id;
        let doc = SignedDocumentId::for_filename(&DocumentType::Project(project).filename());
        let access = AccessListDraft {
            space: server
                .store
                .create_space(
                    &principal_of(&bob).await,
                    doc,
                    DocumentKind::Project,
                    ContentMode::Readable,
                )
                .await
                .unwrap(),
            doc,
            owner: principal_of(&bob).await,
            members: Vec::new(),
            content: ContentMode::Readable,
            key_epoch: None,
        };
        let key = device_key(&bob);
        let access = AccessList::sign(&key, None, access).unwrap();
        let store = &server.store;
        let person = principal_of(&bob).await;
        store.put_access(&person, &access, None).await.unwrap();
        bob
    };
    let url = create(&dan, "").await.unwrap();
    assert_eq!(fetch(&url).await.status, 503);
    assert_eq!(problem(&dan).await, Some(ServerCalendarProblem::NotReady));
}

pub async fn principal_of(device: &Device) -> Principal {
    let id = device.user().await;
    let user = device.repositories.users.find_by_id(&id).await.unwrap();
    Principal {
        user: id,
        root: KeyId::from_hex(&user.unwrap().signing_root.unwrap()).unwrap(),
    }
}

pub fn device_key(device: &Device) -> SecretKey {
    let names = device.store.names();
    let name = names
        .iter()
        .find(|name| name.starts_with("signing-device-"));
    let secret = device.store.read_secret(name.unwrap()).unwrap().unwrap();
    SecretKey::from_bytes(&secret.try_into().unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_under_a_false_name_stays_out() {
    let server = Server::start(ContentMode::Readable).await;
    let (ann, bob, _, project) = three_people(&server).await;
    let forged = Task {
        updated_by: ann.user().await,
        ..task(&bob, &project, "Forged").await
    };
    let user = ann.user().await;
    // Bob の端末の署名で、Ann が書いたことにする
    task_facades::create_task(&bob.repositories, &project, &forged, &user)
        .await
        .unwrap();
    bob.sync().await;
    let report = ann.sync().await.unwrap();
    assert!(report.received.quarantined_changes > 0, "{report:?}");
    add(&ann, &project, "Real").await;
    ann.sync().await;
    let shown = fresh(&ann, "").await;
    assert_eq!(shown.status, 200);
    assert!(shown.text.contains("Real") && !shown.text.contains("Forged"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_nobody_asked_for_stays_out() {
    let server = Server::start(ContentMode::Readable).await;
    let ann = registered(&server, "Ann", "ann@example.com").await;
    let bob = registered(&server, "Bob", "bob@example.com").await;
    let own = ann.own_project().await.id;
    add(&ann, &own, "Mine").await;
    ann.put_on_server(&own, true).await;
    ann.sync().await;

    // Bob が、断りなく Ann を載せる
    let project = bob.own_project().await.id;
    add(&bob, &project, "Buy this").await;
    bob.put_on_server(&project, true).await;
    bob.sync().await;
    let store = &server.store;
    let (ann_principal, bob_principal) = (principal_of(&ann).await, principal_of(&bob).await);
    let spaces = store.status(&bob_principal).await.unwrap();
    let space = spaces
        .iter()
        .find(|space| space.kind == DocumentKind::Project)
        .unwrap()
        .space;
    let lists = store.access_lists(&bob_principal, space, 0).await.unwrap();
    let last = lists.last().unwrap();
    let draft = AccessListDraft {
        space,
        doc: last.access.doc,
        owner: bob_principal,
        members: vec![AccessMember {
            principal: ann_principal,
            role: MemberRole::Editor,
        }],
        content: ContentMode::Readable,
        key_epoch: None,
    };
    let next = AccessList::sign(&device_key(&bob), Some(last), draft).unwrap();
    store.put_access(&bob_principal, &next, None).await.unwrap();

    let shown = fresh(&ann, "").await;
    assert_eq!(shown.status, 200, "{}", shown.text);
    assert!(shown.text.contains("Mine") && !shown.text.contains("Buy this"));
}

#[tokio::test(flavor = "multi_thread")]
async fn calendars_stop_when_the_server_can_no_longer_read() {
    let server = Server::start(ContentMode::Readable).await;
    let (ann, bob, cid, project) = three_people(&server).await;
    add(&ann, &project, "Pack").await;
    ann.sync().await;
    let url = create(&ann, "").await.unwrap();
    assert_eq!(fetch(&url).await.status, 200);

    let (limits, worker) = (
        ConversionLimits {
            spare_bytes: 0,
            ..ConversionLimits::default()
        },
        Uuid::new_v4(),
    );
    let store = &server.store;
    let ann_principal = principal_of(&ann).await;
    let spaces = store.status(&ann_principal).await.unwrap();
    let space = spaces
        .iter()
        .find(|space| space.kind == DocumentKind::Project)
        .unwrap()
        .space;
    let copy = AssembledCopy {
        seq: 1_000,
        document: b"what the server read".to_vec(),
        held: Vec::new(),
    };
    store.keep_assembled(space, &copy).await.unwrap();
    assert!(store.assembled_copy(space).await.unwrap().is_some());
    let mut texts = Vec::new();
    for to in [ContentMode::Sealed, ContentMode::Readable] {
        store.set_content_target(to).await.unwrap();
        assert_eq!(store.content_status().await.unwrap().calendar_feeds, 1);
        for _ in 0..4 {
            for device in [&ann, &bob, &cid] {
                device.sync().await;
                server_sync::let_server_read(&device.repositories)
                    .await
                    .unwrap();
            }
            while store.convert(worker, &limits).await.unwrap().did_work {}
        }
        store.switch_content(false, &limits).await.unwrap();
        texts.push(fetch(&url).await);
        if to == ContentMode::Sealed {
            assert_eq!(problem(&ann).await, Some(ServerCalendarProblem::Sealed));
            // 前に組み立てたものも残さない。後から書くこともできない
            store.keep_assembled(space, &copy).await.unwrap();
            assert!(store.assembled_copy(space).await.unwrap().is_none());
            let refused = create(&ann, "").await;
            assert!(matches!(refused, Err(ServerSyncError::ContentChanged)));
        }
    }
    assert_eq!(texts[0].status, 404);
    // 片付ける前に戻せば、同じ URL で続く
    assert_eq!(texts[1].status, 200, "{}", texts[1].text);
    assert!(texts[1].text.contains("Pack"));

    store.finalize_content(Duration::ZERO).await.unwrap();
    assert_eq!(list(&ann).await.len(), 1);
    store.set_content_target(ContentMode::Sealed).await.unwrap();
    for _ in 0..4 {
        for device in [&ann, &bob, &cid] {
            device.sync().await;
        }
        while store.convert(worker, &limits).await.unwrap().did_work {}
    }
    store.switch_content(false, &limits).await.unwrap();
    store.finalize_content(Duration::ZERO).await.unwrap();
    assert_eq!(list(&ann).await, []);
}
