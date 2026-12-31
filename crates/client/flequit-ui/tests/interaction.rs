//! Verifies that user actions reach their handlers.
//!
//! The UI shell once rendered correctly while almost nothing responded to a
//! click: several callbacks had no Rust handler, and the ones that did produced
//! no visible change. These tests pin the wiring so that regression is caught
//! without a display.
//!
//! They drive the UI through the accessibility tree, which is also how a screen
//! reader and keyboard navigation reach these controls — so a control that is
//! not reachable here is not operable without a mouse either.

use std::cell::RefCell;
use std::rc::Rc;

use flequit_ui::bindings::BoardColumn;
use flequit_ui::bindings::DueUnit;
use flequit_ui::bindings::{
    AccountUserItem, AccountUserKind, Actions, AddTargetItem, AddTargetProjectItem, AncestorItem,
    AppState, AppWindow, BookmarkedTagItem, CalendarBlock, CalendarChip, CalendarFeedItem,
    CalendarFeedProblem, Capabilities, ColorOption, DeviceKeyItem, DueButtonSetting, DueFilterItem,
    EditorKind, EditorState, FailedSyncChangeItem, FilterHighlight, FilterKind, FolderUserItem,
    GanttRow, GanttRowKind, GanttSpan, HabitCell, HabitMark, HabitRow, Layout, MemberItem,
    MemberRequestItem, PendingDeviceItem, ProjectItem, QuarantineItem, QueryEdit, RecurrenceEnd,
    RecurrenceMonthlyMode, RecurrencePresetSetting, RecurrenceState, RecurrenceUnit,
    RecurrenceWeekOfMonth, ReminderItem, ReminderPresetSetting, ReminderUnit, ScheduleDay,
    ScheduleEdge, ScheduleScale, SearchSuggestion, SearchSuggestionKind, ServerCalendarItem,
    ServerCalendarProblem, ServerContent, ServerLoginItem, ServerProjectItem, SettingsCategory,
    SettingsState, SharedProjectItem, StatusFilterItem, SubTaskItem, SyncProjectItem, TagItem,
    TagManagerStart, TaskItem, TaskListItem, TaskPriority, TaskSort, TaskStatus, TaskView, Theme,
    ThemeMode, WebAccessState,
};
use i_slint_backend_testing::ElementHandle;
use slint::{Brush, Color, ComponentHandle, Model, ModelRc, SharedString, VecModel};

/// Installs the headless backend exactly once per test binary.
fn init_backend() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(i_slint_backend_testing::init_no_event_loop);
}

fn task_list_item(id: &str, name: &str) -> TaskListItem {
    TaskListItem {
        id: SharedString::from(id),
        project_id: SharedString::from("p1"),
        name: SharedString::from(name),
        task_count: 0,
        highlight: FilterHighlight::None,
    }
}

fn project_item(expanded: bool) -> ProjectItem {
    ProjectItem {
        id: SharedString::from("p1"),
        name: SharedString::from("My Tasks"),
        short_label: SharedString::from("My"),
        color: SharedString::default(),
        color_brush: Brush::default(),
        has_color: false,
        is_archived: false,
        expanded,
        task_lists: ModelRc::new(VecModel::from(vec![task_list_item("l1", "Inbox")])),
        highlight: FilterHighlight::None,
        unsent: false,
    }
}

fn task_item(id: &str, title: &str) -> TaskItem {
    TaskItem {
        id: SharedString::from(id),
        project_id: SharedString::from("p1"),
        list_id: SharedString::from("l1"),
        parent_id: SharedString::default(),
        depth: 0,
        title: SharedString::from(title),
        status: TaskStatus::NotStarted,
        priority: TaskPriority::None,
        completed: false,
        due_label: SharedString::default(),
        has_due: false,
        overdue: false,
        due_year: 2026,
        due_month: 9,
        due_day: 6,
        due_hour: 12,
        due_minute: 0,
        is_range_date: false,
        start_label: SharedString::default(),
        has_start: false,
        start_year: 2026,
        start_month: 9,
        start_day: 6,
        start_hour: 12,
        start_minute: 0,
        notes: SharedString::default(),
        tag_labels: ModelRc::new(VecModel::<SharedString>::default()),
        subtasks: ModelRc::new(VecModel::default()),
        subtask_count: 0,
        subtask_done_count: 0,
        ancestors: ModelRc::new(VecModel::default()),
        has_recurrence: false,
        is_habit: false,
        recurrence_unit: RecurrenceUnit::Day,
        recurrence_interval: 1,
        reminders: ModelRc::new(VecModel::from(vec![ReminderItem {
            key: SharedString::from("2026-09-07T12:00:00+00:00"),
            label: SharedString::from("2026-09-07 12:00"),
        }])),
        expanded: false,
        search_dimmed: false,
        matched_subtask_count: 0,
        search_match: false,
    }
}

/// A subtask of the test task "t1", as its parent's pane lists it.
fn subtask_item(id: &str, title: &str) -> SubTaskItem {
    SubTaskItem {
        id: SharedString::from(id),
        title: SharedString::from(title),
        completed: false,
        due_label: SharedString::default(),
        has_due: false,
        overdue: false,
        subtask_count: 0,
    }
}

/// The same subtask as a task of its own: a row below "t1", or the subject
/// of the detail pane.
fn subtask_task_item(id: &str, title: &str) -> TaskItem {
    TaskItem {
        parent_id: SharedString::from("t1"),
        depth: 1,
        ancestors: ModelRc::new(VecModel::from(vec![AncestorItem {
            id: SharedString::from("t1"),
            title: SharedString::from("Buy milk"),
        }])),
        reminders: ModelRc::new(VecModel::default()),
        ..task_item(id, title)
    }
}

/// A weekly draft, as the ViewModel would publish it when the editor opens.
fn recurrence_state(task_id: &str) -> RecurrenceState {
    RecurrenceState {
        task_id: SharedString::from(task_id),
        enabled: true,
        unit: RecurrenceUnit::Week,
        interval: 1,
        sunday: false,
        monday: false,
        tuesday: false,
        wednesday: false,
        thursday: false,
        friday: false,
        saturday: false,
        monthly_mode: RecurrenceMonthlyMode::SameDay,
        day_of_month: 6,
        week_of_month: RecurrenceWeekOfMonth::First,
        weekday_of_month: 0,
        end_kind: RecurrenceEnd::Never,
        end_year: 2026,
        end_month: 9,
        end_day: 6,
        max_occurrences: 10,
        preview_count: 5,
    }
}

fn tag_item(id: &str, name: &str, bookmarked: bool, assigned: bool) -> TagItem {
    TagItem {
        id: SharedString::from(id),
        project_id: SharedString::from("p1"),
        name: SharedString::from(name),
        color: SharedString::from("#4c6ef5"),
        color_brush: Color::from_rgb_u8(0x4c, 0x6e, 0xf5).into(),
        has_color: true,
        bookmarked,
        assigned,
    }
}

fn bookmarked_tag_item(id: &str, name: &str) -> BookmarkedTagItem {
    BookmarkedTagItem {
        id: SharedString::from(id),
        project_id: SharedString::from("p1"),
        name: SharedString::from(name),
        color_brush: Color::from_rgb_u8(0x4c, 0x6e, 0xf5).into(),
        has_color: true,
        highlight: FilterHighlight::None,
    }
}

/// Builds a window with content in place and the loading veil down.
///
/// `show()` is required: repeated rows (`for` blocks) are only instantiated once
/// the item tree has been laid out, and until then the accessibility tree is
/// empty.
fn window_with_content() -> AppWindow {
    init_backend();
    let window = AppWindow::new().expect("failed to create the window");
    // Assertions compare against English labels, so pin the locale: otherwise the
    // result depends on the developer's system language.
    // Must run after the first component exists; that is a Slint requirement.
    slint::select_bundled_translation("en").expect("no bundled English translation");
    window.show().expect("failed to show the window");
    let state = window.global::<AppState>();
    state.set_loading(false);
    state.set_projects(ModelRc::new(VecModel::from(vec![project_item(true)])));
    state.set_tasks(ModelRc::new(VecModel::from(vec![task_item(
        "t1", "Buy milk",
    )])));
    state.set_due_filters(ModelRc::new(VecModel::from(vec![DueFilterItem {
        key: SharedString::from("today"),
        label: SharedString::from("today"),
        query: SharedString::from("@today"),
        count: 0,
        visible: true,
        custom_value: 0,
        custom_unit: DueUnit::Day,
        highlight: FilterHighlight::None,
        name: SharedString::new(),
    }])));
    window
        .global::<SettingsState>()
        .set_due_buttons(ModelRc::new(VecModel::from(vec![DueButtonSetting {
            key: SharedString::from("today"),
            visible: true,
            name: SharedString::new(),
        }])));
    let settings = window.global::<SettingsState>();
    settings.set_timezone("UTC".into());
    settings.set_datetime_format_names(ModelRc::new(VecModel::from(vec![
        "Default".into(),
        "Japan (24-hour)".into(),
        "United States (24-hour)".into(),
        "ISO 8601".into(),
        "Custom".into(),
    ])));
    settings.set_datetime_format_ids(ModelRc::new(VecModel::from(vec![
        "-1".into(),
        "jp-0".into(),
        "en-0".into(),
        "iso-0".into(),
        "-2".into(),
    ])));
    settings.set_datetime_format_values(ModelRc::new(VecModel::from(vec![
        "".into(),
        "%Y年%m月%d日 %H:%M:%S".into(),
        "%m/%d/%Y %H:%M:%S".into(),
        "%Y-%m-%dT%H:%M:%S%:z".into(),
        "".into(),
    ])));
    settings.set_datetime_format_kinds(ModelRc::new(VecModel::from(vec![
        "default".into(),
        "preset".into(),
        "preset".into(),
        "preset".into(),
        "custom".into(),
    ])));
    state.set_project_colors(ModelRc::new(VecModel::from(vec![ColorOption {
        value: SharedString::from("#4c6ef5"),
        swatch: Color::from_rgb_u8(0x4c, 0x6e, 0xf5).into(),
    }])));
    window
}

type FilterLog = Rc<RefCell<Vec<(FilterKind, String, QueryEdit)>>>;

/// Records every query edit a sidebar item sends.
fn record_filters(window: &AppWindow) -> FilterLog {
    let seen: FilterLog = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&seen);
    window
        .global::<Actions>()
        .on_apply_filter(move |kind, key, edit| {
            log.borrow_mut().push((kind, key.to_string(), edit))
        });
    seen
}

/// Lists every labelled control, for diagnosing a failed lookup.
fn accessible_labels(window: &AppWindow) -> Vec<String> {
    i_slint_backend_testing::ElementQuery::from_root(window)
        .match_descendants()
        .find_all()
        .into_iter()
        .filter_map(|e| e.accessible_label().map(|l| l.to_string()))
        .filter(|l| !l.is_empty())
        .collect()
}

/// Activates the first control carrying `label`; reports whether it was found.
///
/// Mirrors what a screen reader or keyboard activation does.
fn activate(window: &AppWindow, label: &str) -> bool {
    match ElementHandle::find_by_accessible_label(window, label).next() {
        Some(element) => {
            element.invoke_accessible_default_action();
            true
        }
        None => false,
    }
}

fn set_value(window: &AppWindow, label: &str, value: &str) {
    let input = ElementHandle::find_by_accessible_label(window, label)
        .find(|element| element.accessible_value().is_some())
        .unwrap_or_else(|| panic!("input {label:?} is not reachable"));
    input.set_accessible_value(value);
    settle();
    assert_eq!(input.accessible_value().as_deref(), Some(value));
}

/// Runs pending `changed` handlers.
///
/// Without an event loop nothing else does, so a property written from a test
/// would never reach the handlers a real interaction would trigger.
fn settle() {
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::ZERO);
}

/// Sends one key press and release, the way a keyboard user reaches a control.
///
/// Tab traversal and Space activation are handled by Slint itself, so they can
/// only be exercised through real key events, not through the accessibility
/// actions the other helpers use.
fn press_key(window: &AppWindow, key: char) {
    let text = SharedString::from(key.to_string());
    window
        .window()
        .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
    window
        .window()
        .dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
    settle();
}

/// Steps a control that supports incremental adjustment, such as a drag handle.
///
/// This is the path a keyboard or screen reader takes when a pointer drag is
/// not available, so it is also the only way to exercise reordering headlessly.
fn adjust(window: &AppWindow, label: &str, forward: bool) -> bool {
    match ElementHandle::find_by_accessible_label(window, label).next() {
        Some(element) => {
            if forward {
                element.invoke_accessible_increment_action();
            } else {
                element.invoke_accessible_decrement_action();
            }
            true
        }
        None => false,
    }
}

/// Resizes the real window and lets the shell publish the new width.
///
/// `Layout.window-width` follows `Window.width`, so setting the size is what a
/// resize does; writing the global directly would leave the actual geometry at
/// the default and put hit testing at coordinates the layout never used.
fn resize(window: &AppWindow, width: f32, height: f32) {
    window
        .window()
        .set_size(slint::LogicalSize::new(width, height));
    settle();
}

/// Clicks the first control carrying `label` with a pointer press and release
/// at the element's centre; reports whether such a control exists.
///
/// Unlike [`activate`], this goes through Slint's hit testing: the events land
/// on whichever element is topmost at that point. A control that is covered by
/// a modal scrim, or that has collapsed to zero size, therefore does not
/// respond — which is the property these tests are for.
fn click(window: &AppWindow, label: &str) -> bool {
    match ElementHandle::find_by_accessible_label(window, label).next() {
        Some(element) => {
            element.mock_single_click(slint::platform::PointerEventButton::Left);
            settle();
            true
        }
        None => false,
    }
}

/// Opens a `SelectField` and chooses its next option through its accessible
/// adjustment action. Popup contents have their own item tree, so this is the
/// keyboard and screen-reader path to the same selection function.
fn select_next_option(window: &AppWindow, field_label: &str) {
    let field = ElementHandle::find_by_accessible_label(window, field_label)
        .next()
        .unwrap_or_else(|| panic!("select field {field_label:?} is not reachable"));
    field.invoke_accessible_default_action();
    settle();
    field.invoke_accessible_increment_action();
    settle();
}

fn selecting_a_project_reaches_its_handler() {
    let window = window_with_content();
    let seen = record_filters(&window);

    assert!(
        activate(&window, "My Tasks"),
        "the project row is not reachable through the accessibility tree"
    );
    assert_eq!(
        seen.borrow().as_slice(),
        [(FilterKind::Project, "p1".to_string(), QueryEdit::Click)]
    );
}

fn selecting_a_task_list_reaches_its_handler() {
    let window = window_with_content();
    let seen = record_filters(&window);

    assert!(
        activate(&window, "Inbox"),
        "the task list row is not reachable"
    );
    assert_eq!(
        seen.borrow().as_slice(),
        [(FilterKind::TaskList, "l1".to_string(), QueryEdit::Click)]
    );
}

fn a_due_filter_reaches_its_handler() {
    let window = window_with_content();
    let seen = record_filters(&window);

    assert!(
        activate(&window, "Today"),
        "the due filter is not reachable"
    );
    assert!(
        activate(&window, "Open"),
        "the state filter is not reachable"
    );
    assert_eq!(
        seen.borrow().as_slice(),
        [
            (FilterKind::Due, "today".to_string(), QueryEdit::Click),
            (FilterKind::Status, "open".to_string(), QueryEdit::Click),
        ]
    );
}

/// A modifier held while clicking turns the click into AND or OR.
fn modifier_clicks_combine_sidebar_items() {
    use slint::LogicalPosition;
    use slint::platform::{Key, PointerEventButton, WindowEvent};

    let window = window_with_content();
    resize(&window, 1200.0, 800.0);
    let seen = record_filters(&window);
    let element = ElementHandle::find_by_accessible_label(&window, "My Tasks")
        .next()
        .expect("the project row is in the element tree");
    let position = element.absolute_position();
    let size = element.size();
    let centre = LogicalPosition::new(
        position.x + size.width / 2.0,
        position.y + size.height / 2.0,
    );

    for (key, expected) in [
        (Key::Control, QueryEdit::ToggleAnd),
        (Key::Alt, QueryEdit::ToggleOr),
    ] {
        let adapter = window.window();
        adapter.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        adapter.dispatch_event(WindowEvent::PointerPressed {
            position: centre,
            button: PointerEventButton::Left,
        });
        adapter.dispatch_event(WindowEvent::PointerReleased {
            position: centre,
            button: PointerEventButton::Left,
        });
        adapter.dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        settle();
        assert_eq!(
            seen.borrow().last(),
            Some(&(FilterKind::Project, "p1".to_string(), expected)),
            "holding {key:?} while clicking"
        );
    }
}

/// Tab reaches every sidebar item, and Enter works as the click does,
/// modifiers included.
fn sidebar_items_work_from_the_keyboard() {
    use slint::platform::{Key, WindowEvent};

    let window = window_with_content();
    resize(&window, 1200.0, 800.0);
    let state = window.global::<AppState>();
    state.set_status_filters(ModelRc::new(VecModel::from(vec![StatusFilterItem {
        key: "open".into(),
        count: 0,
        highlight: FilterHighlight::None,
    }])));
    state.set_bookmarked_tags(ModelRc::new(VecModel::from(vec![bookmarked_tag_item(
        "g1", "shopping",
    )])));
    let seen = record_filters(&window);
    let toggled = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let toggled = Rc::clone(&toggled);
        window
            .global::<Actions>()
            .on_toggle_project_expansion(move |id| toggled.borrow_mut().push(id.to_string()));
    }

    // A click leaves the focus on the item, so Tab continues from there.
    click(&window, "Filter by tag shopping");
    let tab = |times: usize| {
        for _ in 0..times {
            press_key(&window, Key::Tab.into());
        }
    };
    let assert_filtered = |kind, key: &str| {
        press_key(&window, Key::Return.into());
        assert_eq!(
            seen.borrow().last(),
            Some(&(kind, key.to_string(), QueryEdit::Click))
        );
        seen.borrow_mut().clear();
    };
    assert_filtered(FilterKind::Tag, "shopping");
    // Over the "New project" button to the chevron, a stop of its own.
    tab(2);
    press_key(&window, ' ');
    assert_eq!(toggled.borrow().as_slice(), ["p1"]);
    tab(1);
    assert_filtered(FilterKind::Project, "p1");
    // Over the project's edit and add buttons.
    tab(3);
    assert_filtered(FilterKind::TaskList, "l1");

    click(&window, "Today");
    assert_filtered(FilterKind::Due, "today");
    tab(1);
    assert_filtered(FilterKind::Status, "open");

    for (modifier, expected) in [
        (Key::Control, QueryEdit::ToggleAnd),
        (Key::Alt, QueryEdit::ToggleOr),
    ] {
        let adapter = window.window();
        adapter.dispatch_event(WindowEvent::KeyPressed {
            text: modifier.into(),
        });
        press_key(&window, Key::Return.into());
        adapter.dispatch_event(WindowEvent::KeyReleased {
            text: modifier.into(),
        });
        settle();
        assert_eq!(
            seen.borrow().last(),
            Some(&(FilterKind::Status, "open".to_string(), expected)),
            "Enter with {modifier:?}"
        );
    }
}

fn a_task_row_can_be_selected_and_completed() {
    let window = window_with_content();

    let selected = Rc::new(RefCell::new(Vec::<String>::new()));
    let toggled = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let selected = Rc::clone(&selected);
        window
            .global::<Actions>()
            .on_select_task(move |id| selected.borrow_mut().push(id.to_string()));
        let toggled = Rc::clone(&toggled);
        window
            .global::<Actions>()
            .on_toggle_task_completed(move |id| toggled.borrow_mut().push(id.to_string()));
    }

    // Both the row (select) and its checkbox (complete) carry the task title,
    // so activate every match and assert each handler saw exactly one call.
    let mut found = 0;
    for element in ElementHandle::find_by_accessible_label(&window, "Buy milk") {
        element.invoke_accessible_default_action();
        found += 1;
    }
    assert!(
        found >= 2,
        "expected a selectable row and a checkbox, found {found}"
    );

    assert_eq!(selected.borrow().as_slice(), ["t1"]);
    assert_eq!(toggled.borrow().as_slice(), ["t1"]);
}

fn expanding_a_project_reaches_its_handler() {
    let window = window_with_content();
    let seen = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let seen = Rc::clone(&seen);
        window
            .global::<Actions>()
            .on_toggle_project_expansion(move |id| seen.borrow_mut().push(id.to_string()));
    }

    assert!(
        activate(&window, "Expand My Tasks"),
        "the project chevron is not reachable; expansion would need a double click"
    );
    assert_eq!(seen.borrow().as_slice(), ["p1"]);
}

fn a_search_suggestion_reaches_its_handler() {
    let window = window_with_content();
    window
        .global::<AppState>()
        .set_search_suggestions(ModelRc::new(VecModel::from(vec![SearchSuggestion {
            label: SharedString::from("@today"),
            kind: SearchSuggestionKind::Due,
            detail: SharedString::from("today"),
            ..SearchSuggestion::default()
        }])));

    let searches = Rc::new(RefCell::new(Vec::<String>::new()));
    let chosen = Rc::new(RefCell::new(Vec::<i32>::new()));
    {
        let searches = Rc::clone(&searches);
        window
            .global::<Actions>()
            .on_search_changed(move |query| searches.borrow_mut().push(query.to_string()));
        let chosen = Rc::clone(&chosen);
        window
            .global::<Actions>()
            .on_search_suggestion_chosen(move |index| chosen.borrow_mut().push(index));
    }

    set_value(&window, "Search tasks", "@to");
    assert!(
        activate(&window, "Use search suggestion @today"),
        "the search suggestion is not reachable: {:?}",
        accessible_labels(&window)
    );
    assert_eq!(searches.borrow().as_slice(), ["@to"]);
    assert_eq!(chosen.borrow().as_slice(), [0]);
}

/// Suggestions appear under the field without taking keyboard focus from it.
///
/// A `PopupWindow` grabs focus when shown, which pulled the caret out of the
/// field after the first `@`. Typing on, moving the caret and picking with the
/// arrow keys must all keep working from the field.
fn search_suggestions_leave_focus_in_the_field() {
    use slint::platform::Key;

    let window = window_with_content();
    let state = window.global::<AppState>();
    let searches = Rc::new(RefCell::new(Vec::<String>::new()));
    let chosen = Rc::new(RefCell::new(Vec::<i32>::new()));
    {
        let searches = Rc::clone(&searches);
        let weak = window.as_weak();
        window.global::<Actions>().on_search_changed(move |query| {
            searches.borrow_mut().push(query.to_string());
            // Suggestions arrive while typing, as the ViewModel publishes them.
            if let Some(window) = weak.upgrade() {
                let suggestion = |label: &str| SearchSuggestion {
                    label: SharedString::from(label),
                    kind: SearchSuggestionKind::Due,
                    ..SearchSuggestion::default()
                };
                window
                    .global::<AppState>()
                    .set_search_suggestions(ModelRc::new(VecModel::from(vec![
                        suggestion("@today"),
                        suggestion("@tomorrow"),
                    ])));
            }
        });
        let chosen = Rc::clone(&chosen);
        window
            .global::<Actions>()
            .on_search_suggestion_chosen(move |index| chosen.borrow_mut().push(index));
    }

    state.set_focus_search_request(state.get_focus_search_request() + 1);
    settle();
    press_key(&window, '@');
    press_key(&window, 't');
    // Left moves the caret inside the field, so the next letter lands before `t`.
    press_key(&window, char::from(Key::LeftArrow));
    press_key(&window, 'o');
    assert_eq!(searches.borrow().as_slice(), ["@", "@t", "@ot"]);

    press_key(&window, char::from(Key::DownArrow));
    press_key(&window, char::from(slint::platform::Key::Return));
    assert_eq!(
        chosen.borrow().as_slice(),
        [1],
        "Down then Enter picks the second suggestion"
    );
}

/// A name that fits several targets opens a list to pick from.
fn search_candidates_open_and_reach_their_handler() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    let chosen = Rc::new(RefCell::new(Vec::<i32>::new()));
    {
        let chosen = Rc::clone(&chosen);
        window
            .global::<Actions>()
            .on_search_candidate_chosen(move |index| chosen.borrow_mut().push(index));
    }

    state.set_search_ambiguous("@山田".into());
    state.set_search_candidates(ModelRc::new(VecModel::from(vec![
        SearchSuggestion {
            label: SharedString::from("@山田"),
            kind: SearchSuggestionKind::Project,
            ..SearchSuggestion::default()
        },
        SearchSuggestion {
            label: SharedString::from("@山田 "),
            kind: SearchSuggestionKind::User,
            detail: SharedString::from("@yamada"),
            ..SearchSuggestion::default()
        },
    ])));
    state.set_search_candidates_request(state.get_search_candidates_request() + 1);
    settle();

    assert!(
        activate(&window, "Use search suggestion @山田 "),
        "the candidate list did not open: {:?}",
        accessible_labels(&window)
    );
    assert_eq!(chosen.borrow().as_slice(), [1]);
    assert!(
        ElementHandle::find_by_accessible_label(&window, "Choose what @山田 means")
            .next()
            .is_some(),
        "the warning that reopens the list is missing"
    );
}

fn project_and_task_list_management_reaches_its_handlers() {
    let window = window_with_content();
    let created_projects = Rc::new(RefCell::new(Vec::<(String, String)>::new()));
    let updated_projects = Rc::new(RefCell::new(Vec::<(String, String, String)>::new()));
    let archived_projects = Rc::new(RefCell::new(Vec::<(String, bool)>::new()));
    let deleted_projects = Rc::new(RefCell::new(Vec::<String>::new()));
    let created_lists = Rc::new(RefCell::new(Vec::<(String, String)>::new()));
    let updated_lists = Rc::new(RefCell::new(Vec::<(String, String)>::new()));
    let deleted_lists = Rc::new(RefCell::new(Vec::<String>::new()));
    let archived_toggles = Rc::new(RefCell::new(0usize));

    {
        let seen = Rc::clone(&created_projects);
        window
            .global::<Actions>()
            .on_create_project(move |name, color| {
                seen.borrow_mut()
                    .push((name.to_string(), color.to_string()));
            });
        let seen = Rc::clone(&updated_projects);
        window
            .global::<Actions>()
            .on_update_project(move |id, name, color| {
                seen.borrow_mut()
                    .push((id.to_string(), name.to_string(), color.to_string()));
            });
        let seen = Rc::clone(&archived_projects);
        window
            .global::<Actions>()
            .on_archive_project(move |id, archived| {
                seen.borrow_mut().push((id.to_string(), archived));
            });
        let seen = Rc::clone(&deleted_projects);
        window
            .global::<Actions>()
            .on_delete_project(move |id| seen.borrow_mut().push(id.to_string()));
        let seen = Rc::clone(&created_lists);
        window
            .global::<Actions>()
            .on_create_task_list(move |project_id, name| {
                seen.borrow_mut()
                    .push((project_id.to_string(), name.to_string()));
            });
        let seen = Rc::clone(&updated_lists);
        window
            .global::<Actions>()
            .on_update_task_list(move |id, name| {
                seen.borrow_mut().push((id.to_string(), name.to_string()));
            });
        let seen = Rc::clone(&deleted_lists);
        window
            .global::<Actions>()
            .on_delete_task_list(move |id| seen.borrow_mut().push(id.to_string()));
        let seen = Rc::clone(&archived_toggles);
        window
            .global::<Actions>()
            .on_toggle_archived_projects(move || *seen.borrow_mut() += 1);
    }

    assert!(activate(&window, "New project"));
    settle();
    set_value(&window, "Name", "Work");
    assert!(activate(&window, "Colour #4c6ef5"));
    assert!(activate(&window, "Save"));
    assert_eq!(
        created_projects.borrow().as_slice(),
        [("Work".to_string(), "#4c6ef5".to_string())]
    );

    assert!(activate(&window, "Edit My Tasks"));
    settle();
    set_value(&window, "Name", "Personal");
    assert!(activate(&window, "Save"));
    assert_eq!(
        updated_projects.borrow().as_slice(),
        [("p1".to_string(), "Personal".to_string(), String::new())]
    );

    assert!(activate(&window, "Edit My Tasks"));
    settle();
    assert!(activate(&window, "Archive"));
    assert_eq!(
        archived_projects.borrow().as_slice(),
        [("p1".to_string(), true)]
    );

    assert!(activate(&window, "Add a list to My Tasks"));
    settle();
    set_value(&window, "Name", "Next");
    assert!(activate(&window, "Save"));
    assert_eq!(
        created_lists.borrow().as_slice(),
        [("p1".to_string(), "Next".to_string())]
    );

    assert!(activate(&window, "Edit Inbox"));
    settle();
    set_value(&window, "Name", "Later");
    assert!(activate(&window, "Save"));
    assert_eq!(
        updated_lists.borrow().as_slice(),
        [("l1".to_string(), "Later".to_string())]
    );

    assert!(activate(&window, "Edit Inbox"));
    settle();
    assert!(activate(&window, "Delete"));
    settle();
    assert!(activate(&window, "Delete for good"));
    assert_eq!(deleted_lists.borrow().as_slice(), ["l1"]);

    assert!(activate(&window, "Edit My Tasks"));
    settle();
    assert!(activate(&window, "Delete"));
    settle();
    assert!(activate(&window, "Delete for good"));
    assert_eq!(deleted_projects.borrow().as_slice(), ["p1"]);

    assert!(activate(&window, "Show archived projects"));
    assert_eq!(*archived_toggles.borrow(), 1);
}

fn the_settings_dialog_reaches_its_handlers() {
    let window = window_with_content();
    let week_starts = Rc::new(RefCell::new(Vec::<String>::new()));
    let vim_modes = Rc::new(RefCell::new(Vec::<bool>::new()));
    let due_buttons = Rc::new(RefCell::new(Vec::<(String, bool)>::new()));
    let custom_due_filters = Rc::new(RefCell::new(Vec::<(i32, DueUnit, String)>::new()));
    let searches = Rc::new(RefCell::new(Vec::<String>::new()));
    let themes = Rc::new(RefCell::new(Vec::<ThemeMode>::new()));
    let timezones = Rc::new(RefCell::new(Vec::<String>::new()));
    let timezone_queries = Rc::new(RefCell::new(Vec::<String>::new()));
    let datetime_formats = Rc::new(RefCell::new(Vec::<String>::new()));
    let custom_formats = Rc::new(RefCell::new(Vec::<(String, String)>::new()));
    {
        let weak = window.as_weak();
        window.global::<Actions>().on_open_settings(move || {
            if let Some(window) = weak.upgrade() {
                let settings = window.global::<SettingsState>();
                settings.set_open(true);
                settings.set_selected_category(flequit_ui::bindings::SettingsCategory::Basic);
                settings.set_compact_detail_open(false);
            }
        });
        let weak = window.as_weak();
        window.global::<Actions>().on_close_settings(move || {
            if let Some(window) = weak.upgrade() {
                window.global::<SettingsState>().set_open(false);
            }
        });
        let weak = window.as_weak();
        window
            .global::<Actions>()
            .on_select_settings_category(move |category| {
                if let Some(window) = weak.upgrade() {
                    let settings = window.global::<SettingsState>();
                    settings.set_selected_category(category);
                    settings.set_compact_detail_open(true);
                }
            });
        let seen = Rc::clone(&week_starts);
        window
            .global::<Actions>()
            .on_update_week_start(move |value| seen.borrow_mut().push(value.to_string()));
        let seen = Rc::clone(&vim_modes);
        window
            .global::<Actions>()
            .on_update_vim_mode(move |enabled| seen.borrow_mut().push(enabled));
        let seen = Rc::clone(&searches);
        window
            .global::<Actions>()
            .on_search_settings(move |query, _, _, _, _, _| {
                seen.borrow_mut().push(query.to_string());
            });
        let seen = Rc::clone(&due_buttons);
        window
            .global::<Actions>()
            .on_update_due_button(move |key, visible| {
                seen.borrow_mut().push((key.to_string(), visible));
            });
        let seen = Rc::clone(&custom_due_filters);
        window
            .global::<Actions>()
            .on_add_custom_due_filter(move |value, unit, name| {
                seen.borrow_mut().push((value, unit, name.to_string()));
            });
        let seen = Rc::clone(&themes);
        window
            .global::<Actions>()
            .on_update_theme_mode(move |mode| seen.borrow_mut().push(mode));
        let seen = Rc::clone(&timezones);
        window
            .global::<Actions>()
            .on_update_timezone(move |value| seen.borrow_mut().push(value.to_string()));
        let seen = Rc::clone(&timezone_queries);
        let weak = window.as_weak();
        window
            .global::<Actions>()
            .on_filter_timezones(move |query| {
                seen.borrow_mut().push(query.to_string());
                // Stands in for the ViewModel so the dropdown has something to pick.
                if let Some(window) = weak.upgrade() {
                    window
                        .global::<SettingsState>()
                        .set_timezone_options(ModelRc::new(VecModel::from(vec![
                            SharedString::from("Asia/Tokyo"),
                        ])));
                }
            });
        let seen = Rc::clone(&datetime_formats);
        window
            .global::<Actions>()
            .on_update_datetime_format(move |value| seen.borrow_mut().push(value.to_string()));
        let seen = Rc::clone(&custom_formats);
        window
            .global::<Actions>()
            .on_add_datetime_format(move |name, value| {
                seen.borrow_mut()
                    .push((name.to_string(), value.to_string()));
            });
        window
            .global::<Actions>()
            .on_datetime_format_index(|value| if value == "%d/%m/%Y" { 4 } else { 0 });
        window
            .global::<Actions>()
            .on_preview_datetime(|_, _, _, _, _, _| "2026-09-06 12:00".into());
    }

    assert!(activate(&window, "Open account menu"));
    settle();
    assert!(
        activate(&window, "Settings"),
        "the settings button is not reachable; labelled controls: {:?}",
        accessible_labels(&window)
    );
    settle();
    assert!(window.global::<SettingsState>().get_open());
    set_value(&window, "Search settings", "font");
    assert_eq!(searches.borrow().as_slice(), ["font"]);
    assert!(activate(&window, "Monday"));
    assert_eq!(week_starts.borrow().as_slice(), ["monday"]);
    assert!(activate(
        &window,
        "Enable Vim task navigation (j/k and g/G)"
    ));
    assert_eq!(vim_modes.borrow().as_slice(), [true]);
    assert!(activate(&window, "Show Today due filter"));
    assert_eq!(
        due_buttons.borrow().as_slice(),
        [("today".to_string(), false)]
    );
    // The add form is folded away until asked for.
    assert!(
        ElementHandle::find_by_accessible_label(&window, "Due filter amount")
            .next()
            .is_none()
    );
    assert!(activate(&window, "Add due filter"));
    settle();
    set_value(&window, "Due filter name", "今期");
    assert!(activate(&window, "Save due filter"));
    settle();
    assert_eq!(
        custom_due_filters.borrow().as_slice(),
        [(5, DueUnit::Day, "今期".to_string())]
    );
    assert!(
        ElementHandle::find_by_accessible_label(&window, "Save due filter")
            .next()
            .is_none(),
        "saving folds the form away again"
    );
    // A horizon shorter than a day is added the same way, with a unit picked
    // first. Without a name the default label is used.
    assert!(activate(&window, "Add due filter"));
    settle();
    assert!(activate(&window, "Minutes"));
    assert!(activate(&window, "Save due filter"));
    assert_eq!(
        custom_due_filters.borrow().last(),
        Some(&(5, DueUnit::Minute, String::new()))
    );

    assert!(activate(&window, "Date and time"));
    settle();
    // The timezone field narrows the list as you type; only picking an entry
    // out of the dropdown commits it, so a half-typed name is never stored.
    set_value(&window, "Timezone", "Asia/T");
    settle();
    assert_eq!(timezone_queries.borrow().as_slice(), ["Asia/T"]);
    assert!(timezones.borrow().is_empty());
    assert!(
        activate(&window, "Asia/Tokyo"),
        "the filtered timezone is not reachable; labelled controls: {:?}",
        accessible_labels(&window)
    );
    assert_eq!(timezones.borrow().as_slice(), ["Asia/Tokyo"]);
    set_value(&window, "Current date and time format", "%Y/%m/%d");
    assert_eq!(datetime_formats.borrow().as_slice(), ["%Y/%m/%d"]);
    set_value(&window, "Test date and time format", "%d/%m/%Y");
    // The drag step pushes the custom format below the fold.
    scroll_settings_to(&window, "Custom format name");
    set_value(&window, "Custom format name", "European");
    scroll_settings_to(&window, "Add custom format");
    assert!(activate(&window, "Add custom format"));
    assert_eq!(
        custom_formats.borrow().as_slice(),
        [("European".to_string(), "%d/%m/%Y".to_string())]
    );

    assert!(activate(&window, "Appearance"));
    settle();
    assert!(activate(&window, "Use Dark theme"));
    assert_eq!(themes.borrow().as_slice(), [ThemeMode::Dark]);
    assert!(activate(&window, "Close settings"));
    assert!(!window.global::<SettingsState>().get_open());

    window.global::<Layout>().set_window_width(480.0);
    assert!(activate(&window, "Open menu"));
    assert!(activate(&window, "Open account menu"));
    settle();
    assert!(activate(&window, "Settings"));
    settle();
    assert!(activate(&window, "Account"));
    settle();
    assert!(
        ElementHandle::find_by_accessible_label(&window, "Back to settings categories")
            .next()
            .is_some(),
        "compact settings did not enter the detail level"
    );
    assert!(activate(&window, "Back to settings categories"));
    assert!(!window.global::<SettingsState>().get_compact_detail_open());
}

fn the_account_menu_reaches_its_destinations() {
    let window = window_with_content();
    let settings_opened = Rc::new(RefCell::new(0));
    let categories = Rc::new(RefCell::new(Vec::<SettingsCategory>::new()));
    let help_opened = Rc::new(RefCell::new(0));
    window
        .global::<SettingsState>()
        .set_account_name("Alice".into());

    {
        let count = Rc::clone(&settings_opened);
        window
            .global::<Actions>()
            .on_open_settings(move || *count.borrow_mut() += 1);
        let seen = Rc::clone(&categories);
        window
            .global::<Actions>()
            .on_select_settings_category(move |category| seen.borrow_mut().push(category));
        let count = Rc::clone(&help_opened);
        window
            .global::<Actions>()
            .on_open_help(move || *count.borrow_mut() += 1);
    }

    assert!(activate(&window, "Open account menu"));
    settle();
    assert!(activate(&window, "Settings"));
    assert_eq!(*settings_opened.borrow(), 1);

    assert!(activate(&window, "Open account menu"));
    settle();
    assert!(activate(&window, "Account settings"));
    assert_eq!(*settings_opened.borrow(), 2);
    assert_eq!(categories.borrow().as_slice(), [SettingsCategory::Account]);

    assert!(activate(&window, "Open account menu"));
    settle();
    assert!(activate(&window, "Help"));
    assert_eq!(*help_opened.borrow(), 1);
}

fn task_list_empty_states_offer_a_next_action() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    state.set_tasks(ModelRc::new(VecModel::default()));

    let searches = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let seen = Rc::clone(&searches);
        let weak = window.as_weak();
        window.global::<Actions>().on_search_changed(move |query| {
            seen.borrow_mut().push(query.to_string());
            if let Some(window) = weak.upgrade() {
                window.global::<AppState>().set_search_query(query);
            }
        });
    }

    state.set_search_query("missing".into());
    settle();
    assert!(activate(&window, "Clear search"));
    assert_eq!(searches.borrow().as_slice(), [""]);

    state.set_projects(ModelRc::new(VecModel::default()));
    state.set_selected_project_id(SharedString::default());
    state.set_add_target(SharedString::default());
    settle();
    assert!(activate(&window, "Create project"));
    assert!(state.get_editor_open());
    assert_eq!(state.get_editor().kind, EditorKind::Project);

    // A project takes tasks even before it has a list.
    state.set_editor_open(false);
    state.set_projects(ModelRc::new(VecModel::from(vec![project_item(true)])));
    state.set_selected_project_id("p1".into());
    state.set_add_target("project:p1".into());
    settle();
    assert!(activate(&window, "Add your first task"));
    assert!(
        ElementHandle::find_by_accessible_label(&window, "Add a task")
            .next()
            .is_some()
    );
}

fn notification_permission_can_be_requested_from_settings() {
    let window = window_with_content();
    window.global::<Capabilities>().set_local_notification(true);
    window.global::<SettingsState>().set_open(true);
    settle();
    scroll_settings_to(&window, "Allow notifications");

    let requests = Rc::new(RefCell::new(0));
    {
        let requests = Rc::clone(&requests);
        window
            .global::<Actions>()
            .on_request_notification_permission(move || *requests.borrow_mut() += 1);
    }

    assert!(
        activate(&window, "Allow notifications"),
        "the notification permission button is not reachable: {:?}",
        accessible_labels(&window)
    );
    assert_eq!(*requests.borrow(), 1);
}

fn adding_a_subtask_reaches_its_handler() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    let task = state
        .get_tasks()
        .row_data(0)
        .expect("the test task should exist");
    state.set_selected_task_id(task.id.clone());
    state.set_selected_task(task);
    state.set_has_selected_task(true);

    let seen = Rc::new(RefCell::new(Vec::<(String, String)>::new()));
    {
        let seen = Rc::clone(&seen);
        window
            .global::<Actions>()
            .on_add_subtask(move |task_id, title| {
                seen.borrow_mut()
                    .push((task_id.to_string(), title.to_string()));
            });
    }

    let input = ElementHandle::find_by_accessible_label(&window, "New subtask title")
        .next()
        .expect("the subtask input is not reachable");
    input.set_accessible_value("Pick up bread");
    assert!(
        activate(&window, "Add a subtask"),
        "the add-subtask button is not reachable"
    );
    assert_eq!(
        seen.borrow().as_slice(),
        [("t1".to_string(), "Pick up bread".to_string())]
    );
}

fn the_due_date_editor_is_reachable() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    let mut task = state
        .get_tasks()
        .row_data(0)
        .expect("the test task should exist");
    task.has_due = true;
    task.due_label = SharedString::from("2026-09-06 12:00");
    state.set_selected_task_id(task.id.clone());
    state.set_selected_task(task);
    state.set_has_selected_task(true);

    let cleared = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let cleared = Rc::clone(&cleared);
        window
            .global::<Actions>()
            .on_clear_task_due(move |task_id| cleared.borrow_mut().push(task_id.to_string()));
    }

    assert!(
        ElementHandle::find_by_accessible_label(&window, "Edit due date")
            .next()
            .is_some(),
        "the due-date picker is not reachable"
    );
    assert!(
        activate(&window, "Clear due date"),
        "the clear-due-date button is not reachable"
    );
    assert_eq!(cleared.borrow().as_slice(), ["t1"]);
}

fn reminder_controls_reach_their_handlers() {
    let window = window_with_content();
    window
        .global::<SettingsState>()
        .set_reminder_presets(ModelRc::new(VecModel::from(vec![
            ReminderPresetSetting {
                value: 30,
                unit: ReminderUnit::Minute,
                minutes_before: 30,
                name: SharedString::new(),
            },
            ReminderPresetSetting {
                value: 1,
                unit: ReminderUnit::Hour,
                minutes_before: 60,
                name: SharedString::new(),
            },
            ReminderPresetSetting {
                value: 1,
                unit: ReminderUnit::Day,
                minutes_before: 1440,
                name: SharedString::new(),
            },
            // A named choice is offered under the name the user gave it.
            ReminderPresetSetting {
                value: 2,
                unit: ReminderUnit::Day,
                minutes_before: 2880,
                name: SharedString::from("2日前の朝"),
            },
        ])));
    window.global::<Capabilities>().set_local_notification(true);
    let state = window.global::<AppState>();
    let mut task = state
        .get_tasks()
        .row_data(0)
        .expect("the test task should exist");
    task.has_start = true;
    task.start_label = "2026-09-06 11:00".into();
    task.has_due = true;
    task.due_label = "2026-09-06 12:00".into();
    state.set_selected_task_id(task.id.clone());
    state.set_selected_task(task);
    state.set_has_selected_task(true);

    let removed = Rc::new(RefCell::new(Vec::<(String, String)>::new()));
    {
        let removed = Rc::clone(&removed);
        window
            .global::<Actions>()
            .on_remove_reminder(move |task_id, key| {
                removed
                    .borrow_mut()
                    .push((task_id.to_string(), key.to_string()));
            });
    }

    let relative = Rc::new(RefCell::new(Vec::<(String, bool, i32)>::new()));
    {
        let relative = Rc::clone(&relative);
        window.global::<Actions>().on_add_relative_reminder(
            move |task_id, from_start, minutes_before| {
                relative
                    .borrow_mut()
                    .push((task_id.to_string(), from_start, minutes_before));
            },
        );
    }

    assert!(activate(&window, "Add a reminder"));
    assert!(
        ElementHandle::find_by_accessible_label(&window, "Select a specific reminder date")
            .next()
            .is_some(),
        "the optional calendar entry is not reachable"
    );
    assert!(activate(&window, "30 minutes before"));
    let mut task = state.get_selected_task();
    task.has_start = false;
    state.set_selected_task(task);
    assert!(activate(&window, "Add a reminder"));
    assert!(activate(&window, "1 hour before"));
    assert!(activate(&window, "Add a reminder"));
    assert!(activate(&window, "1 day before"));
    assert!(activate(&window, "Add a reminder"));
    assert!(activate(&window, "2日前の朝"));
    assert_eq!(
        relative.borrow().as_slice(),
        [
            ("t1".to_string(), true, 30),
            ("t1".to_string(), false, 60),
            ("t1".to_string(), false, 1440),
            ("t1".to_string(), false, 2880)
        ]
    );

    // A period counts from either end, and any offset may land after the date.
    relative.borrow_mut().clear();
    let mut task = state.get_selected_task();
    task.has_start = true;
    state.set_selected_task(task);
    assert!(activate(&window, "Add a reminder"));
    assert!(activate(&window, "Count from the end"));
    assert!(activate(&window, "30 minutes before"));
    assert!(activate(&window, "Add a reminder"));
    assert!(activate(&window, "Count from the start"));
    assert!(activate(&window, "Count the offset in hours"));
    assert!(activate(&window, "Remind after the date"));
    set_value(&window, "Reminder offset", "2");
    assert!(activate(&window, "Add the reminder with this offset"));
    assert_eq!(
        relative.borrow().as_slice(),
        [
            ("t1".to_string(), false, 30),
            ("t1".to_string(), true, -120)
        ]
    );

    // Without any task date only a specific date and time is offered.
    let mut task = state.get_selected_task();
    task.has_start = false;
    task.has_due = false;
    state.set_selected_task(task);
    assert!(activate(&window, "Add a reminder"));
    assert!(
        ElementHandle::find_by_accessible_label(&window, "Select a specific reminder date")
            .next()
            .is_some(),
        "a task without dates must still take a specific reminder date"
    );
    assert!(
        ElementHandle::find_by_accessible_label(&window, "Reminder offset")
            .next()
            .is_none(),
        "relative offsets need a task date to count from"
    );
    assert!(activate(&window, "Add a reminder"));
    let mut task = state.get_selected_task();
    task.has_due = true;
    state.set_selected_task(task);

    assert!(activate(&window, "Remove reminder 2026-09-07 12:00"));
    assert_eq!(
        removed.borrow().as_slice(),
        [("t1".to_string(), "2026-09-07T12:00:00+00:00".to_string())]
    );

    // Freeze the reminder boundary at 2026-09-06 12:30. Parsing uses the real
    // parser; the separate unit tests cover timezone and clock comparisons.
    window
        .global::<Actions>()
        .on_parse_datetime(|text, year, month, day, hour, minute| {
            use flequit_ui::adapters::{
                datetime::DateTimeParts, datetime_input::parse_datetime_input,
            };
            let reference = DateTimeParts {
                year,
                month,
                day,
                hour,
                minute,
            };
            parse_datetime_input(&text, reference).map_or_else(Default::default, |parsed| {
                flequit_ui::bindings::ParsedDateTime {
                    valid: true,
                    year: parsed.year,
                    month: parsed.month,
                    day: parsed.day,
                    hour: parsed.hour,
                    minute: parsed.minute,
                    has_time: parsed.has_time,
                }
            })
        });
    window
        .global::<Actions>()
        .on_reminder_date_selectable(|year, month, day| (year, month, day) >= (2026, 9, 6));
    window
        .global::<Actions>()
        .on_reminder_datetime_valid(|year, month, day, hour, minute| {
            (year, month, day, hour, minute) > (2026, 9, 6, 12, 30)
        });
    let added = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&added);
    window
        .global::<Actions>()
        .on_add_reminder(move |_, year, month, day, hour, minute| {
            seen.borrow_mut().push((year, month, day, hour, minute));
        });
    assert!(activate(&window, "Add a reminder"));
    assert!(activate(&window, "Select a specific reminder date"));
    settle();
    let input = ElementHandle::find_by_accessible_label(&window, "Type a date and time")
        .find(|element| element.accessible_value().is_some())
        .expect("calendar input");
    let original = input.accessible_value();
    assert!(activate(&window, "Day 5 of September 2026"));
    settle();
    assert_eq!(
        input.accessible_value(),
        original,
        "past days must not change the selection"
    );
    assert!(activate(&window, "OK"));
    settle();
    assert!(
        added.borrow().is_empty(),
        "a past time today must be rejected"
    );
    assert!(
        ElementHandle::find_by_accessible_label(&window, "Type a date and time")
            .next()
            .is_some()
    );
    for invalid in ["2026/09/05 18:00", "2026/09/06 12:30", "invalid"] {
        set_value(&window, "Type a date and time", invalid);
        assert!(activate(&window, "OK"));
        settle();
        assert!(added.borrow().is_empty());
        assert!(
            ElementHandle::find_by_accessible_label(&window, "Type a date and time")
                .next()
                .is_some()
        );
    }
    set_value(&window, "Type a date and time", "2026/09/06 12:31");
    assert!(activate(&window, "OK"));
    settle();
    assert_eq!(added.borrow().as_slice(), [(2026, 9, 6, 12, 31)]);
    assert!(
        ElementHandle::find_by_accessible_label(&window, "Type a date and time")
            .next()
            .is_none()
    );

    // The same base component remains unrestricted when editing a due date.
    let due = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&due);
    window
        .global::<Actions>()
        .on_update_task_due(move |_, year, month, day, _, _| {
            seen.borrow_mut().push((year, month, day));
        });
    assert!(activate(&window, "Edit due date"));
    settle();
    assert!(activate(&window, "Day 5 of September 2026"));
    assert!(activate(&window, "OK"));
    assert_eq!(due.borrow().as_slice(), [(2026, 9, 5)]);
}

fn reminder_settings_add_and_remove_choices() {
    use flequit_ui::viewmodels::settings::SettingsViewModel;
    let window = window_with_content();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let viewmodel = SettingsViewModel::new_without_persistence(runtime.handle().clone().into());
    viewmodel.bind(&window);
    viewmodel.apply(&window);
    slint::select_bundled_translation("en").unwrap();
    let settings = window.global::<SettingsState>();
    settings.set_open(true);
    settle();
    scroll_settings_to(&window, "Add reminder preset");
    assert!(activate(&window, "Add reminder preset"));
    settle();
    scroll_settings_to(&window, "Reminder amount");
    set_value(&window, "Reminder amount", "45");
    scroll_settings_to(&window, "Reminder preset name");
    set_value(&window, "Reminder preset name", "  会議の前  ");
    scroll_settings_to(&window, "Save reminder preset");
    assert!(activate(&window, "Save reminder preset"));
    settle();
    assert_eq!(settings.get_reminder_presets().row_count(), 4);
    let added = settings
        .get_reminder_presets()
        .iter()
        .find(|preset| preset.minutes_before == 45)
        .expect("the new choice is listed");
    assert_eq!(added.name, "会議の前", "the name is stored trimmed");

    // The same offset under another name is still a duplicate.
    scroll_settings_to(&window, "Add reminder preset");
    assert!(activate(&window, "Add reminder preset"));
    settle();
    scroll_settings_to(&window, "Reminder preset name");
    set_value(&window, "Reminder preset name", "別名");
    scroll_settings_to(&window, "Save reminder preset");
    assert!(activate(&window, "Save reminder preset"));
    settle();
    assert_eq!(
        settings.get_reminder_presets().row_count(),
        4,
        "duplicates are ignored"
    );

    // Renaming keeps the offset; an empty name goes back to the default label.
    let actions = window.global::<Actions>();
    actions.invoke_rename_reminder_preset(1, ReminderUnit::Hour, "直前".into());
    settle();
    assert!(
        settings
            .get_reminder_presets()
            .iter()
            .any(|preset| preset.minutes_before == 60 && preset.name == "直前")
    );
    actions.invoke_rename_reminder_preset(45, ReminderUnit::Minute, "".into());
    settle();
    scroll_settings_to(&window, "Remove the 45 minutes before reminder preset");
    assert!(activate(
        &window,
        "Remove the 45 minutes before reminder preset"
    ));
    settle();
    assert_eq!(settings.get_reminder_presets().row_count(), 3);
}

/// Settings are a scrollable document; only visible controls enter the test tree.
fn scroll_settings_to(window: &AppWindow, label: &str) {
    let scroll = ElementHandle::find_by_element_type_name(window, "AllSettings")
        .next()
        .expect("the settings scroll view must exist");
    scroll.scroll(0.0, 10000.0);
    settle();
    for _ in 0..30 {
        if ElementHandle::find_by_accessible_label(window, label)
            .next()
            .is_some()
        {
            return;
        }
        scroll.scroll(0.0, -150.0);
        settle();
    }
    panic!("settings control {label:?} remains unreachable after scrolling");
}

fn the_priority_editor_reaches_its_handler() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    let task = state
        .get_tasks()
        .row_data(0)
        .expect("the test task should exist");
    state.set_selected_task_id(task.id.clone());
    state.set_selected_task(task);
    state.set_has_selected_task(true);

    let seen = Rc::new(RefCell::new(Vec::<(String, TaskPriority)>::new()));
    {
        let seen = Rc::clone(&seen);
        window
            .global::<Actions>()
            .on_update_task_priority(move |task_id, priority| {
                seen.borrow_mut().push((task_id.to_string(), priority));
            });
    }

    let field = ElementHandle::find_by_accessible_label(&window, "Change priority")
        .next()
        .expect("the priority field is not reachable");
    assert_eq!(field.accessible_value().as_deref(), Some("None"));
    select_next_option(&window, "Change priority");
    assert_eq!(
        seen.borrow().as_slice(),
        [("t1".to_string(), TaskPriority::Low)]
    );
}

fn the_task_title_editor_reaches_its_handler() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    let task = state
        .get_tasks()
        .row_data(0)
        .expect("the test task should exist");
    state.set_selected_task_id(task.id.clone());
    state.set_selected_task(task);
    state.set_has_selected_task(true);

    let seen = Rc::new(RefCell::new(Vec::<(String, String)>::new()));
    {
        let seen = Rc::clone(&seen);
        window
            .global::<Actions>()
            .on_update_task_title(move |task_id, title| {
                seen.borrow_mut()
                    .push((task_id.to_string(), title.to_string()));
            });
    }

    set_value(&window, "Task title", "Buy oat milk");
    assert_eq!(
        seen.borrow().as_slice(),
        [("t1".to_string(), "Buy oat milk".to_string())]
    );
}

fn the_status_editor_reaches_its_handler() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    let task = state
        .get_tasks()
        .row_data(0)
        .expect("the test task should exist");
    state.set_selected_task_id(task.id.clone());
    state.set_selected_task(task);
    state.set_has_selected_task(true);

    let seen = Rc::new(RefCell::new(Vec::<(String, TaskStatus)>::new()));
    {
        let seen = Rc::clone(&seen);
        window
            .global::<Actions>()
            .on_update_task_status(move |task_id, status| {
                seen.borrow_mut().push((task_id.to_string(), status));
            });
    }

    let field = ElementHandle::find_by_accessible_label(&window, "Change status")
        .next()
        .expect("the status field is not reachable");
    assert_eq!(field.accessible_value().as_deref(), Some("Not started"));
    select_next_option(&window, "Change status");
    assert_eq!(
        seen.borrow().as_slice(),
        [("t1".to_string(), TaskStatus::InProgress)]
    );
}

fn the_expanded_sidebar_can_be_collapsed_and_reopened() {
    let window = window_with_content();
    let state = window.global::<AppState>();

    assert!(!state.get_sidebar_collapsed());
    assert!(
        activate(&window, "Toggle sidebar"),
        "the expanded sidebar toggle is not reachable"
    );
    assert!(state.get_sidebar_collapsed());

    assert!(
        activate(&window, "Toggle sidebar"),
        "the collapsed sidebar toggle is not reachable"
    );
    assert!(!state.get_sidebar_collapsed());
}

fn the_medium_sidebar_stays_narrow_without_a_toggle() {
    let window = window_with_content();
    window.global::<Layout>().set_window_width(800.0);

    assert!(
        ElementHandle::find_by_accessible_label(&window, "Toggle sidebar")
            .next()
            .is_none(),
        "the fixed-width medium sidebar should not expose an ineffective toggle"
    );
}

fn the_compact_sidebar_opens_and_closes_as_an_overlay() {
    let window = window_with_content();
    window.global::<Layout>().set_window_width(480.0);
    let state = window.global::<AppState>();

    assert!(!state.get_sidebar_open());
    assert!(
        activate(&window, "Open menu"),
        "the compact menu button is not reachable"
    );
    assert!(state.get_sidebar_open());

    assert!(
        activate(&window, "Toggle sidebar"),
        "the compact overlay close button is not reachable"
    );
    assert!(!state.get_sidebar_open());
}

fn a_task_row_shows_its_tags() {
    let window = window_with_content();
    let mut task = task_item("t1", "Buy milk");
    task.tag_labels = ModelRc::new(VecModel::from(vec![
        SharedString::from("shopping"),
        SharedString::from("home"),
    ]));
    window
        .global::<AppState>()
        .set_tasks(ModelRc::new(VecModel::from(vec![task])));

    let labels = accessible_labels(&window);
    // The "#" prefix matches how the tag is typed into the search box.
    for tag in ["#shopping", "#home"] {
        assert!(
            labels.iter().any(|label| label == tag),
            "the task row does not show {tag}; visible labels: {labels:?}"
        );
    }
}

fn tag_management_is_available_without_pinned_tags() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    state.set_selected_project_id(SharedString::from("p1"));
    settle();

    assert!(
        activate(&window, "Manage tags"),
        "tag management is not reachable from the pinned-tags section"
    );
    assert!(state.get_tag_manager_open());
}

fn tag_management_and_assignment_reach_their_handlers() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    state.set_selected_project_id(SharedString::from("p1"));
    state.set_tags(ModelRc::new(VecModel::from(vec![tag_item(
        "tag-home", "home", false, false,
    )])));
    state.set_bookmarked_tags(ModelRc::new(VecModel::from(vec![bookmarked_tag_item(
        "tag-home", "home",
    )])));
    settle();

    let selected_bookmarks = record_filters(&window);
    let created = Rc::new(RefCell::new(Vec::<(String, String, String)>::new()));
    let updated = Rc::new(RefCell::new(Vec::<(String, String, String, String)>::new()));
    let deleted = Rc::new(RefCell::new(Vec::<(String, String)>::new()));
    let bookmarked = Rc::new(RefCell::new(Vec::<(String, String, bool)>::new()));
    {
        let seen = Rc::clone(&created);
        window
            .global::<Actions>()
            .on_create_tag(move |project_id, name, color| {
                seen.borrow_mut().push((
                    project_id.to_string(),
                    name.to_string(),
                    color.to_string(),
                ));
            });
        let seen = Rc::clone(&updated);
        window
            .global::<Actions>()
            .on_update_tag(move |project_id, tag_id, name, color| {
                seen.borrow_mut().push((
                    project_id.to_string(),
                    tag_id.to_string(),
                    name.to_string(),
                    color.to_string(),
                ));
            });
        let seen = Rc::clone(&deleted);
        window
            .global::<Actions>()
            .on_delete_tag(move |project_id, tag_id| {
                seen.borrow_mut()
                    .push((project_id.to_string(), tag_id.to_string()));
            });
        let seen = Rc::clone(&bookmarked);
        window
            .global::<Actions>()
            .on_set_tag_bookmarked(move |project_id, tag_id, value| {
                seen.borrow_mut()
                    .push((project_id.to_string(), tag_id.to_string(), value));
            });
    }

    assert!(activate(&window, "Filter by tag home"));
    assert_eq!(
        selected_bookmarks.borrow().as_slice(),
        [(FilterKind::Tag, "home".to_string(), QueryEdit::Click)]
    );

    assert!(activate(&window, "Manage tags"));
    settle();
    assert!(activate(&window, "New tag"));
    settle();
    set_value(&window, "Tag name", "work");
    assert!(activate(&window, "Colour #4c6ef5"));
    assert!(activate(&window, "Save"));
    assert_eq!(
        created.borrow().as_slice(),
        [("p1".to_string(), "work".to_string(), "#4c6ef5".to_string())]
    );

    assert!(activate(&window, "Pin tag home"));
    assert_eq!(
        bookmarked.borrow().as_slice(),
        [("p1".to_string(), "tag-home".to_string(), true)]
    );

    assert!(activate(&window, "Edit tag home"));
    settle();
    set_value(&window, "Tag name", "house");
    assert!(activate(&window, "Save"));
    assert_eq!(
        updated.borrow().as_slice(),
        [(
            "p1".to_string(),
            "tag-home".to_string(),
            "house".to_string(),
            "#4c6ef5".to_string(),
        )]
    );

    assert!(activate(&window, "Edit tag home"));
    settle();
    assert!(activate(&window, "Delete"));
    assert!(activate(&window, "Delete for good"));
    assert_eq!(
        deleted.borrow().as_slice(),
        [("p1".to_string(), "tag-home".to_string())]
    );
    assert!(activate(&window, "Close"));

    let assigned = Rc::new(RefCell::new(Vec::<(String, String, bool)>::new()));
    let added = Rc::new(RefCell::new(Vec::<(String, String)>::new()));
    {
        let seen = Rc::clone(&assigned);
        window
            .global::<Actions>()
            .on_set_task_tag(move |task_id, tag_id, value| {
                seen.borrow_mut()
                    .push((task_id.to_string(), tag_id.to_string(), value));
            });
        let seen = Rc::clone(&added);
        window
            .global::<Actions>()
            .on_add_task_tag(move |task_id, name| {
                seen.borrow_mut()
                    .push((task_id.to_string(), name.to_string()));
            });
    }
    let queries = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let seen = Rc::clone(&queries);
        window
            .global::<Actions>()
            .on_tag_query_changed(move |query| seen.borrow_mut().push(query.to_string()));
    }
    // The ViewModel splits the project's tags; only the assigned ones are
    // listed, the rest are offered as suggestions under the field.
    state.set_assigned_tags(ModelRc::new(VecModel::from(vec![tag_item(
        "tag-home", "home", false, true,
    )])));
    state.set_tag_suggestions(ModelRc::new(VecModel::from(vec![tag_item(
        "tag-work", "work", false, false,
    )])));
    state.set_selected_task(task_item("t1", "Buy milk"));
    state.set_selected_task_id(SharedString::from("t1"));
    state.set_has_selected_task(true);
    settle();

    assert!(activate(&window, "Remove tag home from Buy milk"));
    // An unassigned tag is not on show until the field is used.
    assert!(
        !accessible_labels(&window)
            .iter()
            .any(|label| label == "Add tag work to Buy milk"),
        "an unassigned tag is listed as if it were set"
    );
    set_value(&window, "New tag name", "WO");
    assert_eq!(queries.borrow().last().map(String::as_str), Some("WO"));
    assert!(activate(&window, "Add tag work to Buy milk"));
    assert_eq!(
        assigned.borrow().as_slice(),
        [
            ("t1".to_string(), "tag-home".to_string(), false),
            ("t1".to_string(), "tag-work".to_string(), true),
        ]
    );

    set_value(&window, "New tag name", "errands");
    assert!(activate(&window, "Add tag"));
    assert_eq!(
        added.borrow().as_slice(),
        [("t1".to_string(), "errands".to_string())]
    );
}

/// A tag's context menu in the detail pane opens the manager straight on that
/// tag, to rename it or to confirm deleting it; leaving closes the manager.
fn the_tag_manager_opens_on_one_tag() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    state.set_selected_project_id(SharedString::from("p1"));
    settle();

    let updated = Rc::new(RefCell::new(Vec::<(String, String, String)>::new()));
    let deleted = Rc::new(RefCell::new(Vec::<(String, String)>::new()));
    {
        let seen = Rc::clone(&updated);
        window
            .global::<Actions>()
            .on_update_tag(move |project_id, tag_id, name, _color| {
                seen.borrow_mut().push((
                    project_id.to_string(),
                    tag_id.to_string(),
                    name.to_string(),
                ));
            });
        let seen = Rc::clone(&deleted);
        window
            .global::<Actions>()
            .on_delete_tag(move |project_id, tag_id| {
                seen.borrow_mut()
                    .push((project_id.to_string(), tag_id.to_string()));
            });
    }
    // The tag's own project is the one written to, whatever is selected.
    let tag = TagItem {
        project_id: SharedString::from("p2"),
        ..tag_item("tag-home", "home", false, true)
    };
    let open_on = |start: TagManagerStart| {
        state.set_tag_manager_tag(tag.clone());
        state.set_tag_manager_start(start);
        state.set_tag_manager_open(true);
        settle();
    };
    // Walking the tree also drops the closed dialog, so the next open builds a
    // fresh one; between frames of the real app that happens anyway.
    let assert_closed = |why: &str| {
        assert!(!state.get_tag_manager_open(), "{why}");
        let labels = accessible_labels(&window);
        assert!(
            !labels
                .iter()
                .any(|label| label == "Tag name" || label == "Delete for good"),
            "{why}; visible labels: {labels:?}"
        );
    };

    open_on(TagManagerStart::Edit);
    assert_eq!(state.get_tag_manager_start(), TagManagerStart::List);
    set_value(&window, "Tag name", "house");
    assert!(activate(&window, "Save"));
    assert_eq!(
        updated.borrow().as_slice(),
        [(
            "p2".to_string(),
            "tag-home".to_string(),
            "house".to_string()
        )]
    );
    assert_closed("saving went back to the tag list");

    open_on(TagManagerStart::Delete);
    assert!(activate(&window, "Cancel"));
    assert_closed("cancelling went back to the editor");
    assert!(deleted.borrow().is_empty());

    open_on(TagManagerStart::Delete);
    assert!(activate(&window, "Delete for good"));
    assert_eq!(
        deleted.borrow().as_slice(),
        [("p2".to_string(), "tag-home".to_string())]
    );
    assert_closed("deleting went back to the tag list");

    // Opened from the sidebar afterwards, it starts on the list again.
    state.set_tag_manager_open(true);
    settle();
    assert!(activate(&window, "New tag"));
    state.set_tag_manager_open(false);
}

fn the_sort_bar_reaches_its_handler() {
    let window = window_with_content();
    let seen = Rc::new(RefCell::new(Vec::<TaskSort>::new()));
    {
        let seen = Rc::clone(&seen);
        window
            .global::<Actions>()
            .on_change_task_sort(move |sort| seen.borrow_mut().push(sort));
    }

    for (label, expected) in [
        ("Sort by Due date", TaskSort::Due),
        ("Sort by Priority", TaskSort::Priority),
        ("Sort by Name", TaskSort::Title),
        ("Sort by Manual", TaskSort::Manual),
    ] {
        assert!(
            activate(&window, label),
            "the sort button {label:?} is not reachable; visible labels: {:?}",
            accessible_labels(&window)
        );
        assert_eq!(seen.borrow().last(), Some(&expected));
    }
}

fn the_completed_checkbox_reaches_its_handler() {
    let window = window_with_content();
    let seen = Rc::new(RefCell::new(Vec::<bool>::new()));
    {
        let seen = Rc::clone(&seen);
        window
            .global::<Actions>()
            .on_change_show_completed_tasks(move |show| seen.borrow_mut().push(show));
    }

    assert!(
        activate(&window, "Show completed"),
        "the completed checkbox is not reachable; visible labels: {:?}",
        accessible_labels(&window)
    );
    assert_eq!(seen.borrow().as_slice(), [false]);
}

fn the_view_switch_reaches_its_handler() {
    let window = window_with_content();
    let seen = Rc::new(RefCell::new(Vec::<TaskView>::new()));
    {
        let seen = Rc::clone(&seen);
        window
            .global::<Actions>()
            .on_change_task_view(move |view| seen.borrow_mut().push(view));
    }

    for (label, expected) in [
        ("Show as Grid", TaskView::Grid),
        ("Show as Kanban", TaskView::Kanban),
        ("Show as Calendar", TaskView::Calendar),
        ("Show as Gantt", TaskView::Gantt),
        ("Show as Habits", TaskView::Habit),
        ("Show as List", TaskView::List),
    ] {
        assert!(
            activate(&window, label),
            "the view button {label:?} is not reachable; visible labels: {:?}",
            accessible_labels(&window)
        );
        assert_eq!(seen.borrow().last(), Some(&expected));
    }

    // A narrow window moves the orderings to a line of their own; every
    // control stays reachable.
    resize(&window, 400.0, 800.0);
    assert!(activate(&window, "Show as Grid"));
    assert!(activate(&window, "Sort by Name"));
    assert!(activate(&window, "Show completed"));
    resize(&window, 1200.0, 800.0);
}

/// Shows the board with one card per `(id, title, column)`, as the ViewModel
/// would publish it.
fn show_board(window: &AppWindow, cards: &[(&str, &str, usize)]) {
    let state = window.global::<AppState>();
    let statuses = [
        TaskStatus::NotStarted,
        TaskStatus::InProgress,
        TaskStatus::Waiting,
        TaskStatus::Completed,
        TaskStatus::Cancelled,
    ];
    let tasks: Vec<TaskItem> = cards
        .iter()
        .map(|(id, title, column)| TaskItem {
            status: statuses[*column],
            ..task_item(id, title)
        })
        .collect();
    let columns: Vec<BoardColumn> = statuses
        .iter()
        .enumerate()
        .map(|(index, status)| BoardColumn {
            status: *status,
            rows: ModelRc::new(VecModel::from(
                cards
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, _, column))| *column == index)
                    .map(|(row, _)| row as i32)
                    .collect::<Vec<_>>(),
            )),
            collapsed: *status == TaskStatus::Cancelled,
        })
        .collect();
    state.set_tasks(ModelRc::new(VecModel::from(tasks)));
    state.set_board_columns(ModelRc::new(VecModel::from(columns)));
    state.set_task_view(TaskView::Kanban);
    settle();
}

fn grid_cards_reach_their_handlers() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    state.set_tasks(ModelRc::new(VecModel::from(vec![
        task_item("t1", "Buy milk"),
        task_item("t2", "Pick up bread"),
        task_item("t3", "Call the bank"),
    ])));
    state.set_task_view(TaskView::Grid);
    settle();

    let selected = Rc::new(RefCell::new(Vec::<String>::new()));
    let moved = Rc::new(RefCell::new(Vec::<(String, i32)>::new()));
    {
        let selected = Rc::clone(&selected);
        let moved = Rc::clone(&moved);
        let actions = window.global::<Actions>();
        actions.on_select_task(move |id| selected.borrow_mut().push(id.to_string()));
        actions.on_move_task_by(move |id, delta| moved.borrow_mut().push((id.to_string(), delta)));
    }

    let card = ElementHandle::find_by_accessible_label(&window, "Pick up bread")
        .find(|element| {
            element.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::ListItem)
        })
        .unwrap_or_else(|| {
            panic!(
                "the card is not reachable; visible labels: {:?}",
                accessible_labels(&window)
            )
        });
    card.invoke_accessible_default_action();
    assert_eq!(selected.borrow().as_slice(), ["t2"]);

    // The grip steps one card at a time, as the list's does.
    assert!(adjust(&window, "Reorder Call the bank", false));
    assert_eq!(moved.borrow().as_slice(), [("t3".to_string(), -1)]);

    // The third card wraps onto a second row in a window too narrow for three.
    resize(&window, 400.0, 800.0);
    let first = ElementHandle::find_by_accessible_label(&window, "Reorder Buy milk")
        .next()
        .expect("the first card is not reachable");
    let third = ElementHandle::find_by_accessible_label(&window, "Reorder Call the bank")
        .next()
        .expect("the third card is not reachable");
    assert!(
        third.absolute_position().y > first.absolute_position().y,
        "the cards do not wrap onto a second row"
    );
    resize(&window, 1200.0, 800.0);
}

fn a_long_grid_only_instantiates_visible_cards() {
    let window = window_with_content();
    window.global::<AppState>().set_task_view(TaskView::Grid);

    let instantiated = |count: usize| {
        let tasks: Vec<TaskItem> = (0..count)
            .map(|index| task_item(&format!("t{index}"), &format!("Task {index}")))
            .collect();
        window
            .global::<AppState>()
            .set_tasks(ModelRc::new(VecModel::from(tasks)));
        settle();
        // The query reaches a card more than once when it sits in a nested
        // repeater, so cards are told apart by their labels, not counted.
        i_slint_backend_testing::ElementQuery::from_root(&window)
            .match_descendants()
            .match_accessible_role(i_slint_backend_testing::AccessibleRole::ListItem)
            .find_all()
            .into_iter()
            .filter_map(|card| card.accessible_label())
            .collect::<std::collections::HashSet<_>>()
            .len()
    };

    let small = instantiated(500);
    let large = instantiated(5_000);

    assert!(small > 0, "no card was instantiated at all");
    assert!(
        large <= small && small < 500,
        "{small} cards for 500 tasks and {large} for 5000; the grid is no longer virtualised"
    );
}

fn board_cards_change_status_by_column() {
    let window = window_with_content();
    show_board(
        &window,
        &[("t1", "Buy milk", 0), ("t2", "Pick up bread", 1)],
    );

    let statuses = Rc::new(RefCell::new(Vec::<(String, TaskStatus)>::new()));
    let toggled = Rc::new(RefCell::new(Vec::<i32>::new()));
    {
        let statuses = Rc::clone(&statuses);
        let toggled = Rc::clone(&toggled);
        let actions = window.global::<Actions>();
        actions.on_update_task_status(move |id, status| {
            statuses.borrow_mut().push((id.to_string(), status));
        });
        actions.on_toggle_board_column(move |index| toggled.borrow_mut().push(index));
    }

    // The grip steps a card one column to the right or left; there is nothing
    // left of the first column.
    assert!(
        adjust(&window, "Change the status of Buy milk", true),
        "the card's grip is not reachable; visible labels: {:?}",
        accessible_labels(&window)
    );
    assert!(adjust(&window, "Change the status of Buy milk", false));
    assert!(adjust(&window, "Change the status of Pick up bread", false));
    assert_eq!(
        statuses.borrow().as_slice(),
        [
            ("t1".to_string(), TaskStatus::InProgress),
            ("t2".to_string(), TaskStatus::NotStarted),
        ]
    );

    // Headers name the column and its count, and fold it. The columns past
    // the window's edge are scrolled out of reach, so a visible one is used.
    assert!(
        activate(&window, "Waiting column, 0 tasks"),
        "the column header is not reachable; visible labels: {:?}",
        accessible_labels(&window)
    );
    assert_eq!(toggled.borrow().as_slice(), [2]);

    // A folded column hides its cards but keeps its header.
    let state = window.global::<AppState>();
    let columns = state.get_board_columns();
    let mut first = columns.row_data(0).expect("the first column exists");
    first.collapsed = true;
    columns.set_row_data(0, first);
    settle();
    let labels = accessible_labels(&window);
    assert!(
        labels
            .iter()
            .any(|label| label == "Not started column, 1 tasks")
    );
    assert!(
        !labels
            .iter()
            .any(|label| label == "Change the status of Buy milk"),
        "a folded column still shows its cards"
    );
}

/// A column recognises a card dragged over it from the pointer position, as a
/// sidebar list does.
fn a_board_column_becomes_a_drop_target() {
    let window = window_with_content();
    show_board(
        &window,
        &[("t1", "Buy milk", 0), ("t2", "Pick up bread", 1)],
    );
    let state = window.global::<AppState>();

    let header = ElementHandle::find_by_accessible_label(&window, "Waiting column, 0 tasks")
        .next()
        .expect("the Waiting column is not reachable");
    let position = header.absolute_position();
    let size = header.size();

    state.set_dragging_task_id(SharedString::from("t1"));
    state.set_dragging_project_id(SharedString::from("p1"));
    state.set_drag_x(position.x + size.width / 2.0);
    state.set_drag_y(position.y + size.height / 2.0);
    settle();
    assert_eq!(state.get_drop_column(), 2);

    // Off the board, no column claims the drop.
    state.set_drag_y(position.y - 4.0 * size.height);
    settle();
    assert_eq!(state.get_drop_column(), -1);

    state.set_dragging_task_id(SharedString::default());
    settle();
}

/// The narrow layout shows one column at a time, picked from a row of tabs.
fn the_narrow_board_shows_one_column_at_a_time() {
    let window = window_with_content();
    resize(&window, 400.0, 800.0);
    show_board(
        &window,
        &[("t1", "Buy milk", 0), ("t2", "Pick up bread", 1)],
    );

    let labels = accessible_labels(&window);
    assert!(
        labels
            .iter()
            .any(|label| label == "Change the status of Buy milk")
    );
    assert!(
        !labels
            .iter()
            .any(|label| label == "Change the status of Pick up bread"),
        "a second column is showing in the narrow layout"
    );

    assert!(
        activate(&window, "In progress column, 1 tasks"),
        "the column tab is not reachable; visible labels: {labels:?}"
    );
    let labels = accessible_labels(&window);
    assert!(
        labels
            .iter()
            .any(|label| label == "Change the status of Pick up bread")
    );
    assert!(
        !labels
            .iter()
            .any(|label| label == "Change the status of Buy milk")
    );
    resize(&window, 1200.0, 800.0);
}

/// Seven days from Monday 5 October 2026, as the ViewModel publishes them.
fn schedule_week() -> ModelRc<ScheduleDay> {
    ModelRc::new(VecModel::from(
        (0..7)
            .map(|offset| ScheduleDay {
                year: 2026,
                month: 10,
                day: 5 + offset,
                weekday: (1 + offset) % 7,
                today: offset == 0,
                in_month: true,
                count: 0,
            })
            .collect::<Vec<_>>(),
    ))
}

type ScheduleLog = Rc<RefCell<Vec<(String, ScheduleEdge, i32)>>>;

fn record_reschedules(window: &AppWindow) -> ScheduleLog {
    let seen: ScheduleLog = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&seen);
    window
        .global::<Actions>()
        .on_reschedule_task(move |task_id, edge, offset| {
            log.borrow_mut().push((task_id.to_string(), edge, offset))
        });
    seen
}

fn record_selections(window: &AppWindow) -> Rc<RefCell<Vec<String>>> {
    let seen = Rc::new(RefCell::new(Vec::<String>::new()));
    let log = Rc::clone(&seen);
    window
        .global::<Actions>()
        .on_select_task(move |task_id| log.borrow_mut().push(task_id.to_string()));
    seen
}

fn the_calendar_reaches_its_handlers() {
    let window = window_with_content();
    window
        .global::<SettingsState>()
        .set_schedule_snap_minutes(15);
    let state = window.global::<AppState>();
    state.set_task_view(TaskView::Calendar);
    state.set_calendar_scale(ScheduleScale::Week);
    state.set_schedule_days(schedule_week());
    state.set_calendar_blocks(ModelRc::new(VecModel::from(vec![CalendarBlock {
        task_id: SharedString::from("t1"),
        title: SharedString::from("Buy milk"),
        parent_title: SharedString::default(),
        column: 1,
        start_minute: 9 * 60,
        end_minute: 10 * 60,
        task_start: 1440 + 9 * 60,
        task_end: 1440 + 10 * 60,
        first: true,
        last: true,
        lane: 0,
        lanes: 1,
        time_label: SharedString::from("09:00–10:00"),
        completed: false,
        occurrence: false,
        color: Brush::default(),
        has_color: false,
    }])));
    let selected = record_selections(&window);
    let moved = record_reschedules(&window);
    let scales = Rc::new(RefCell::new(Vec::<ScheduleScale>::new()));
    let steps = Rc::new(RefCell::new(Vec::<i32>::new()));
    let days = Rc::new(RefCell::new(Vec::<(i32, i32, i32)>::new()));
    {
        let actions = window.global::<Actions>();
        let scales = Rc::clone(&scales);
        actions.on_change_schedule_scale(move |scale| scales.borrow_mut().push(scale));
        let steps = Rc::clone(&steps);
        actions.on_step_schedule(move |delta| steps.borrow_mut().push(delta));
        let days = Rc::clone(&days);
        actions.on_open_calendar_day(move |y, m, d| days.borrow_mut().push((y, m, d)));
    }

    let block = "Buy milk, 09:00–10:00";
    assert!(
        activate(&window, block),
        "the calendar block is not reachable; visible labels: {:?}",
        accessible_labels(&window)
    );
    assert_eq!(selected.borrow().as_slice(), ["t1"]);

    // Keyboard equivalents of dragging the block by one step.
    assert!(adjust(&window, block, true));
    assert!(adjust(&window, block, false));
    assert_eq!(
        moved.borrow().as_slice(),
        [
            ("t1".to_string(), ScheduleEdge::Move, 1440 + 9 * 60 + 15),
            ("t1".to_string(), ScheduleEdge::Move, 1440 + 9 * 60 - 15),
        ]
    );

    assert!(activate(&window, "Open 2026-10-6"));
    assert_eq!(days.borrow().as_slice(), [(2026, 10, 6)]);

    for (label, expected) in [
        ("Show by Month", ScheduleScale::Month),
        ("Show by Day", ScheduleScale::Day),
        ("Show by Week", ScheduleScale::Week),
    ] {
        assert!(activate(&window, label), "{label:?} is not reachable");
        assert_eq!(scales.borrow().last(), Some(&expected));
    }
    assert!(activate_button(&window, "Previous"));
    assert!(activate_button(&window, "Go to today"));
    assert!(activate_button(&window, "Next"));
    assert_eq!(steps.borrow().as_slice(), [-1, 0, 1]);

    // The month grid lists the same task in its cell, named with the task
    // it sits under when it is a subtask.
    state.set_calendar_scale(ScheduleScale::Month);
    state.set_calendar_chips(ModelRc::new(VecModel::from(vec![CalendarChip {
        task_id: SharedString::from("t1"),
        title: SharedString::from("Buy milk"),
        parent_title: SharedString::from("Errands"),
        cell: 1,
        slot: 0,
        time_label: SharedString::from("09:00"),
        completed: false,
        occurrence: false,
        color: Brush::default(),
        has_color: false,
    }])));
    settle();
    assert!(
        activate(&window, "Buy milk (Errands), 09:00"),
        "the month chip is not reachable; visible labels: {:?}",
        accessible_labels(&window)
    );
    assert_eq!(selected.borrow().last().map(String::as_str), Some("t1"));
}

fn the_narrow_week_lists_tasks_day_by_day() {
    let window = window_with_content();
    resize(&window, 400.0, 800.0);
    window
        .global::<SettingsState>()
        .set_schedule_snap_minutes(15);
    let state = window.global::<AppState>();
    state.set_task_view(TaskView::Calendar);
    state.set_calendar_scale(ScheduleScale::Week);
    state.set_schedule_days(schedule_week());
    state.set_calendar_blocks(ModelRc::new(VecModel::from(vec![CalendarBlock {
        task_id: SharedString::from("t2"),
        title: SharedString::from("Draft"),
        parent_title: SharedString::from("Write"),
        column: 1,
        start_minute: 10 * 60,
        end_minute: 10 * 60,
        task_start: 1440 + 10 * 60,
        task_end: 1440 + 10 * 60,
        first: true,
        last: true,
        lane: 0,
        lanes: 1,
        time_label: SharedString::from("10:00"),
        completed: false,
        occurrence: false,
        color: Brush::default(),
        has_color: false,
    }])));
    settle();
    let selected = record_selections(&window);
    let moved = record_reschedules(&window);
    let days = Rc::new(RefCell::new(Vec::<(i32, i32, i32)>::new()));
    {
        let days = Rc::clone(&days);
        window
            .global::<Actions>()
            .on_open_calendar_day(move |y, m, d| days.borrow_mut().push((y, m, d)));
    }

    // A subtask is listed under its day with its parent's name.
    let row = "Draft (Write), 10:00";
    assert!(
        activate(&window, row),
        "the week list row is not reachable; visible labels: {:?}",
        accessible_labels(&window)
    );
    assert_eq!(selected.borrow().as_slice(), ["t2"]);
    assert!(adjust(&window, row, true));
    assert_eq!(
        moved.borrow().as_slice(),
        [("t2".to_string(), ScheduleEdge::Move, 1440 + 10 * 60 + 15)]
    );

    assert!(activate(&window, "Open 2026-10-11"));
    assert_eq!(days.borrow().as_slice(), [(2026, 10, 11)]);
    resize(&window, 1200.0, 800.0);
}

fn the_gantt_chart_reaches_its_handlers() {
    let window = window_with_content();
    window
        .global::<SettingsState>()
        .set_schedule_snap_minutes(30);
    let state = window.global::<AppState>();
    state.set_task_view(TaskView::Gantt);
    state.set_schedule_days(schedule_week());
    let row = |kind, id: &str, key: &str, title: &str, depth| GanttRow {
        kind,
        id: SharedString::from(id),
        key: SharedString::from(key),
        title: SharedString::from(title),
        depth,
        collapsible: kind != GanttRowKind::Task,
        collapsed: false,
        dimmed: false,
        has_bar: true,
        start: 9 * 60,
        end: 10 * 60,
        completed: false,
        occurrences: ModelRc::new(VecModel::<GanttSpan>::default()),
        color: Brush::default(),
        has_color: false,
    };
    state.set_gantt_rows(ModelRc::new(VecModel::from(vec![
        row(GanttRowKind::Project, "p1", "project:p1", "My Tasks", 0),
        row(GanttRowKind::Task, "t1", "task:t1", "Buy milk", 1),
    ])));
    let selected = record_selections(&window);
    let moved = record_reschedules(&window);
    let folded = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let folded = Rc::clone(&folded);
        window
            .global::<Actions>()
            .on_toggle_gantt_row(move |key| folded.borrow_mut().push(key.to_string()));
    }

    assert!(
        activate(&window, "Collapse My Tasks"),
        "the fold toggle is not reachable; visible labels: {:?}",
        accessible_labels(&window)
    );
    assert_eq!(folded.borrow().as_slice(), ["project:p1"]);

    assert!(activate_button(&window, "Buy milk"));
    assert_eq!(selected.borrow().as_slice(), ["t1"]);

    // The bar moves by one drag step; the name beside it does not move.
    for element in ElementHandle::find_by_accessible_label(&window, "Buy milk") {
        element.invoke_accessible_increment_action();
    }
    assert_eq!(
        moved.borrow().as_slice(),
        [("t1".to_string(), ScheduleEdge::Move, 9 * 60 + 30)]
    );
}

fn the_habit_view_reaches_its_handlers() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    state.set_task_view(TaskView::Habit);
    state.set_schedule_days(schedule_week());
    state.set_habit_rows(ModelRc::default());
    settle();
    assert!(
        accessible_labels(&window)
            .iter()
            .any(|label| label.starts_with("No habits yet.")),
        "the empty habit view says nothing; visible labels: {:?}",
        accessible_labels(&window)
    );

    let cell = |mark, future| HabitCell { mark, future };
    state.set_habit_rows(ModelRc::new(VecModel::from(vec![HabitRow {
        task_id: SharedString::from("t1"),
        title: SharedString::from("Run"),
        cells: ModelRc::new(VecModel::from(vec![
            cell(HabitMark::Done, false),
            cell(HabitMark::Off, false),
            cell(HabitMark::Planned, false),
            cell(HabitMark::Planned, true),
            cell(HabitMark::Planned, true),
            cell(HabitMark::Planned, true),
            cell(HabitMark::Planned, true),
        ])),
        done_count: 1,
        planned_count: 6,
        streak: 1,
        color: Brush::default(),
        has_color: false,
    }])));
    let selected = record_selections(&window);
    let toggled = Rc::new(RefCell::new(Vec::<(String, i32, i32, i32)>::new()));
    let steps = Rc::new(RefCell::new(Vec::<i32>::new()));
    {
        let actions = window.global::<Actions>();
        let toggled = Rc::clone(&toggled);
        actions.on_toggle_habit_day(move |id, y, m, d| {
            toggled.borrow_mut().push((id.to_string(), y, m, d))
        });
        let steps = Rc::clone(&steps);
        actions.on_step_schedule(move |delta| steps.borrow_mut().push(delta));
    }

    // Wide, then narrow: the name moves above the days, all still reachable.
    for width in [1200.0, 400.0] {
        resize(&window, width, 800.0);
        toggled.borrow_mut().clear();
        selected.borrow_mut().clear();
        steps.borrow_mut().clear();

        assert!(
            activate_button(&window, "Run"),
            "the habit is not reachable; visible labels: {:?}",
            accessible_labels(&window)
        );
        assert_eq!(selected.borrow().as_slice(), ["t1"]);

        // The query reaches a day more than once inside the nested repeaters,
        // so each day is kept once, by its label, in the order shown.
        let mut labels = std::collections::HashSet::new();
        let days: Vec<ElementHandle> = i_slint_backend_testing::ElementQuery::from_root(&window)
            .match_descendants()
            .match_accessible_role(i_slint_backend_testing::AccessibleRole::Checkbox)
            .find_all()
            .into_iter()
            .filter(|day| {
                day.accessible_label().is_some_and(|label| {
                    label.starts_with("Run, ") && labels.insert(label.to_string())
                })
            })
            .collect();
        assert_eq!(days.len(), 7);
        assert_eq!(days[0].accessible_checked(), Some(true));
        assert_eq!(days[2].accessible_checked(), Some(false));
        for day in &days {
            day.invoke_accessible_default_action();
        }
        // The four days ahead do nothing.
        let shown = state.get_schedule_days();
        let expected: Vec<(String, i32, i32, i32)> = shown
            .iter()
            .take(3)
            .map(|day| ("t1".to_string(), day.year, day.month, day.day))
            .collect();
        assert_eq!(toggled.borrow().as_slice(), expected.as_slice());

        // Habits are always shown by the week, so there is no scale to pick.
        assert!(!activate(&window, "Show by Month"));
        assert!(activate_button(&window, "Previous"));
        assert!(activate_button(&window, "Go to today"));
        assert!(activate_button(&window, "Next"));
        assert_eq!(steps.borrow().as_slice(), [-1, 0, 1]);
    }
    resize(&window, 1200.0, 800.0);
}

fn the_habit_switch_shows_only_for_a_repeating_task() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    let seen = Rc::new(RefCell::new(Vec::<(String, bool)>::new()));
    {
        let seen = Rc::clone(&seen);
        window
            .global::<Actions>()
            .on_set_task_habit(move |id, on| seen.borrow_mut().push((id.to_string(), on)));
    }
    let open = |task: TaskItem| {
        state.set_selected_task_id(task.id.clone());
        state.set_selected_task(task);
        state.set_has_selected_task(true);
        settle();
    };
    let label = "Track this task as a habit";

    open(task_item("t1", "Run"));
    assert!(!activate(&window, label), "a task that does not repeat");

    open(TaskItem {
        has_recurrence: true,
        ..task_item("t1", "Run")
    });
    assert!(activate(&window, label));
    open(TaskItem {
        has_recurrence: true,
        is_habit: true,
        ..task_item("t1", "Run")
    });
    assert!(activate(&window, label));
    assert_eq!(
        seen.borrow().as_slice(),
        [("t1".to_string(), true), ("t1".to_string(), false)]
    );
}

/// Activates the first button carrying `label`, skipping plain text that
/// happens to read the same.
fn activate_button(window: &AppWindow, label: &str) -> bool {
    let button = ElementHandle::find_by_accessible_label(window, label).find(|element| {
        element.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button)
    });
    match button {
        Some(element) => {
            element.invoke_accessible_default_action();
            true
        }
        None => false,
    }
}

/// Whether the quick-add bar shows its second row, the destination and the due
/// date. The row stays in the tree while hidden, but hidden controls are out
/// of the accessibility tree.
fn quick_add_details_shown(window: &AppWindow) -> bool {
    ElementHandle::find_by_accessible_label(window, "Set a due date for the new task")
        .next()
        .is_some()
}

/// Puts the quick-add field's text, as typing it would.
fn type_into_quick_add(window: &AppWindow, text: &str) {
    set_value(window, "Add a task", text);
    settle();
}

/// The bar is a single row until a task is being added: the field has the
/// focus or holds text, or one of the destination and due date controls is
/// in use.
fn the_quick_add_details_show_only_while_adding() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    state.set_add_target("l1".into());
    state.set_add_target_project_name("My Tasks".into());
    state.set_add_target_list_name("Inbox".into());
    settle();
    assert!(
        !quick_add_details_shown(&window),
        "the bar starts as one row"
    );

    type_into_quick_add(&window, "Buy bread");
    assert!(
        quick_add_details_shown(&window),
        "typing opens the second row"
    );
    type_into_quick_add(&window, "");
    assert!(
        !quick_add_details_shown(&window),
        "an empty, unfocused field closes it"
    );

    // Focus alone opens it: a click into the field.
    let field = ElementHandle::find_by_accessible_label(&window, "Add a task")
        .find(|element| element.accessible_value().is_some())
        .expect("the quick-add field");
    field.mock_single_click(slint::platform::PointerEventButton::Left);
    settle();
    assert!(
        quick_add_details_shown(&window),
        "focusing the field opens the second row"
    );

    // Moving on to a crumb keeps it open, and so does its list.
    assert!(click(&window, "Project of new tasks: My Tasks. Change"));
    assert!(
        quick_add_details_shown(&window),
        "a focused crumb keeps the row open"
    );

    // Selecting a task moves the focus to the list and closes the row again.
    window
        .window()
        .dispatch_event(slint::platform::WindowEvent::KeyPressed {
            text: slint::platform::Key::Escape.into(),
        });
    settle();
    assert!(click(&window, "Buy milk"));
    assert!(
        !quick_add_details_shown(&window),
        "focus elsewhere closes the row"
    );
}

/// The quick-add destination reads as a path, and each crumb changes its own
/// part: the project, then a list of it or none.
fn the_quick_add_destination_is_a_path_of_crumbs() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    state.set_add_target("l1".into());
    state.set_add_target_project_id("p1".into());
    state.set_add_target_project_name("My Tasks".into());
    state.set_add_target_list_name("Inbox".into());
    state.set_add_target_projects(ModelRc::new(VecModel::from(vec![
        AddTargetProjectItem {
            id: "p1".into(),
            name: "My Tasks".into(),
            color_brush: Brush::default(),
            has_color: false,
        },
        AddTargetProjectItem {
            id: "p2".into(),
            name: "Garden".into(),
            color_brush: Brush::default(),
            has_color: false,
        },
    ])));
    state.set_add_targets(ModelRc::new(VecModel::from(vec![
        AddTargetItem {
            key: "project:p1".into(),
            list_name: SharedString::default(),
        },
        AddTargetItem {
            key: "l1".into(),
            list_name: "Inbox".into(),
        },
    ])));

    let projects = Rc::new(RefCell::new(Vec::<String>::new()));
    let places = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let projects = Rc::clone(&projects);
        let places = Rc::clone(&places);
        let actions = window.global::<Actions>();
        actions.on_choose_add_target_project(move |id| projects.borrow_mut().push(id.to_string()));
        actions.on_choose_add_target(move |key| places.borrow_mut().push(key.to_string()));
    }
    settle();
    type_into_quick_add(&window, "Plant tulips");

    assert!(
        activate_button(&window, "Project of new tasks: My Tasks. Change"),
        "the project crumb is not reachable: {:?}",
        accessible_labels(&window)
    );
    settle();
    assert!(
        activate_button(&window, "Garden"),
        "the other project is not offered"
    );
    assert!(
        activate_button(&window, "List of new tasks: Inbox. Change"),
        "the list crumb is not reachable"
    );
    settle();
    assert!(
        activate_button(&window, "No list"),
        "no list is not offered"
    );

    assert_eq!(projects.borrow().as_slice(), ["p2"]);
    assert_eq!(places.borrow().as_slice(), ["project:p1"]);

    // A task directly under the project reads as such.
    state.set_add_target("project:p1".into());
    state.set_add_target_list_name(SharedString::default());
    settle();
    assert!(
        ElementHandle::find_by_accessible_label(&window, "New tasks belong to no list. Change")
            .next()
            .is_some()
    );
}

/// A due date picked beside the quick-add field is reported, shown and can be
/// cleared before the task is added.
fn the_quick_add_due_date_reaches_its_handlers() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    state.set_add_target("l1".into());
    state.set_quick_add_due_year(2026);
    state.set_quick_add_due_month(9);
    state.set_quick_add_due_day(6);
    state.set_quick_add_due_hour(9);
    state.set_quick_add_due_minute(0);

    let picked = Rc::new(RefCell::new(Vec::new()));
    let cleared = Rc::new(RefCell::new(0));
    {
        let picked = Rc::clone(&picked);
        let cleared = Rc::clone(&cleared);
        let actions = window.global::<Actions>();
        actions.on_set_quick_add_due(move |year, month, day, hour, minute| {
            picked.borrow_mut().push((year, month, day, hour, minute));
        });
        actions.on_clear_quick_add_due(move || *cleared.borrow_mut() += 1);
    }
    settle();
    type_into_quick_add(&window, "Plant tulips");

    assert!(
        activate_button(&window, "Set a due date for the new task"),
        "the due date chip is not reachable: {:?}",
        accessible_labels(&window)
    );
    settle();
    assert!(activate(&window, "Day 10 of September 2026"));
    assert!(activate(&window, "OK"));
    settle();
    assert_eq!(picked.borrow().as_slice(), [(2026, 9, 10, 9, 0)]);

    state.set_quick_add_has_due(true);
    state.set_quick_add_due_label("2026-09-10 09:00".into());
    settle();
    assert!(
        ElementHandle::find_by_accessible_label(&window, "New task due 2026-09-10 09:00. Change")
            .next()
            .is_some()
    );
    assert!(activate(&window, "Clear the due date of the new task"));
    assert_eq!(*cleared.borrow(), 1);
}

/// Reordering has to be operable without a pointer, so the drag handle also
/// answers to the increment and decrement actions.
fn the_drag_handle_reaches_its_handler() {
    let window = window_with_content();
    window
        .global::<AppState>()
        .set_tasks(ModelRc::new(VecModel::from(vec![
            task_item("t1", "Buy milk"),
            task_item("t2", "Pick up bread"),
        ])));

    // One top-level row at a time, whatever subtask rows lie in between.
    let seen = Rc::new(RefCell::new(Vec::<(String, i32)>::new()));
    {
        let seen = Rc::clone(&seen);
        window
            .global::<Actions>()
            .on_move_task_by(move |id, delta| seen.borrow_mut().push((id.to_string(), delta)));
    }

    assert!(
        adjust(&window, "Reorder Buy milk", true),
        "the drag handle is not reachable; visible labels: {:?}",
        accessible_labels(&window)
    );
    assert!(adjust(&window, "Reorder Pick up bread", false));

    assert_eq!(
        seen.borrow().as_slice(),
        [("t1".to_string(), 1), ("t2".to_string(), -1)]
    );
}

/// Presses at `from`, waits `hold`, then drags straight down by `distance`
/// (up when negative) and lets go.
fn drag(window: &AppWindow, from: slint::LogicalPosition, hold: u64, distance: f32) {
    use slint::platform::{PointerEventButton, WindowEvent};

    let wait =
        |ms| i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(ms));
    let button = PointerEventButton::Left;
    let mut position = from;
    let adapter = window.window();
    adapter.dispatch_event(WindowEvent::PointerPressed { position, button });
    wait(hold);
    for step in 1..=10 {
        position.y = from.y + distance * step as f32 / 10.0;
        adapter.dispatch_event(WindowEvent::PointerMoved { position });
        wait(16);
    }
    // Resting before the finger lifts leaves no momentum behind.
    wait(300);
    adapter.dispatch_event(WindowEvent::PointerReleased { position, button });
    adapter.dispatch_event(WindowEvent::PointerExited);
    wait(1000);
}

fn centre(window: &AppWindow, label: &str) -> slint::LogicalPosition {
    let element = ElementHandle::find_by_accessible_label(window, label)
        .next()
        .unwrap_or_else(|| {
            panic!(
                "{label:?} is not reachable: {:?}",
                accessible_labels(window)
            )
        });
    let position = element.absolute_position();
    let size = element.size();
    slint::LogicalPosition::new(
        position.x + size.width / 2.0,
        position.y + size.height / 2.0,
    )
}

/// A finger scrolls the list from anywhere on a row; a mouse does not, and a
/// grip held for a moment drags its task either way.
fn a_finger_scrolls_the_list_and_still_drags_tasks() {
    let window = window_with_content();
    resize(&window, 400.0, 700.0);
    window
        .global::<AppState>()
        .set_tasks(ModelRc::new(VecModel::from(
            (0..40)
                .map(|n| task_item(&format!("t{n}"), &format!("Task {n}")))
                .collect::<Vec<_>>(),
        )));
    settle();
    let selected = record_selections(&window);
    let reordered = Rc::new(RefCell::new(Vec::<(String, i32)>::new()));
    {
        let reordered = Rc::clone(&reordered);
        window
            .global::<Actions>()
            .on_reorder_task(move |id, index| reordered.borrow_mut().push((id.to_string(), index)));
    }
    let grip = |n: u32| centre(&window, &format!("Reorder Task {n}"));
    let on_row = |n: u32| slint::LogicalPosition::new(300.0, grip(n).y);
    let row_height = grip(1).y - grip(0).y;

    // With a mouse, dragging a grip moves the task at once and the list stays.
    let start = grip(3).y;
    drag(&window, on_row(3), 0, -80.0);
    drag(&window, grip(3), 0, 2.0 * row_height);
    assert_eq!(grip(3).y, start, "a mouse scrolled the list");
    assert_eq!(reordered.borrow().as_slice(), [("t3".to_string(), 5)]);

    window.global::<Layout>().set_touch_input(true);
    reordered.borrow_mut().clear();
    selected.borrow_mut().clear();
    drag(&window, grip(3), 200, 2.0 * row_height);
    assert_eq!(grip(3).y, start, "dragging a task scrolled the list");
    assert_eq!(reordered.borrow().as_slice(), [("t3".to_string(), 5)]);

    drag(&window, on_row(3), 0, -80.0);
    assert!(grip(3).y < start - 40.0, "a finger did not scroll the list");
    assert!(selected.borrow().is_empty(), "scrolling selected a task");
    assert_eq!(reordered.borrow().len(), 1);

    // A tap is still a tap.
    drag(&window, on_row(4), 0, 0.0);
    assert_eq!(selected.borrow().as_slice(), ["t4"]);
}

/// On a calendar full of blocks a finger has to scroll from on top of one, so
/// moving a block takes holding it first.
fn a_finger_scrolls_the_calendar_and_moves_a_held_block() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    state.set_task_view(TaskView::Calendar);
    state.set_calendar_scale(ScheduleScale::Week);
    state.set_schedule_days(schedule_week());
    state.set_calendar_blocks(ModelRc::new(VecModel::from(vec![CalendarBlock {
        task_id: SharedString::from("t1"),
        title: SharedString::from("Buy milk"),
        parent_title: SharedString::default(),
        column: 1,
        start_minute: 12 * 60,
        end_minute: 14 * 60,
        task_start: 1440 + 12 * 60,
        task_end: 1440 + 14 * 60,
        first: true,
        last: true,
        lane: 0,
        lanes: 1,
        time_label: SharedString::from("12:00–14:00"),
        completed: false,
        occurrence: false,
        color: Brush::default(),
        has_color: false,
    }])));
    window.global::<Layout>().set_touch_input(true);
    settle();
    let moved = record_reschedules(&window);
    let block = || centre(&window, "Buy milk, 12:00–14:00");

    let start = block();
    drag(&window, start, 0, -80.0);
    assert!(
        block().y < start.y - 40.0,
        "a finger did not scroll the calendar"
    );
    assert!(moved.borrow().is_empty(), "scrolling moved the block");

    let start = block();
    drag(&window, start, 600, 48.0);
    assert_eq!(block().y, start.y, "moving a block scrolled the calendar");
    assert_eq!(moved.borrow().len(), 1);
}

/// Slint's scroll views ignore fingers unless they are told not to, which goes
/// unnoticed on a desktop.
fn every_scroll_view_follows_touch_input() {
    fn visit(directory: &std::path::Path, missing: &mut Vec<String>) {
        for entry in std::fs::read_dir(directory).expect("ui directory") {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                visit(&path, missing);
                continue;
            }
            let source = std::fs::read_to_string(&path).expect("slint source");
            let mut lines = source.lines().enumerate().peekable();
            while let Some((number, line)) = lines.next() {
                let opens = line.ends_with("ScrollView {") || line.ends_with("ListView {");
                if opens
                    && !line.contains("export component")
                    && !line.contains("TaskListView")
                    && !lines.peek().is_some_and(|(_, next)| {
                        next.contains("mouse-drag-pan-enabled: Layout.touch-input")
                    })
                {
                    missing.push(format!("{}:{}", path.display(), number + 1));
                }
            }
        }
    }

    let mut missing = Vec::new();
    visit(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui"),
        &mut missing,
    );
    assert!(missing.is_empty(), "not scrollable by touch: {missing:?}");
}

/// A task list in the sidebar accepts a task dragged onto it.
///
/// The drop target has to recognise itself from the pointer position, because
/// the row being dragged keeps the pointer grab for the whole gesture.
fn a_sidebar_list_becomes_a_drop_target() {
    let window = window_with_content();
    let state = window.global::<AppState>();

    let list_row = ElementHandle::find_by_accessible_label(&window, "Inbox")
        .next()
        .expect("the task list row is not reachable");
    let position = list_row.absolute_position();
    let size = list_row.size();

    state.set_dragging_task_id(SharedString::from("t1"));
    state.set_dragging_project_id(SharedString::from("p1"));
    state.set_drag_x(position.x + size.width / 2.0);
    state.set_drag_y(position.y + size.height / 2.0);
    settle();
    assert_eq!(state.get_drop_list_id(), "l1");

    // Moving off the row gives it up again, so a drop elsewhere is not misread.
    state.set_drag_y(position.y - size.height);
    settle();
    assert_eq!(state.get_drop_list_id(), "");

    // A task from another project cannot land here at all.
    state.set_dragging_project_id(SharedString::from("p2"));
    state.set_drag_y(position.y + size.height / 2.0);
    settle();
    assert_eq!(state.get_drop_list_id(), "");

    state.set_dragging_task_id(SharedString::default());
    settle();
}

fn the_repeat_editor_reaches_its_handlers() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    let task = state
        .get_tasks()
        .row_data(0)
        .expect("the test task should exist");
    state.set_selected_task_id(task.id.clone());
    state.set_selected_task(task);
    state.set_has_selected_task(true);

    // The real handler resolves the task's rule before opening; the test stands
    // in for it so the dialog has a draft to edit.
    let opened = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let opened = Rc::clone(&opened);
        let weak = window.as_weak();
        window
            .global::<Actions>()
            .on_open_recurrence(move |task_id| {
                opened.borrow_mut().push(task_id.to_string());
                let window = weak.upgrade().expect("the window outlives the test");
                let state = window.global::<AppState>();
                state.set_recurrence(recurrence_state(task_id.as_str()));
                state.set_recurrence_open(true);
            });
    }

    let previewed = Rc::new(RefCell::new(Vec::<RecurrenceState>::new()));
    {
        let previewed = Rc::clone(&previewed);
        window
            .global::<Actions>()
            .on_preview_recurrence(move |draft| previewed.borrow_mut().push(draft));
    }

    let saved = Rc::new(RefCell::new(Vec::<RecurrenceState>::new()));
    {
        let saved = Rc::clone(&saved);
        window
            .global::<Actions>()
            .on_save_recurrence(move |draft| saved.borrow_mut().push(draft));
    }

    assert!(
        activate(&window, "Edit the repeat schedule"),
        "the repeat row is not reachable from the detail pane"
    );
    assert_eq!(opened.borrow().as_slice(), ["t1"]);
    settle();

    assert!(
        activate(&window, "Tuesday"),
        "the weekday toggles are not reachable: {:?}",
        accessible_labels(&window)
    );
    settle();
    assert!(
        previewed
            .borrow()
            .last()
            .expect("editing should ask for a preview")
            .tuesday,
        "the toggled weekday did not reach the preview"
    );

    assert!(
        activate(&window, "Month"),
        "the period buttons are not reachable"
    );
    settle();
    assert_eq!(
        previewed
            .borrow()
            .last()
            .expect("changing the period should ask for a preview")
            .unit,
        RecurrenceUnit::Month
    );

    let preview_count = ElementHandle::find_by_accessible_label(&window, "Preview count")
        .find(|element| element.accessible_value().is_some())
        .expect("the preview count input is not reachable");
    assert!(
        preview_count.size().height <= 48.0,
        "the one-line preview count input stretched vertically"
    );
    let preview_count_position = preview_count.absolute_position();

    assert!(activate(&window, "On a date"));
    ElementHandle::find_by_accessible_label(&window, "Choose the last date")
        .next()
        .expect("the end-date editor is not reachable");

    assert!(activate(&window, "After a number of times"));
    let count_editor = ElementHandle::find_by_accessible_label(&window, "Number of times")
        .find(|element| element.accessible_value().is_some())
        .expect("the occurrence-count editor is not reachable");
    assert_eq!(
        count_editor.absolute_position(),
        preview_count_position,
        "the finite and endless repeat-count inputs must be aligned"
    );
    assert!(
        count_editor.size().height <= 48.0,
        "the one-line occurrence-count input stretched vertically"
    );

    assert!(
        activate(&window, "Save"),
        "the save button is not reachable"
    );
    let saved = saved.borrow();
    let draft = saved.last().expect("saving should report the draft");
    assert_eq!(draft.task_id, "t1");
    assert_eq!(draft.unit, RecurrenceUnit::Month);
    assert!(draft.tuesday);
    assert!(
        !window.global::<AppState>().get_recurrence_open(),
        "saving should close the editor"
    );
}

fn the_repeat_editor_can_stop_a_schedule() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    state.set_recurrence(recurrence_state("t1"));
    state.set_recurrence_open(true);
    settle();

    let cleared = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let cleared = Rc::clone(&cleared);
        window
            .global::<Actions>()
            .on_clear_recurrence(move |task_id| cleared.borrow_mut().push(task_id.to_string()));
    }

    assert!(
        activate(&window, "Stop repeating"),
        "the stop-repeating button is not reachable: {:?}",
        accessible_labels(&window)
    );
    assert_eq!(cleared.borrow().as_slice(), ["t1"]);
    assert!(!window.global::<AppState>().get_recurrence_open());
}

/// A subtask is a row of its own below its task: indented, and completed
/// through the same action as any task. Its parent's pane lists it and opens it.
fn subtask_rows_reach_their_handlers() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    let mut task = state
        .get_tasks()
        .row_data(0)
        .expect("the test task should exist");
    task.subtasks = ModelRc::new(VecModel::from(vec![subtask_item("s1", "Pick up bread")]));
    task.subtask_count = 1;
    task.expanded = true;
    let child = subtask_task_item("s1", "Pick up bread");
    state.set_tasks(ModelRc::new(VecModel::from(vec![task.clone(), child])));
    state.set_selected_task_id(task.id.clone());
    state.set_selected_task(task);
    state.set_has_selected_task(true);

    let toggled = Rc::new(RefCell::new(Vec::<String>::new()));
    let deleted = Rc::new(RefCell::new(Vec::<String>::new()));
    let opened = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let toggled = Rc::clone(&toggled);
        let deleted = Rc::clone(&deleted);
        let opened = Rc::clone(&opened);
        let actions = window.global::<Actions>();
        actions.on_toggle_task_completed(move |id| toggled.borrow_mut().push(id.to_string()));
        actions.on_delete_task(move |id| deleted.borrow_mut().push(id.to_string()));
        actions.on_select_task(move |id| opened.borrow_mut().push(id.to_string()));
    }

    let task_checkbox = ElementHandle::find_by_accessible_label(&window, "Buy milk")
        .find(|element| element.accessible_checked().is_some())
        .expect("the parent task checkbox is not reachable");
    let subtask_checkbox = ElementHandle::find_by_accessible_label(&window, "Pick up bread")
        .find(|element| element.accessible_checked().is_some())
        .expect("the subtask row checkbox is not reachable");
    assert!(
        subtask_checkbox.absolute_position().x > task_checkbox.absolute_position().x,
        "the subtask checkbox must be indented to the right of its parent"
    );
    subtask_checkbox.invoke_accessible_default_action();
    // The parent's pane lists it: completing, deleting and opening it.
    assert!(click(&window, "Complete Pick up bread"));
    assert!(activate(&window, "Delete subtask Pick up bread"));
    assert!(activate(&window, "Open subtask Pick up bread"));

    assert_eq!(toggled.borrow().as_slice(), ["s1", "s1"]);
    assert_eq!(deleted.borrow().as_slice(), ["s1"]);
    assert_eq!(opened.borrow().as_slice(), ["s1"]);
}

/// A subtask opens in the task pane: it edits through the task actions, shows
/// the way back up, and leaves out the repeat schedule only a task has.
fn the_subtask_detail_pane_reaches_its_handlers() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    let subtask = subtask_task_item("s1", "Pick up bread");
    state.set_selected_task_id(subtask.id.clone());
    state.set_selected_task(subtask);
    state.set_has_selected_task(true);

    let titles = Rc::new(RefCell::new(Vec::<(String, String)>::new()));
    let statuses = Rc::new(RefCell::new(Vec::<(String, TaskStatus)>::new()));
    let priorities = Rc::new(RefCell::new(Vec::<(String, TaskPriority)>::new()));
    let opened = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let titles = Rc::clone(&titles);
        let statuses = Rc::clone(&statuses);
        let priorities = Rc::clone(&priorities);
        let opened = Rc::clone(&opened);
        let actions = window.global::<Actions>();
        actions.on_update_task_title(move |id, title| {
            titles
                .borrow_mut()
                .push((id.to_string(), title.to_string()));
        });
        actions.on_update_task_status(move |id, status| {
            statuses.borrow_mut().push((id.to_string(), status));
        });
        actions.on_update_task_priority(move |id, priority| {
            priorities.borrow_mut().push((id.to_string(), priority));
        });
        actions.on_select_task(move |id| opened.borrow_mut().push(id.to_string()));
    }
    settle();

    set_value(&window, "Task title", "Pick up rye bread");
    select_next_option(&window, "Change status");
    select_next_option(&window, "Change priority");
    assert!(
        activate(&window, "Open Buy milk"),
        "the parent-task link is not reachable: {:?}",
        accessible_labels(&window)
    );
    assert!(
        ElementHandle::find_by_accessible_label(&window, "Edit the repeat schedule")
            .next()
            .is_none(),
        "a subtask does not repeat on its own"
    );

    assert_eq!(
        titles.borrow().as_slice(),
        [("s1".to_string(), "Pick up rye bread".to_string())]
    );
    assert_eq!(
        statuses.borrow().as_slice(),
        [("s1".to_string(), TaskStatus::InProgress)]
    );
    assert_eq!(
        priorities.borrow().as_slice(),
        [("s1".to_string(), TaskPriority::Low)]
    );
    assert_eq!(opened.borrow().as_slice(), ["t1"]);
}

/// The task detail pane offered only a due date, although the design and the
/// model both carry a start date for tasks that span a period.
fn the_start_date_editor_reaches_its_handlers() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    let task = state
        .get_tasks()
        .row_data(0)
        .expect("the test task should exist");
    state.set_selected_task_id(task.id.clone());
    state.set_selected_task(task);
    state.set_has_selected_task(true);

    let ranged = Rc::new(RefCell::new(Vec::<(String, bool)>::new()));
    {
        let ranged = Rc::clone(&ranged);
        window
            .global::<Actions>()
            .on_set_task_range(move |task_id, is_range| {
                ranged.borrow_mut().push((task_id.to_string(), is_range));
            });
    }

    // A task without a range shows the deadline alone.
    assert!(
        ElementHandle::find_by_accessible_label(&window, "Edit start date")
            .next()
            .is_none(),
        "the start-date picker must stay hidden until the range is on"
    );
    assert!(activate(&window, "Use a start and due date"));
    assert_eq!(ranged.borrow().as_slice(), [("t1".to_string(), true)]);

    let mut ranged_task = state.get_selected_task();
    ranged_task.is_range_date = true;
    // The clear affordance only appears once there is a value to clear.
    ranged_task.has_start = true;
    ranged_task.start_label = SharedString::from("2026-09-06 09:00");
    state.set_selected_task(ranged_task);
    settle();

    let cleared = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let cleared = Rc::clone(&cleared);
        window
            .global::<Actions>()
            .on_clear_task_start(move |task_id| cleared.borrow_mut().push(task_id.to_string()));
    }
    assert!(
        ElementHandle::find_by_accessible_label(&window, "Edit start date")
            .next()
            .is_some(),
        "the start-date picker is not reachable: {:?}",
        accessible_labels(&window)
    );
    assert!(activate(&window, "Clear start date"));
    assert_eq!(cleared.borrow().as_slice(), ["t1"]);
}

/// Data sync lists the changes Automerge never received so they can be retried.
/// Settings > Account lists the users on this device; a new name is sent on
/// Enter, an empty one is not sent at all.
fn the_account_settings_reach_their_handler() {
    let window = window_with_content();
    let renamed = Rc::new(RefCell::new(Vec::<(String, String)>::new()));
    {
        let seen = Rc::clone(&renamed);
        window
            .global::<Actions>()
            .on_rename_account_user(move |user_id, name| {
                seen.borrow_mut()
                    .push((user_id.to_string(), name.to_string()))
            });
    }
    let settings = window.global::<SettingsState>();
    settings.set_account_users(ModelRc::new(VecModel::from(vec![AccountUserItem {
        user_id: SharedString::from("u1"),
        display_name: SharedString::from("Alice"),
        email: SharedString::new(),
        kind: AccountUserKind::Local,
        primary: true,
    }])));
    settings.set_selected_category(SettingsCategory::Account);
    settings.set_open(true);
    settle();
    scroll_settings_to(&window, "Display name of Alice");

    let field = || {
        ElementHandle::find_by_accessible_label(&window, "Display name of Alice")
            .find(|element| element.accessible_value().is_some())
            .expect("the name field is reachable")
    };
    field().mock_single_click(slint::platform::PointerEventButton::Left);
    settle();
    // Spaces alone are refused by the core, which puts the stored name back.
    field().set_accessible_value("");
    settle();
    press_key(&window, char::from(slint::platform::Key::Return));
    assert!(renamed.borrow().is_empty(), "a blank name was sent");
    assert_eq!(field().accessible_value().as_deref(), Some("Alice"));

    field().set_accessible_value("Alicia");
    settle();
    press_key(&window, char::from(slint::platform::Key::Return));
    assert_eq!(
        renamed.borrow().as_slice(),
        [("u1".to_string(), "Alicia".to_string())]
    );
}

/// The signing-key section offers to make keys only where the OS can keep them,
/// and shows the recovery key until it is dismissed.
fn the_signing_keys_reach_their_handlers() {
    let window = window_with_content();
    let set_up = Rc::new(RefCell::new(0));
    let dismissed = Rc::new(RefCell::new(0));
    {
        let actions = window.global::<Actions>();
        let count = Rc::clone(&set_up);
        actions.on_set_up_signing(move || *count.borrow_mut() += 1);
        let count = Rc::clone(&dismissed);
        actions.on_dismiss_recovery_code(move || *count.borrow_mut() += 1);
    }
    let settings = window.global::<SettingsState>();
    settings.set_selected_category(SettingsCategory::Account);
    settings.set_open(true);

    window.global::<Capabilities>().set_credential_store(false);
    settle();
    scroll_settings_to(&window, "Signing keys");
    assert!(
        !activate(&window, "Make signing keys"),
        "no keys are offered without a secure place to keep them"
    );

    window.global::<Capabilities>().set_credential_store(true);
    settle();
    scroll_settings_to(&window, "Make signing keys");
    assert!(activate(&window, "Make signing keys"));
    assert_eq!(*set_up.borrow(), 1);

    settings.set_signing_fingerprint("abcd-ef01".into());
    settings.set_signing_recovery_code("AAAA-BBBB".into());
    settle();
    scroll_settings_to(&window, "I have written it down");
    assert!(
        accessible_labels(&window)
            .iter()
            .any(|label| label == "Fingerprint: abcd-ef01"),
        "the fingerprint is shown once keys exist"
    );
    assert!(
        !activate(&window, "Make signing keys"),
        "keys are made only once"
    );
    assert!(activate(&window, "I have written it down"));
    assert_eq!(*dismissed.borrow(), 1);
}

/// The sync folder, device approval and key revocation controls reach their
/// handlers, and only where the device can keep keys and pick folders.
fn the_folder_sync_controls_reach_their_handlers() {
    let window = window_with_content();
    let calls = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let actions = window.global::<Actions>();
        let log = |name: &'static str| {
            let calls = Rc::clone(&calls);
            move || calls.borrow_mut().push(name.to_string())
        };
        actions.on_choose_sync_folder(log("choose"));
        actions.on_sync_folder_now(log("sync"));
        actions.on_discard_quarantined(log("discard"));
        let seen = Rc::clone(&calls);
        actions.on_join_folder_user(move |id| seen.borrow_mut().push(format!("join {id}")));
        let seen = Rc::clone(&calls);
        actions.on_approve_device(move |id| seen.borrow_mut().push(format!("approve {id}")));
        let seen = Rc::clone(&calls);
        actions.on_revoke_device_key(move |id| seen.borrow_mut().push(format!("revoke {id}")));
        let seen = Rc::clone(&calls);
        actions.on_set_project_manual_sync(move |id, manual| {
            seen.borrow_mut().push(format!("manual {id} {manual}"))
        });
    }
    let capabilities = window.global::<Capabilities>();
    capabilities.set_folder_picker(true);
    capabilities.set_credential_store(true);
    let settings = window.global::<SettingsState>();
    settings.set_selected_category(SettingsCategory::DataSync);
    settings.set_open(true);
    settle();
    scroll_settings_to(&window, "Choose a sync folder");
    assert!(activate(&window, "Choose a sync folder"));

    settings.set_folder_choice("content://storage/tree/42".into());
    settings.set_folder_choice_name("Flequit sync".into());
    settings.set_folder_candidates(ModelRc::new(VecModel::from(vec![FolderUserItem {
        user_id: "u1".into(),
        display_name: "Alice".into(),
        fingerprint: "abcd".into(),
    }])));
    settle();
    assert!(
        accessible_labels(&window).contains(&"Flequit sync".to_string()),
        "the folder is shown by its name"
    );
    scroll_settings_to(&window, "Join as Alice");
    assert!(activate(&window, "Join as Alice"));

    settings.set_folder_choice("".into());
    settings.set_sync_folder("/cloud/Flequit".into());
    settings.set_sync_projects(ModelRc::new(VecModel::from(vec![SyncProjectItem {
        project_id: "p1".into(),
        name: "Work".into(),
        manual: false,
    }])));
    settings.set_quarantined_changes(ModelRc::new(VecModel::from(vec![QuarantineItem {
        document: "project_p1.automerge".into(),
        reason: "unsigned".into(),
    }])));
    settle();
    scroll_settings_to(&window, "Sync now");
    assert!(activate(&window, "Sync now"));
    scroll_settings_to(&window, "Work");
    assert!(
        activate(&window, "Work"),
        "the manual-sync checkbox is reachable"
    );
    scroll_settings_to(&window, "Discard held-back changes");
    assert!(activate(&window, "Discard held-back changes"));

    settings.set_selected_category(SettingsCategory::Account);
    settings.set_pending_devices(ModelRc::new(VecModel::from(vec![PendingDeviceItem {
        device_id: "d2".into(),
        device_name: "Laptop".into(),
        code: "123456 654321".into(),
        on_server: false,
        is_browser: false,
    }])));
    settings.set_device_keys(ModelRc::new(VecModel::from(vec![
        DeviceKeyItem {
            key_id: "k1".into(),
            fingerprint: "1111".into(),
            role: "device".into(),
            revoked: false,
            this_device: true,
        },
        DeviceKeyItem {
            key_id: "k2".into(),
            fingerprint: "2222".into(),
            role: "device".into(),
            revoked: false,
            this_device: false,
        },
    ])));
    settle();
    scroll_settings_to(&window, "Approve Laptop");
    assert!(activate(&window, "Approve Laptop"));
    scroll_settings_to(&window, "Revoke 2222");
    assert!(activate(&window, "Revoke 2222"));
    assert!(
        !activate(&window, "Revoke 1111"),
        "this device's own key cannot be revoked"
    );

    assert_eq!(
        calls.borrow().as_slice(),
        [
            "choose",
            "join u1",
            "sync",
            "manual p1 true",
            "discard",
            "approve d2",
            "revoke k2",
        ]
    );

    // Without a credential store there is nothing to sign with: no folder sync.
    capabilities.set_credential_store(false);
    settings.set_sync_folder("".into());
    settings.set_selected_category(SettingsCategory::DataSync);
    settle();
    assert!(!activate(&window, "Choose a sync folder"));
}

fn the_sync_server_controls_reach_their_handlers() {
    let window = window_with_content();
    let calls = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let actions = window.global::<Actions>();
        let log = |name: &'static str| {
            let calls = Rc::clone(&calls);
            move || calls.borrow_mut().push(name.to_string())
        };
        actions.on_cancel_server_login(log("cancel"));
        actions.on_let_server_read(log("let them read"));
        let seen = Rc::clone(&calls);
        actions.on_prepare_server_recovery(move |code| {
            seen.borrow_mut().push(format!("recovery {code}"))
        });
        actions.on_disconnect_server(log("disconnect"));
        actions.on_open_server_account(log("account page"));
        actions.on_sync_folder_now(log("sync"));
        let seen = Rc::clone(&calls);
        actions.on_connect_server(move |url| seen.borrow_mut().push(format!("connect {url}")));
        let seen = Rc::clone(&calls);
        actions.on_set_project_on_server(move |id, on_server| {
            seen.borrow_mut().push(format!("project {id} {on_server}"))
        });
        let seen = Rc::clone(&calls);
        actions.on_approve_server_device(move |id, code| {
            seen.borrow_mut().push(format!("approve {id} {code}"))
        });
        let seen = Rc::clone(&calls);
        actions.on_reject_server_device(move |id| seen.borrow_mut().push(format!("reject {id}")));
        actions.on_approve_device(|_| panic!("the device asked through the server"));
    }
    let capabilities = window.global::<Capabilities>();
    capabilities.set_credential_store(true);
    let settings = window.global::<SettingsState>();
    settings.set_selected_category(SettingsCategory::DataSync);
    settings.set_open(true);
    settle();
    assert!(
        !activate(&window, "Log in to a server"),
        "hidden where the browser cannot come back to the app"
    );

    capabilities.set_browser_login(true);
    settle();
    scroll_settings_to(&window, "Server address");
    set_value(&window, "Server address", "https://sync.example");
    settle();
    assert!(activate(&window, "Log in to a server"));
    settings.set_server_login_open(true);
    settle();
    scroll_settings_to(&window, "Cancel login");
    assert!(activate(&window, "Cancel login"));

    settings.set_server_login_open(false);
    settings.set_server_url("https://sync.example/".into());
    settings.set_server_projects(ModelRc::new(VecModel::from(vec![
        ServerProjectItem {
            project_id: "p1".into(),
            name: "Work".into(),
            on_server: false,
            shared: false,
        },
        ServerProjectItem {
            project_id: "p2".into(),
            name: "Team".into(),
            on_server: false,
            shared: true,
        },
    ])));
    settle();
    scroll_settings_to(&window, "Sync with the server now");
    assert!(activate(&window, "Sync with the server now"));

    // Who can read the content is said once it is known.
    let can_read = "The people who run this server can read what is on it.";
    let shown = |text: &str| ElementHandle::find_by_accessible_label(&window, text).count();
    assert_eq!(shown(can_read), 0);
    settings.set_server_content(ServerContent::Readable);
    settle();
    assert_eq!(shown(can_read), 1);
    settings.set_server_content(ServerContent::Sealed);
    settings.set_server_lacks_recovery(true);
    settle();
    assert_eq!(shown(can_read), 0);
    scroll_settings_to(&window, "Recovery key for the server");
    set_value(&window, "Recovery key for the server", "ABCD");
    settle();
    scroll_settings_to(&window, "Use the recovery key for the server");
    assert!(activate(&window, "Use the recovery key for the server"));
    settings.set_server_lacks_recovery(false);
    // A change that hides it is only told. One that opens it asks, twice.
    settings.set_server_is_hiding(true);
    settle();
    let hiding = "The people who run this server are changing it so that they can no longer read what is on it. Your devices do their part when they sync.";
    assert_eq!(shown(hiding), 1);
    settings.set_server_is_hiding(false);
    settings.set_server_asks_to_read(true);
    settle();
    assert_eq!(shown(hiding), 0);
    scroll_settings_to(&window, "Let them read it");
    assert!(activate(&window, "Let them read it"));
    settle();
    scroll_settings_to(&window, "Allow reading");
    assert!(activate(&window, "Allow reading"));
    settings.set_server_asks_to_read(false);
    settle();
    scroll_settings_to(&window, "Keep Work on the server");
    assert!(activate(&window, "Keep Work on the server"));
    // Members stop receiving it, so this asks once more.
    settings.set_server_projects(ModelRc::new(VecModel::from(vec![ServerProjectItem {
        project_id: "p2".into(),
        name: "Team".into(),
        on_server: true,
        shared: true,
    }])));
    settle();
    scroll_settings_to(&window, "Keep Team on the server");
    assert!(activate(&window, "Keep Team on the server"));
    settle();
    scroll_settings_to(&window, "Delete Team from the server");
    assert!(activate(&window, "Delete Team from the server"));
    settle();
    scroll_settings_to(&window, "Change how you log in");
    assert!(activate(&window, "Change how you log in"));
    scroll_settings_to(&window, "Log out of the server");
    assert!(activate(&window, "Log out of the server"));

    settings.set_server_problem("server.login-required".into());
    settle();
    scroll_settings_to(&window, "Log in again");
    assert!(activate(&window, "Log in again"));
    assert!(!activate(&window, "Sync with the server now"));

    settings.set_selected_category(SettingsCategory::Account);
    settings.set_pending_devices(ModelRc::new(VecModel::from(vec![PendingDeviceItem {
        device_id: "r1".into(),
        device_name: "Laptop".into(),
        code: "123456".into(),
        on_server: true,
        is_browser: false,
    }])));
    settle();
    scroll_settings_to(&window, "Approve Laptop");
    assert!(activate(&window, "Approve Laptop"));
    assert!(activate(&window, "Reject Laptop"));

    assert_eq!(
        calls.borrow().as_slice(),
        [
            "connect https://sync.example",
            "cancel",
            "sync",
            "recovery ABCD",
            "let them read",
            "project p1 true",
            "project p2 false",
            "account page",
            "disconnect",
            "connect https://sync.example/",
            "approve r1 123456",
            "reject r1",
        ]
    );
}

/// A calendar cannot be made from a search that cannot be read: the condition
/// would be left out and tasks the user never chose exported.
fn the_calendar_export_controls_reach_their_handlers() {
    let window = window_with_content();
    let calls = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let actions = window.global::<Actions>();
        let seen = Rc::clone(&calls);
        actions.on_add_calendar_feed(move |name| seen.borrow_mut().push(format!("add {name}")));
        let seen = Rc::clone(&calls);
        actions.on_use_search_for_calendar_feed(move |id| {
            seen.borrow_mut().push(format!("search {id}"))
        });
        let seen = Rc::clone(&calls);
        actions.on_remove_calendar_feed(move |id| seen.borrow_mut().push(format!("remove {id}")));
    }
    window
        .global::<Capabilities>()
        .set_arbitrary_file_path(true);
    let settings = window.global::<SettingsState>();
    settings.set_calendar_feeds(ModelRc::new(VecModel::from(vec![CalendarFeedItem {
        id: "f1".into(),
        name: "Work".into(),
        query: "@Work".into(),
        file: "/cloud/Work.ics".into(),
        event_count: 3,
        problem: CalendarFeedProblem::None,
    }])));
    settings.set_selected_category(SettingsCategory::DataSync);
    settings.set_open(true);
    settle();

    scroll_settings_to(&window, "Stop exporting Work");
    assert!(activate(&window, "Use the current search for Work"));
    assert!(activate(&window, "Stop exporting Work"));

    scroll_settings_to(&window, "Choose a folder and export");
    activate(&window, "Choose a folder and export");
    assert_eq!(calls.borrow().len(), 2, "a calendar needs a name");
    set_value(&window, "Calendar name", "Home");
    window
        .global::<AppState>()
        .set_search_unresolved("@Gone".into());
    settle();
    activate(&window, "Choose a folder and export");
    assert_eq!(calls.borrow().len(), 2, "the search cannot be read");
    window.global::<AppState>().set_search_unresolved("".into());
    settle();
    assert!(activate(&window, "Choose a folder and export"));

    assert_eq!(*calls.borrow(), ["search f1", "remove f1", "add Home"]);
}

/// A link reads without a login, so replacing one asks first and a new one
/// stays on the screen until the user has it.
fn the_calendar_link_controls_reach_their_handlers() {
    let window = window_with_content();
    let calls = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let actions = window.global::<Actions>();
        let seen = Rc::clone(&calls);
        actions.on_add_server_calendar(move |name| seen.borrow_mut().push(format!("add {name}")));
        let seen = Rc::clone(&calls);
        actions.on_use_search_for_server_calendar(move |id| {
            seen.borrow_mut().push(format!("search {id}"))
        });
        let seen = Rc::clone(&calls);
        actions.on_rotate_server_calendar(move |id, name| {
            seen.borrow_mut().push(format!("rotate {id} {name}"))
        });
        let seen = Rc::clone(&calls);
        actions.on_remove_server_calendar(move |id| seen.borrow_mut().push(format!("remove {id}")));
        let seen = Rc::clone(&calls);
        actions
            .on_dismiss_server_calendar_link(move || seen.borrow_mut().push("dismiss".to_string()));
    }
    let settings = window.global::<SettingsState>();
    settings.set_server_calendars(ModelRc::new(VecModel::from(vec![ServerCalendarItem {
        id: "c1".into(),
        name: "Work".into(),
        query: "@Work".into(),
        last_fetched: "".into(),
        problem: ServerCalendarProblem::NoProjects,
    }])));
    settings.set_selected_category(SettingsCategory::DataSync);
    settings.set_open(true);
    settle();
    assert!(
        !activate(&window, "Delete the link of Work"),
        "there are no links without a server"
    );

    settings.set_server_url("https://sync.example/".into());
    settings.set_server_content(ServerContent::Readable);
    settings.set_server_calendar_link("https://sync.example/calendar/x.ics".into());
    settle();
    scroll_settings_to(&window, "Delete the link of Work");
    assert!(activate(&window, "Use the current search for Work"));
    assert!(activate(&window, "Make a new link for Work"));
    settle();
    assert_eq!(calls.borrow().len(), 1, "replacing a link asks first");
    assert!(activate(&window, "Replace the link"));
    settle();
    assert!(activate(&window, "Delete the link of Work"));

    scroll_settings_to(&window, "Make a calendar link");
    assert!(activate(&window, "I copied the link"));
    activate(&window, "Make a calendar link");
    assert_eq!(calls.borrow().len(), 4, "a link needs a name");
    set_value(&window, "Name of the calendar link", "Home");
    settings.set_server_calendars_full(true);
    settle();
    activate(&window, "Make a calendar link");
    assert_eq!(calls.borrow().len(), 4, "the server allows no more");
    settings.set_server_calendars_full(false);
    settle();
    scroll_settings_to(&window, "Make a calendar link");
    assert!(activate(&window, "Make a calendar link"));
    assert_eq!(
        *calls.borrow(),
        [
            "search c1",
            "rotate c1 Work",
            "remove c1",
            "dismiss",
            "add Home"
        ]
    );

    // A server that cannot read the tasks makes none.
    settings.set_server_content(ServerContent::Sealed);
    settle();
    assert!(!activate(&window, "Make a calendar link"));
}

/// The operator gets to sign for the user, so nothing is offered before the
/// server was asked, and stopping asks first because it signs browsers out.
fn the_web_access_controls_reach_their_handlers() {
    let window = window_with_content();
    let calls = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let actions = window.global::<Actions>();
        let seen = Rc::clone(&calls);
        actions.on_turn_on_web_access(move || seen.borrow_mut().push("on".to_string()));
        let seen = Rc::clone(&calls);
        actions.on_turn_off_web_access(move || seen.borrow_mut().push("off".to_string()));
        let seen = Rc::clone(&calls);
        actions.on_end_server_login(move |id| seen.borrow_mut().push(format!("end {id}")));
        let seen = Rc::clone(&calls);
        actions.on_disconnect_server(move || seen.borrow_mut().push("leave".to_string()));
    }
    let settings = window.global::<SettingsState>();
    settings.set_server_url("https://sync.example/".into());
    settings.set_selected_category(SettingsCategory::DataSync);
    settings.set_open(true);
    settle();
    assert!(!activate(&window, "Allow use on the web"));

    settings.set_web_access(WebAccessState::Off);
    settle();
    scroll_settings_to(&window, "Allow use on the web");
    assert!(activate(&window, "Allow use on the web"));

    settings.set_web_access(WebAccessState::On);
    let login = |id: &str, name: &str, is_current: bool| ServerLoginItem {
        id: id.into(),
        name: name.into(),
        is_browser: !is_current,
        is_current,
        last_used: "2026-12-28".into(),
    };
    settings.set_server_logins(ModelRc::new(VecModel::from(vec![
        login("s1", "Desktop", true),
        login("s2", "Firefox", false),
    ])));
    settle();
    scroll_settings_to(&window, "Stop use on the web");
    assert!(activate(&window, "Stop use on the web"));
    settle();
    assert_eq!(calls.borrow().len(), 1, "stopping asks first");
    assert!(activate(&window, "Stop and sign out the browsers"));
    settle();
    scroll_settings_to(&window, "Sign out Firefox");
    assert!(activate(&window, "Sign out Firefox"));
    assert!(
        !activate(&window, "Sign out Desktop"),
        "this device logs out with the server's own button"
    );

    // A browser has no key to allow anything with, but it signs itself out.
    window.global::<Capabilities>().set_server_storage(true);
    settle();
    assert!(!activate(&window, "Stop use on the web"));
    let reminds = || {
        ElementHandle::find_by_accessible_label(&window, "Your recovery key")
            .next()
            .is_some()
    };
    assert!(!reminds());
    settings.set_web_access(WebAccessState::OnlyWeb);
    settle();
    assert!(reminds(), "without the app, only the recovery key adds it");
    scroll_settings_to(&window, "Sign out");
    let place = |label: &str| {
        let element = ElementHandle::find_by_accessible_label(&window, label)
            .next()
            .unwrap();
        let top = element.absolute_position().y;
        (top, top + element.size().height)
    };
    let (top, bottom) = place(
        "You use Flequit only in browsers so far. Check that you still have the recovery key you wrote down when you started: adding the app takes it, and it cannot be shown again.",
    );
    assert!(bottom - top > 20.0, "the text takes more than a line");
    assert!(bottom <= place("Sign out").0, "nothing covers it");
    assert!(activate(&window, "Sign out"));
    assert_eq!(*calls.borrow(), ["on", "off", "end s2", "leave"]);
}

fn the_project_sharing_controls_reach_their_handlers() {
    let window = window_with_content();
    let calls = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let actions = window.global::<Actions>();
        let seen = Rc::clone(&calls);
        actions.on_share_project(move |id| seen.borrow_mut().push(format!("share {id}")));
        let seen = Rc::clone(&calls);
        actions.on_join_shared_project(move |code| seen.borrow_mut().push(format!("join {code}")));
        let seen = Rc::clone(&calls);
        actions.on_approve_member(move |project, user, role| {
            seen.borrow_mut()
                .push(format!("approve {project} {user} {role}"))
        });
        let seen = Rc::clone(&calls);
        actions.on_reject_member(move |project, user| {
            seen.borrow_mut().push(format!("reject {project} {user}"))
        });
        let seen = Rc::clone(&calls);
        actions.on_remove_member(move |project, user| {
            seen.borrow_mut().push(format!("remove {project} {user}"))
        });
        let seen = Rc::clone(&calls);
        actions.on_stop_sharing(move |id| seen.borrow_mut().push(format!("stop {id}")));
        let seen = Rc::clone(&calls);
        actions.on_transfer_ownership(move |project, user| {
            seen.borrow_mut()
                .push(format!("hand over {project} {user}"))
        });
        let seen = Rc::clone(&calls);
        actions.on_leave_project(move |id| seen.borrow_mut().push(format!("leave {id}")));
        let seen = Rc::clone(&calls);
        actions.on_link_shared_folder(move |id| seen.borrow_mut().push(format!("link {id}")));
    }
    let capabilities = window.global::<Capabilities>();
    capabilities.set_folder_picker(true);
    capabilities.set_credential_store(true);
    let settings = window.global::<SettingsState>();
    settings.set_shareable_projects(ModelRc::new(VecModel::from(vec![SyncProjectItem {
        project_id: "p2".into(),
        name: "Home".into(),
        manual: false,
    }])));
    settings.set_unlinked_projects(ModelRc::new(VecModel::from(vec![SyncProjectItem {
        project_id: "p3".into(),
        name: "Club".into(),
        manual: false,
    }])));
    let own = SharedProjectItem {
        project_id: "p1".into(),
        name: "Work".into(),
        folder: "/cloud/Work".into(),
        is_owner: true,
        invite_code: "FLQ1-ABC".into(),
        received: true,
        members: ModelRc::new(VecModel::from(vec![
            MemberItem {
                user_id: "me".into(),
                display_name: "Me".into(),
                role: "owner".into(),
                is_me: true,
            },
            MemberItem {
                user_id: "u2".into(),
                display_name: "Bob".into(),
                role: "viewer".into(),
                is_me: false,
            },
        ])),
        requests: ModelRc::new(VecModel::from(vec![MemberRequestItem {
            user_id: "u3".into(),
            display_name: "Carol".into(),
            fingerprint: "abcd 1234".into(),
            on_server: false,
        }])),
        ..Default::default()
    };
    let joined = |id: &str, name: &str, has_left| SharedProjectItem {
        project_id: id.into(),
        name: name.into(),
        folder: "/cloud/Joined".into(),
        received: true,
        has_left,
        ..Default::default()
    };
    settings.set_shared_projects(ModelRc::new(VecModel::from(vec![
        own,
        joined("p4", "Band", false),
        joined("p5", "Trip", true),
    ])));
    settings.set_selected_category(SettingsCategory::DataSync);
    settings.set_open(true);
    settle();

    scroll_settings_to(&window, "Approve Carol");
    assert!(activate(&window, "Approve Carol"));
    assert!(activate(&window, "Reject Carol"));
    scroll_settings_to(&window, "Remove Bob");
    assert!(activate(&window, "Remove Bob"));
    assert!(
        !activate(&window, "Remove Me"),
        "the owner cannot be removed"
    );
    // Handing over and leaving ask once more before they act.
    assert!(!activate(&window, "Hand over to Bob"));
    assert!(activate(&window, "Make Bob the owner"));
    settle();
    scroll_settings_to(&window, "Hand over to Bob");
    assert!(activate(&window, "Cancel"));
    settle();
    assert!(!activate(&window, "Hand over to Bob"));
    scroll_settings_to(&window, "Make Bob the owner");
    assert!(activate(&window, "Make Bob the owner"));
    settle();
    scroll_settings_to(&window, "Hand over to Bob");
    assert!(activate(&window, "Hand over to Bob"));
    settle();

    assert!(!activate(&window, "Leave Work"), "the owner cannot leave");
    scroll_settings_to(&window, "Leave Band");
    assert!(activate(&window, "Leave Band"));
    settle();
    scroll_settings_to(&window, "Leave now");
    assert!(activate(&window, "Leave now"));
    settle();
    scroll_settings_to(&window, "Stop syncing Trip on this device");
    assert!(!activate(&window, "Leave Trip"), "already left");
    scroll_settings_to(&window, "Choose the shared folder of Club");
    assert!(activate(&window, "Choose the shared folder of Club"));

    scroll_settings_to(&window, "Stop syncing Work on this device");
    assert!(activate(&window, "Stop syncing Work on this device"));
    scroll_settings_to(&window, "Share Home");
    assert!(activate(&window, "Share Home"));

    scroll_settings_to(&window, "Invite code to join a project");
    set_value(&window, "Invite code to join a project", "FLQ1-XYZ");
    scroll_settings_to(&window, "Ask to join");
    assert!(activate(&window, "Ask to join"));

    assert_eq!(
        calls.borrow().as_slice(),
        [
            "approve p1 u3 editor",
            "reject p1 u3",
            "remove p1 u2",
            "hand over p1 u2",
            "leave p4",
            "link p3",
            "stop p1",
            "share p2",
            "join FLQ1-XYZ",
        ]
    );
}

/// Projects shared through the server work where no folder can be picked.
fn sharing_through_the_server_reaches_its_handlers() {
    let window = window_with_content();
    let calls = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let actions = window.global::<Actions>();
        let seen = Rc::clone(&calls);
        actions.on_approve_server_member(move |project, user, fingerprint, role| {
            seen.borrow_mut()
                .push(format!("approve {project} {user} {fingerprint} {role}"))
        });
        let seen = Rc::clone(&calls);
        actions.on_reject_server_member(move |project, user, fingerprint| {
            seen.borrow_mut()
                .push(format!("reject {project} {user} {fingerprint}"))
        });
        let seen = Rc::clone(&calls);
        actions.on_withdraw_join(move |id| seen.borrow_mut().push(format!("withdraw {id}")));
        let seen = Rc::clone(&calls);
        actions.on_leave_project(move |id| seen.borrow_mut().push(format!("leave {id}")));
        actions.on_approve_member(|_, _, _| panic!("asked through the server"));
        actions.on_reject_member(|_, _| panic!("asked through the server"));
    }
    let capabilities = window.global::<Capabilities>();
    capabilities.set_folder_picker(false);
    capabilities.set_credential_store(true);
    capabilities.set_browser_login(true);
    let settings = window.global::<SettingsState>();
    settings.set_shared_projects(ModelRc::new(VecModel::from(vec![
        SharedProjectItem {
            project_id: "p1".into(),
            name: "Work".into(),
            on_server: true,
            is_owner: true,
            server_invite_code: "FLQS1-ABC".into(),
            received: true,
            requests: ModelRc::new(VecModel::from(vec![MemberRequestItem {
                user_id: "u3".into(),
                display_name: "Carol".into(),
                fingerprint: "abcd 1234".into(),
                on_server: true,
            }])),
            ..Default::default()
        },
        SharedProjectItem {
            project_id: "p2".into(),
            name: "Band".into(),
            on_server: true,
            received: true,
            ..Default::default()
        },
        SharedProjectItem {
            project_id: "p3".into(),
            waiting: true,
            ..Default::default()
        },
    ])));
    settings.set_selected_category(SettingsCategory::DataSync);
    settings.set_open(true);
    settle();

    scroll_settings_to(&window, "Invite people to Work");
    assert!(activate(&window, "Invite people to Work"));
    settle();
    scroll_settings_to(&window, "Server invite code for Work");
    scroll_settings_to(&window, "Approve Carol");
    assert!(activate(&window, "Approve Carol"));
    assert!(activate(&window, "Reject Carol"));
    assert!(
        !activate(&window, "Stop syncing Work on this device"),
        "there is no folder to forget"
    );
    scroll_settings_to(&window, "Leave Band");
    assert!(activate(&window, "Leave Band"));
    settle();
    scroll_settings_to(&window, "Leave now");
    assert!(activate(&window, "Leave now"));
    settle();
    scroll_settings_to(&window, "Stop asking to join");
    assert!(activate(&window, "Stop asking to join"));

    assert_eq!(
        calls.borrow().as_slice(),
        [
            "approve p1 u3 abcd 1234 editor",
            "reject p1 u3 abcd 1234",
            "leave p2",
            "withdraw p3",
        ]
    );
}

fn the_data_sync_settings_reach_their_handlers() {
    let window = window_with_content();
    let refreshed = Rc::new(RefCell::new(0));
    let retried = Rc::new(RefCell::new(Vec::<String>::new()));
    let retried_all = Rc::new(RefCell::new(0));
    let repaired = Rc::new(RefCell::new(0));
    {
        let actions = window.global::<Actions>();
        let count = Rc::clone(&refreshed);
        actions.on_refresh_sync_status(move || *count.borrow_mut() += 1);
        let seen = Rc::clone(&retried);
        actions.on_requeue_failed_sync_change(move |id| seen.borrow_mut().push(id.to_string()));
        let count = Rc::clone(&retried_all);
        actions.on_requeue_all_failed_sync_changes(move || *count.borrow_mut() += 1);
        let count = Rc::clone(&repaired);
        actions.on_repair_failed_sync_changes(move || *count.borrow_mut() += 1);
    }
    let settings = window.global::<SettingsState>();
    settings.set_sync_available(true);
    settings.set_sync_failed_count(1);
    settings.set_sync_failed_changes(ModelRc::new(VecModel::from(vec![FailedSyncChangeItem {
        id: SharedString::from("42"),
        kind: SharedString::from("task.save"),
        document: SharedString::from("project:p1"),
        attempts: 10,
        error: SharedString::from("disk full"),
        created_at: SharedString::from("2026-09-26 10:00"),
    }])));
    settings.set_selected_category(SettingsCategory::DataSync);
    settings.set_open(true);
    settle();

    // Showing the section reads the queue, so the numbers are never stale.
    assert!(*refreshed.borrow() >= 1);
    scroll_settings_to(&window, "Retry task.save");
    assert!(activate(&window, "Retry task.save"));
    assert_eq!(retried.borrow().as_slice(), ["42"]);
    assert!(activate(&window, "Retry all"));
    assert_eq!(*retried_all.borrow(), 1);
    assert!(activate(&window, "Fix with saved data"));
    assert_eq!(*repaired.borrow(), 1);
    let before = *refreshed.borrow();
    assert!(activate(&window, "Refresh"));
    assert_eq!(*refreshed.borrow(), before + 1);
}

/// The language switch had a Rust handler but no control anywhere in the UI.
fn the_language_switch_reaches_its_handler() {
    let window = window_with_content();
    window.global::<SettingsState>().set_open(true);
    window
        .global::<SettingsState>()
        .set_selected_category(SettingsCategory::Basic);
    settle();

    let chosen = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let chosen = Rc::clone(&chosen);
        window
            .global::<Actions>()
            .on_update_language(move |locale| chosen.borrow_mut().push(locale.to_string()));
    }

    assert!(
        activate(&window, "日本語"),
        "the language choices are not reachable: {:?}",
        accessible_labels(&window)
    );
    assert_eq!(chosen.borrow().as_slice(), ["ja"]);
}

/// Recurrence presets are a settings-owned list the repeat editor reads, so
/// both ends are exercised here.
fn recurrence_presets_reach_their_handlers() {
    let window = window_with_content();
    let settings = window.global::<SettingsState>();
    settings.set_open(true);
    settings.set_selected_category(SettingsCategory::Basic);
    settings.set_recurrence_presets(ModelRc::new(VecModel::from(vec![
        RecurrencePresetSetting {
            interval: 2,
            unit: RecurrenceUnit::Week,
            name: SharedString::new(),
        },
    ])));
    settle();

    let added = Rc::new(RefCell::new(Vec::<(i32, RecurrenceUnit, String)>::new()));
    let removed = Rc::new(RefCell::new(Vec::<(i32, RecurrenceUnit)>::new()));
    {
        let added = Rc::clone(&added);
        let removed = Rc::clone(&removed);
        let actions = window.global::<Actions>();
        actions.on_add_recurrence_preset(move |interval, unit, name| {
            added.borrow_mut().push((interval, unit, name.to_string()));
        });
        actions.on_remove_recurrence_preset(move |interval, unit| {
            removed.borrow_mut().push((interval, unit));
        });
    }

    scroll_settings_to(&window, "Add recurrence preset");
    assert!(
        activate(&window, "Add recurrence preset"),
        "the preset controls are not reachable: {:?}",
        accessible_labels(&window)
    );
    settle();
    // The form opens below the fold; only visible controls enter the test tree.
    scroll_settings_to(&window, "Recurrence preset name");
    set_value(&window, "Recurrence preset name", "隔週");
    scroll_settings_to(&window, "Save recurrence preset");
    assert!(activate(&window, "Save recurrence preset"));
    settle();
    scroll_settings_to(&window, "Remove the Every 2 weeks preset");
    assert!(activate(&window, "Remove the Every 2 weeks preset"));
    assert_eq!(
        added.borrow().as_slice(),
        [(2, RecurrenceUnit::Week, "隔週".to_string())]
    );
    assert_eq!(removed.borrow().as_slice(), [(2, RecurrenceUnit::Week)]);

    settings.set_open(false);
    // Stands in for the ViewModel publishing the saved name.
    settings.set_recurrence_presets(ModelRc::new(VecModel::from(vec![
        RecurrencePresetSetting {
            interval: 2,
            unit: RecurrenceUnit::Week,
            name: SharedString::from("隔週"),
        },
    ])));
    settle();

    // The same preset applies the unit and the interval in the repeat editor.
    let state = window.global::<AppState>();
    state.set_recurrence(recurrence_state("t1"));
    state.set_recurrence_open(true);
    settle();

    assert!(
        activate(&window, "隔週"),
        "the repeat editor does not offer the saved presets by name: {:?}",
        accessible_labels(&window)
    );
    state.set_recurrence_open(false);
}

/// The font setting listed three hard-coded names; it now filters whatever the
/// platform reported.
fn the_font_picker_lists_what_the_platform_reported() {
    let window = window_with_content();
    let settings = window.global::<SettingsState>();
    settings.set_open(true);
    settings.set_font_options(ModelRc::new(VecModel::from(vec![
        SharedString::from("default"),
        SharedString::from("system"),
        SharedString::from("DejaVu Sans"),
    ])));
    settle();
    // The pane scrolls to the chosen category, and the accessibility tree only
    // carries what is inside the viewport, so the jump is what brings the font
    // controls into reach.
    {
        let weak = window.as_weak();
        window
            .global::<Actions>()
            .on_select_settings_category(move |category| {
                if let Some(window) = weak.upgrade() {
                    window
                        .global::<SettingsState>()
                        .set_selected_category(category);
                }
            });
    }
    assert!(activate(&window, "Appearance"));
    settle();

    let queries = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let queries = Rc::clone(&queries);
        window
            .global::<Actions>()
            .on_filter_fonts(move |query| queries.borrow_mut().push(query.to_string()));
    }

    set_value(&window, "Font", "Dejavu");
    assert_eq!(queries.borrow().as_slice(), ["Dejavu"]);
    settings.set_open(false);
}

/// Tabs through an open dialog and reports whether focus ever left it.
///
/// Down is the probe because every dialog ignores it while the task list moves
/// its selection with it, so a recorded move means the focus escaped. The loop
/// runs far longer than any dialog's control count, so a leak that only shows
/// up after a full cycle is caught too.
fn focus_escapes_while_tabbing(window: &AppWindow, moved: &Rc<RefCell<Vec<i32>>>) -> bool {
    moved.borrow_mut().clear();
    for _ in 0..40 {
        press_key(window, '\t');
        press_key(window, slint::platform::Key::DownArrow.into());
    }
    !moved.borrow().is_empty()
}

/// A modal must not hand keyboard focus to the panes behind it.
///
/// Slint's Tab traversal walks the whole window, so without the sentinels
/// around a dialog the focus leaves it after a few presses and lands in the
/// task list — where the arrow keys move a selection the user cannot see and
/// Space completes a task while the dialog is still on screen.
fn a_modal_keeps_keyboard_focus_inside_itself() {
    let window = window_with_content();
    let moved = Rc::new(RefCell::new(Vec::<i32>::new()));
    {
        let moved = Rc::clone(&moved);
        window
            .global::<Actions>()
            .on_move_task_selection(move |delta| moved.borrow_mut().push(delta));
    }
    // Key events are only delivered to an active window.
    window
        .window()
        .dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
    // The task list only reacts to Space when a row is selected, so give it
    // something to react to: the assertion below has to be able to fail.
    window
        .global::<AppState>()
        .set_selected_task_id("t1".into());

    // Positive control: with focus in the list, Down moves the selection.
    // Without it the assertion below would also pass if key events stopped
    // arriving at all.
    window.global::<AppState>().set_focus_list_request(1);
    settle();
    press_key(&window, slint::platform::Key::DownArrow.into());
    assert_eq!(
        moved.borrow().as_slice(),
        [1],
        "the task list no longer moves its selection with the arrow keys"
    );
    moved.borrow_mut().clear();

    let app_state = window.global::<AppState>();

    assert!(activate(&window, "New project"));
    settle();
    assert!(
        !focus_escapes_while_tabbing(&window, &moved),
        "keyboard focus escaped the project editor"
    );
    app_state.set_editor_open(false);
    settle();

    // The delete confirmation replaces the control the focus was on, which is
    // where a trap is easiest to lose.
    assert!(activate(&window, "Edit My Tasks"));
    settle();
    assert!(activate(&window, "Delete"));
    settle();
    assert!(
        !focus_escapes_while_tabbing(&window, &moved),
        "keyboard focus escaped the delete confirmation"
    );
    app_state.set_editor_open(false);
    settle();

    app_state.set_tag_manager_open(true);
    settle();
    assert!(
        !focus_escapes_while_tabbing(&window, &moved),
        "keyboard focus escaped the tag manager"
    );
    app_state.set_tag_manager_open(false);
    settle();

    app_state.set_recurrence(recurrence_state("t1"));
    app_state.set_recurrence_open(true);
    settle();
    assert!(
        !focus_escapes_while_tabbing(&window, &moved),
        "keyboard focus escaped the repeat editor"
    );
    app_state.set_recurrence_open(false);
    settle();

    window.global::<SettingsState>().set_open(true);
    settle();
    assert!(
        !focus_escapes_while_tabbing(&window, &moved),
        "keyboard focus escaped the settings dialog"
    );
    window.global::<SettingsState>().set_open(false);
    settle();
}

/// A pointer click has to reach the control it lands on.
///
/// Every other case here activates controls through the accessibility tree,
/// which addresses an element directly and so cannot see geometry at all: a
/// control of zero size, or one buried under another `TouchArea`, passes those
/// tests and is still dead to the mouse. These cases send real pointer events
/// at the element's own centre instead, so the result depends on hit testing.
fn a_pointer_click_reaches_the_control_under_it() {
    let window = window_with_content();
    resize(&window, 1200.0, 800.0);
    let seen = record_filters(&window);

    assert!(
        click(&window, "My Tasks"),
        "the project row is not in the element tree"
    );
    assert_eq!(
        seen.borrow().as_slice(),
        [(FilterKind::Project, "p1".to_string(), QueryEdit::Click)],
        "the project row does not respond to a click at its own centre"
    );
}

/// An open modal has to swallow the clicks aimed at what it covers.
///
/// The project editor is a small card in the middle of the window, so the
/// sidebar rows it covers are covered by its scrim alone — nothing else is
/// between them and the pointer. The shell keeps its `TouchArea`s while a
/// dialog is open, and Slint delivers a press to whatever is topmost, so a
/// scrim that lost its `TouchArea` would let the click through. It would still
/// look right and still trap the keyboard: only a pointer test notices.
fn an_open_dialog_absorbs_clicks_meant_for_the_shell() {
    let window = window_with_content();
    resize(&window, 1200.0, 800.0);
    let selected = record_filters(&window);

    // Positive control: the row reacts to a click, so the assertion after the
    // dialog opens can fail.
    assert!(
        click(&window, "My Tasks"),
        "the project row is not reachable"
    );
    assert_eq!(selected.borrow().len(), 1);
    selected.borrow_mut().clear();

    assert!(activate(&window, "New project"), "the editor does not open");
    settle();

    assert!(
        click(&window, "My Tasks"),
        "the project row left the element tree while the dialog was open"
    );
    assert!(
        selected.borrow().is_empty(),
        "a click passed through the dialog scrim and selected a project"
    );

    // The dialog's own controls must still be clickable, or the assertion above
    // would also hold for a dialog that swallows every click including its own.
    assert!(
        click(&window, "Cancel"),
        "the dialog's cancel button is not reachable"
    );
    assert!(
        !window.global::<AppState>().get_editor_open(),
        "the cancel button does not respond to a click"
    );
}

/// The compact sidebar is an overlay, so it has to cover the pane behind it.
///
/// It is drawn over the task list rather than beside it, and only its scrim
/// keeps a tap meant for the sidebar from reaching a task row underneath.
fn the_compact_sidebar_overlay_covers_the_task_list() {
    let window = window_with_content();
    resize(&window, 480.0, 800.0);
    let selected = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let selected = Rc::clone(&selected);
        window
            .global::<Actions>()
            .on_select_task(move |id| selected.borrow_mut().push(id.to_string()));
    }

    // Positive control: with the overlay closed the row is clickable, so the
    // assertion after it can fail.
    assert!(click(&window, "Buy milk"), "the task row is not reachable");
    assert_eq!(
        selected.borrow().as_slice(),
        ["t1"],
        "the compact task row does not respond to a tap"
    );
    selected.borrow_mut().clear();

    window.global::<AppState>().set_sidebar_open(true);
    settle();

    assert!(click(&window, "Buy milk"), "the task row left the tree");
    assert!(
        selected.borrow().is_empty(),
        "a tap passed through the sidebar overlay and selected a task"
    );

    window.global::<AppState>().set_sidebar_open(false);
    settle();
}

/// The loading veil has to swallow input, not merely dim the shell.
///
/// It goes up while a reload is in flight, when the models behind the rows are
/// about to be replaced; a click that gets through addresses a row that is on
/// its way out.
fn the_loading_veil_swallows_clicks() {
    let window = window_with_content();
    resize(&window, 1200.0, 800.0);
    let seen = record_filters(&window);

    window.global::<AppState>().set_loading(true);
    settle();

    assert!(
        click(&window, "My Tasks"),
        "the project row left the element tree while loading"
    );
    assert!(
        seen.borrow().is_empty(),
        "a click passed through the loading veil"
    );
}

/// Growing the task list must not grow what the UI builds.
///
/// The pane is a `ListView`, which instantiates only the rows inside its
/// viewport; a plain layout would build one row per task and make a large
/// project unusable. Counting instantiated rows is what tells the two apart.
fn a_long_task_list_only_instantiates_visible_rows() {
    let window = window_with_content();

    let instantiated = |count: usize| {
        let tasks: Vec<TaskItem> = (0..count)
            .map(|index| task_item(&format!("t{index}"), &format!("Task {index}")))
            .collect();
        window
            .global::<AppState>()
            .set_tasks(ModelRc::new(VecModel::from(tasks)));
        settle();
        i_slint_backend_testing::ElementQuery::from_root(&window)
            .match_descendants()
            .match_accessible_role(i_slint_backend_testing::AccessibleRole::ListItem)
            .find_all()
            .len()
    };

    let small = instantiated(500);
    let large = instantiated(5_000);

    assert!(small > 0, "no task row was instantiated at all");
    // Ten times the tasks must not mean ten times the rows: the count is
    // bounded by the viewport, not by the model.
    assert!(
        large <= small,
        "{small} rows for 500 tasks but {large} for 5000; the list is no longer virtualised"
    );
    assert!(
        small < 500,
        "every one of the 500 tasks was instantiated; the list is no longer virtualised"
    );
}

/// Slint's backend is process-global and its components are `!Send`, so every
/// case runs inside one test on one thread.
#[test]
fn the_shell_responds_to_user_actions() {
    selecting_a_project_reaches_its_handler();
    selecting_a_task_list_reaches_its_handler();
    a_due_filter_reaches_its_handler();
    modifier_clicks_combine_sidebar_items();
    sidebar_items_work_from_the_keyboard();
    a_task_row_can_be_selected_and_completed();
    a_task_row_shows_its_tags();
    tag_management_is_available_without_pinned_tags();
    tag_management_and_assignment_reach_their_handlers();
    the_tag_manager_opens_on_one_tag();
    the_sort_bar_reaches_its_handler();
    the_completed_checkbox_reaches_its_handler();
    the_calendar_reaches_its_handlers();
    the_narrow_week_lists_tasks_day_by_day();
    the_gantt_chart_reaches_its_handlers();
    the_habit_view_reaches_its_handlers();
    the_habit_switch_shows_only_for_a_repeating_task();
    the_drag_handle_reaches_its_handler();
    a_finger_scrolls_the_list_and_still_drags_tasks();
    a_finger_scrolls_the_calendar_and_moves_a_held_block();
    every_scroll_view_follows_touch_input();
    the_view_switch_reaches_its_handler();
    grid_cards_reach_their_handlers();
    a_long_grid_only_instantiates_visible_cards();
    board_cards_change_status_by_column();
    a_board_column_becomes_a_drop_target();
    the_narrow_board_shows_one_column_at_a_time();
    the_quick_add_details_show_only_while_adding();
    the_quick_add_destination_is_a_path_of_crumbs();
    the_quick_add_due_date_reaches_its_handlers();
    a_sidebar_list_becomes_a_drop_target();
    expanding_a_project_reaches_its_handler();
    a_search_suggestion_reaches_its_handler();
    search_suggestions_leave_focus_in_the_field();
    search_candidates_open_and_reach_their_handler();
    project_and_task_list_management_reaches_its_handlers();
    the_settings_dialog_reaches_its_handlers();
    the_account_menu_reaches_its_destinations();
    task_list_empty_states_offer_a_next_action();
    notification_permission_can_be_requested_from_settings();
    adding_a_subtask_reaches_its_handler();
    the_due_date_editor_is_reachable();
    reminder_controls_reach_their_handlers();
    reminder_settings_add_and_remove_choices();
    the_task_title_editor_reaches_its_handler();
    the_priority_editor_reaches_its_handler();
    the_status_editor_reaches_its_handler();
    the_expanded_sidebar_can_be_collapsed_and_reopened();
    the_medium_sidebar_stays_narrow_without_a_toggle();
    the_compact_sidebar_opens_and_closes_as_an_overlay();
    the_repeat_editor_reaches_its_handlers();
    the_repeat_editor_can_stop_a_schedule();
    the_theme_switches_between_light_and_dark();
    subtask_rows_reach_their_handlers();
    the_subtask_detail_pane_reaches_its_handlers();
    the_start_date_editor_reaches_its_handlers();
    the_language_switch_reaches_its_handler();
    the_account_settings_reach_their_handler();
    the_signing_keys_reach_their_handlers();
    the_folder_sync_controls_reach_their_handlers();
    the_sync_server_controls_reach_their_handlers();
    the_web_access_controls_reach_their_handlers();
    the_project_sharing_controls_reach_their_handlers();
    sharing_through_the_server_reaches_its_handlers();
    the_offline_notice_comes_and_goes_with_the_server();
    the_browser_offers_only_what_works_there();
    the_calendar_export_controls_reach_their_handlers();
    the_calendar_link_controls_reach_their_handlers();
    the_data_sync_settings_reach_their_handlers();
    recurrence_presets_reach_their_handlers();
    the_font_picker_lists_what_the_platform_reported();
    a_modal_keeps_keyboard_focus_inside_itself();
    a_pointer_click_reaches_the_control_under_it();
    an_open_dialog_absorbs_clicks_meant_for_the_shell();
    the_compact_sidebar_overlay_covers_the_task_list();
    the_loading_veil_swallows_clicks();
    a_long_task_list_only_instantiates_visible_rows();
    the_detail_pane_follows_the_selection_after_an_edit();
    delete_keys_in_the_task_list_reach_the_delete_handler();
    the_undo_toast_reaches_its_handlers();
    an_error_stays_readable_over_whatever_is_open();
    the_control_that_failed_keeps_the_keyboard();
    an_error_over_a_dialog_is_operable_at_every_width();
    an_error_can_be_handled_with_the_keyboard();
    a_busy_button_ignores_the_keyboard();
    the_app_lock_hides_everything_until_it_is_opened();
    the_app_lock_setting_asks_its_handler();
}

/// The colour tokens once ignored `Theme.mode`: nothing derived `Theme.dark`
/// from it, so every surface stayed light whatever the settings dialog said.
fn the_theme_switches_between_light_and_dark() {
    let window = window_with_content();
    let theme = window.global::<Theme>();

    // `AppWindow.init` samples the OS scheme; pin it so the assertions do not
    // depend on the appearance of the machine running the tests.
    theme.set_system_dark(false);

    theme.set_mode(ThemeMode::Light);
    assert!(!theme.get_dark());
    let light_background = theme.get_background();

    theme.set_mode(ThemeMode::Dark);
    assert!(theme.get_dark());
    assert_ne!(
        theme.get_background(),
        light_background,
        "the dark theme must repaint the surfaces"
    );

    theme.set_mode(ThemeMode::System);
    assert!(!theme.get_dark());
    theme.set_system_dark(true);
    assert!(theme.get_dark(), "system mode must follow the OS scheme");

    theme.set_font_color_choice("white".into());
    assert_eq!(
        theme.get_text(),
        Color::from_rgb_u8(0xff, 0xff, 0xff).into()
    );
    theme.set_background_color_choice("black".into());
    assert_eq!(
        theme.get_background(),
        Color::from_rgb_u8(0x00, 0x00, 0x00).into()
    );

    theme.set_mode(ThemeMode::Light);
    theme.set_font_color_choice("#000000".into());
    theme.set_background_color_choice("#FFFFFF".into());
    assert_eq!(
        theme.get_text(),
        Color::from_rgb_u8(0x21, 0x25, 0x29).into(),
        "legacy defaults must keep following the selected theme"
    );
    assert_eq!(
        theme.get_background(),
        Color::from_rgb_u8(0xff, 0xff, 0xff).into()
    );
}

/// Editing the detail pane once used to freeze it: the title and notes editors
/// two-way bound into `task`, so the first keystroke wrote the field back into
/// that property and dropped the `task: AppState.selected-task` binding. Every
/// later selection then left the pane showing the task that had been edited.
fn the_detail_pane_follows_the_selection_after_an_edit() {
    let window = window_with_content();
    let state = window.global::<AppState>();
    state.set_tasks(ModelRc::new(VecModel::from(vec![
        task_item("t1", "Buy milk"),
        task_item("t2", "Wash car"),
    ])));

    let select = |index: usize| {
        let task = state
            .get_tasks()
            .row_data(index)
            .expect("the test task should exist");
        state.set_selected_task_id(task.id.clone());
        state.set_selected_task(task);
        state.set_has_selected_task(true);
        settle();
    };
    let title = || {
        ElementHandle::find_by_accessible_label(&window, "Task title")
            .find(|element| element.accessible_value().is_some())
            .expect("the title field is not reachable")
            .accessible_value()
            .map(|value| value.to_string())
    };

    select(0);
    assert_eq!(title().as_deref(), Some("Buy milk"));

    // What the editor does to its own text is what used to break the binding.
    set_value(&window, "Task title", "Buy oat milk");

    select(1);
    assert_eq!(
        title().as_deref(),
        Some("Wash car"),
        "the detail pane still shows the previously edited task"
    );

    select(0);
    assert_eq!(
        title().as_deref(),
        Some("Buy milk"),
        "the detail pane must refill from the model, not from its own draft"
    );
}

/// Delete and Backspace delete the selected task, at any depth, while the list
/// has the focus.
fn delete_keys_in_the_task_list_reach_the_delete_handler() {
    let window = window_with_content();
    let deleted = Rc::new(RefCell::new(Vec::<String>::new()));
    {
        let deleted = Rc::clone(&deleted);
        window
            .global::<Actions>()
            .on_delete_task(move |id| deleted.borrow_mut().push(id.to_string()));
    }
    window
        .window()
        .dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
    let state = window.global::<AppState>();
    state.set_selected_task_id("t1".into());
    state.set_has_selected_task(true);
    state.set_focus_list_request(state.get_focus_list_request() + 1);
    settle();

    press_key(&window, slint::platform::Key::Delete.into());
    press_key(&window, slint::platform::Key::Backspace.into());
    assert_eq!(deleted.borrow().as_slice(), ["t1", "t1"]);
    deleted.borrow_mut().clear();

    // The subtask that is selected, not its parent.
    state.set_selected_task_id("s1".into());
    settle();
    press_key(&window, slint::platform::Key::Delete.into());
    assert_eq!(deleted.borrow().as_slice(), ["s1"]);
}

fn the_undo_toast_reaches_its_handlers() {
    let window = window_with_content();
    let undone = Rc::new(RefCell::new(0));
    let dismissed = Rc::new(RefCell::new(0));
    {
        let undone = Rc::clone(&undone);
        let dismissed = Rc::clone(&dismissed);
        let actions = window.global::<Actions>();
        actions.on_undo_delete_task(move || *undone.borrow_mut() += 1);
        actions.on_dismiss_undo_delete(move || *dismissed.borrow_mut() += 1);
    }

    assert!(
        !accessible_labels(&window)
            .iter()
            .any(|label| label == "Undo"),
        "the undo toast is showing without a deletion"
    );

    let state = window.global::<AppState>();
    state.set_undo_delete_title("Buy milk".into());
    state.set_undo_delete_visible(true);
    settle();

    assert!(
        accessible_labels(&window)
            .iter()
            .any(|label| label == "Deleted \"Buy milk\""),
        "the toast does not name the deleted task"
    );
    assert!(activate(&window, "Undo"));
    assert!(activate(&window, "Dismiss"));
    assert_eq!(*undone.borrow(), 1);
    assert_eq!(*dismissed.borrow(), 1);
}

/// An error raised while something covers the content shows above it, once, and
/// covers none of its controls.
fn an_error_stays_readable_over_whatever_is_open() {
    const MESSAGE: &str = "Something went wrong";
    const DISMISS: &str = "Dismiss the error";
    type Open = fn(&AppWindow, bool);
    let covers: [(&str, Open); 5] = [
        ("Close settings", |window, open| {
            window.global::<SettingsState>().set_open(open)
        }),
        ("Cancel", |window, open| {
            window.global::<AppState>().set_editor_open(open)
        }),
        ("Tags", |window, open| {
            window.global::<AppState>().set_tag_manager_open(open)
        }),
        ("Cancel", |window, open| {
            window.global::<AppState>().set_recurrence_open(open)
        }),
        ("New project", |window, open| {
            window.global::<AppState>().set_sidebar_open(open)
        }),
    ];

    for (width, covers) in [(1200.0, &covers[..4]), (400.0, &covers[..])] {
        for (index, (control, open)) in covers.iter().enumerate() {
            let place = format!("cover {index} at {width}");
            let window = window_with_content();
            resize(&window, width, 800.0);
            window
                .window()
                .dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
            let state = window.global::<AppState>();
            state.set_recurrence(recurrence_state("t1"));
            let weak = window.as_weak();
            window.global::<Actions>().on_dismiss_error(move || {
                let window = weak.unwrap();
                window.global::<AppState>().set_error_message("".into());
            });

            open(&window, true);
            state.set_error_message(MESSAGE.into());
            settle();
            let shown = ElementHandle::find_by_accessible_label(&window, DISMISS).count();
            assert_eq!(shown, 1, "{place}");
            let bottom = ElementHandle::find_by_accessible_label(&window, MESSAGE)
                .map(|element| element.absolute_position().y + element.size().height)
                .fold(0.0, f32::max);
            assert!(bottom > 0.0, "{place}");
            let topmost = ElementHandle::find_by_accessible_label(&window, control)
                .map(|element| element.absolute_position().y)
                .fold(f32::INFINITY, f32::min);
            assert!(topmost.is_finite(), "{control} is missing: {place}");
            // The sidebar of a wide window stays where it is, behind the dialog.
            if width < 600.0 {
                assert!(topmost >= bottom, "{control} is under the error: {place}");
            }

            // A real click: only hit testing tells whether it is on top.
            assert!(click(&window, DISMISS), "{place}");
            settle();
            assert_eq!(state.get_error_message(), "", "{place}");
            assert!(!activate(&window, DISMISS), "{place}");

            open(&window, false);
        }
    }

    // "Retry" shows only where it can help.
    let window = window_with_content();
    let retried = Rc::new(RefCell::new(0));
    let seen = Rc::clone(&retried);
    window
        .global::<Actions>()
        .on_retry_last_action(move || *seen.borrow_mut() += 1);
    let state = window.global::<AppState>();
    state.set_error_message(MESSAGE.into());
    settle();
    assert!(!activate(&window, "Retry"));
    state.set_error_retryable(true);
    settle();
    assert!(click(&window, "Retry"));
    assert_eq!(*retried.borrow(), 1);

    // Escape takes the error first and leaves the dialog open.
    let window = window_with_content();
    window
        .window()
        .dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
    let weak = window.as_weak();
    window.global::<Actions>().on_dismiss_error(move || {
        let window = weak.unwrap();
        window.global::<AppState>().set_error_message("".into());
    });
    let state = window.global::<AppState>();
    assert!(activate(&window, "New project"));
    state.set_error_message(MESSAGE.into());
    settle();
    press_key(&window, slint::platform::Key::Escape.into());
    assert_eq!(state.get_error_message(), "");
    assert!(state.get_editor_open());
    press_key(&window, slint::platform::Key::Escape.into());
    assert!(!state.get_editor_open());
}

/// The error pushes the settings down. Slint drops the focus of a control that
/// leaves the view, and with nothing focused no key reaches the window: Escape
/// would dismiss neither the error nor the dialog.
fn the_control_that_failed_keeps_the_keyboard() {
    let window = window_with_content();
    window
        .window()
        .dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
    let asked = Rc::new(RefCell::new(0));
    let closed = Rc::new(RefCell::new(0));
    let dismissed = Rc::new(RefCell::new(0));
    {
        let asked = Rc::clone(&asked);
        let closed = Rc::clone(&closed);
        let dismissed = Rc::clone(&dismissed);
        let actions = window.global::<Actions>();
        actions.on_dismiss_error(move || *dismissed.borrow_mut() += 1);
        actions.on_join_shared_project(move |_| *asked.borrow_mut() += 1);
        actions.on_close_settings(move || *closed.borrow_mut() += 1);
    }
    let capabilities = window.global::<Capabilities>();
    capabilities.set_folder_picker(true);
    capabilities.set_credential_store(true);
    let settings = window.global::<SettingsState>();
    settings.set_server_url("https://example.com/".into());
    settings.set_selected_category(SettingsCategory::DataSync);
    settings.set_open(true);
    settings.set_join_code("FLQS1-NONSENSE".into());
    settle();
    scroll_settings_to(&window, "Ask to join");
    assert!(click(&window, "Ask to join"));
    assert_eq!(*asked.borrow(), 1);

    let place = || {
        ElementHandle::find_by_accessible_label(&window, "Ask to join")
            .next()
            .expect("the button left the view")
            .absolute_position()
            .y
    };
    let before = place();
    let state = window.global::<AppState>();
    state.set_error_message("Something went wrong".into());
    settle();
    settle();
    assert_eq!(place(), before, "the control moved under the pointer");
    press_key(&window, slint::platform::Key::Escape.into());
    assert_eq!(*dismissed.borrow(), 1, "Escape reaches nobody");
    assert_eq!(*closed.borrow(), 0);

    state.set_error_message("".into());
    settle();
    settle();
    assert_eq!(place(), before);
    press_key(&window, slint::platform::Key::Escape.into());
    assert_eq!(*closed.borrow(), 1);
}

/// Pressing a button often disables it until the work is done. It still has the
/// focus then, and Slint hands keys to a disabled `FocusScope` all the same: a
/// second Space would send the request twice.
fn a_busy_button_ignores_the_keyboard() {
    let window = window_with_content();
    window
        .window()
        .dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
    let asked = Rc::new(RefCell::new(0));
    let seen = Rc::clone(&asked);
    window
        .global::<Actions>()
        .on_join_shared_project(move |_| *seen.borrow_mut() += 1);
    let capabilities = window.global::<Capabilities>();
    capabilities.set_folder_picker(true);
    capabilities.set_credential_store(true);
    let settings = window.global::<SettingsState>();
    settings.set_server_url("https://example.com/".into());
    settings.set_selected_category(SettingsCategory::DataSync);
    settings.set_open(true);
    settings.set_join_code("FLQS1-BAND".into());
    settle();
    scroll_settings_to(&window, "Ask to join");
    assert!(click(&window, "Ask to join"));
    press_key(&window, ' ');
    press_key(&window, '\n');
    assert_eq!(*asked.borrow(), 3, "the button is not on the keyboard");

    settings.set_sharing_busy(true);
    settle();
    press_key(&window, ' ');
    press_key(&window, '\n');
    assert_eq!(*asked.borrow(), 3, "a busy button was pressed");

    // It is still where the keyboard is once the work is done.
    settings.set_sharing_busy(false);
    settle();
    press_key(&window, ' ');
    assert_eq!(*asked.borrow(), 4);

    // Left while busy, it does not keep looking focused.
    settings.set_sharing_busy(true);
    settle();
    let rings = || ElementHandle::find_by_element_type_name(&window, "FocusRing").count();
    assert_eq!(rings(), 1);
    assert!(click(&window, "Invite code to join a project"));
    assert_eq!(rings(), 0, "the button still looks focused");
    settings.set_sharing_busy(false);
    settle();
    press_key(&window, ' ');
    assert_eq!(*asked.borrow(), 4, "the button kept the keyboard");
}

/// Opens or closes one dialog, with the content it needs.
type SetDialogOpen = fn(&AppWindow, bool);

/// Every dialog, with a control that leads out of it.
const DIALOGS: [(&str, SetDialogOpen, &str); 4] = [
    (
        "settings",
        |window, open| window.global::<SettingsState>().set_open(open),
        "Close settings",
    ),
    (
        "project editor",
        |window, open| {
            let state = window.global::<AppState>();
            state.set_editor(EditorState {
                kind: EditorKind::Project,
                name: "My Tasks".into(),
                ..Default::default()
            });
            state.set_editor_open(open);
        },
        "Cancel",
    ),
    (
        "tag manager",
        |window, open| window.global::<AppState>().set_tag_manager_open(open),
        "Close",
    ),
    (
        "repeat editor",
        |window, open| {
            let state = window.global::<AppState>();
            state.set_recurrence(recurrence_state("t1"));
            state.set_recurrence_open(open);
        },
        "Cancel",
    ),
];

/// What the error strip and the task list reported.
#[derive(Default)]
struct ErrorCalls {
    retried: RefCell<u32>,
    dismissed: RefCell<u32>,
    moved: Rc<RefCell<Vec<i32>>>,
}

/// An active window with a selected task, whose error goes away when it is
/// dismissed or retried.
fn window_for_errors(width: f32, height: f32) -> (AppWindow, Rc<ErrorCalls>) {
    let window = window_with_content();
    resize(&window, width, height);
    window
        .window()
        .dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
    window
        .global::<AppState>()
        .set_selected_task_id("t1".into());
    let calls = Rc::new(ErrorCalls::default());
    let actions = window.global::<Actions>();
    let (weak, seen) = (window.as_weak(), Rc::clone(&calls));
    actions.on_dismiss_error(move || {
        *seen.dismissed.borrow_mut() += 1;
        let window = weak.unwrap();
        window.global::<AppState>().set_error_message("".into());
    });
    let (weak, seen) = (window.as_weak(), Rc::clone(&calls));
    actions.on_retry_last_action(move || {
        *seen.retried.borrow_mut() += 1;
        let window = weak.unwrap();
        window.global::<AppState>().set_error_message("".into());
    });
    let seen = Rc::clone(&calls);
    actions.on_move_task_selection(move |delta| seen.moved.borrow_mut().push(delta));
    (window, calls)
}

fn raise_retryable_error(window: &AppWindow) {
    let state = window.global::<AppState>();
    state.set_error_retryable(true);
    state.set_error_message("Something went wrong".into());
    settle();
    settle();
}

fn error_banner_count(window: &AppWindow) -> usize {
    ElementHandle::find_by_element_type_name(window, "ErrorBanner").count()
}

/// The strip and the way out of the dialog both fit the window, from the
/// smallest one to both sides of every breakpoint.
fn an_error_over_a_dialog_is_operable_at_every_width() {
    for (width, height) in [
        (320.0, 480.0),
        (599.0, 800.0),
        (600.0, 800.0),
        (1023.0, 800.0),
        (1024.0, 800.0),
    ] {
        for (name, set_open, way_out) in DIALOGS {
            let place = format!("{name} at {width}");
            let (window, calls) = window_for_errors(width, height);
            set_open(&window, true);
            settle();
            assert_eq!(error_banner_count(&window), 0, "{place}");

            raise_retryable_error(&window);
            assert_eq!(error_banner_count(&window), 1, "{place}");
            let banner = ElementHandle::find_by_element_type_name(&window, "ErrorBanner")
                .next()
                .unwrap();
            let (origin, size) = (banner.absolute_position(), banner.size());
            assert!(
                origin.x >= 0.0
                    && origin.y >= 0.0
                    && origin.x + size.width <= width
                    && size.height > 0.0,
                "the error does not fit: {place}, {origin:?} {size:?}"
            );
            let exit = ElementHandle::find_by_accessible_label(&window, way_out)
                .next()
                .unwrap_or_else(|| panic!("{way_out:?} is missing: {place}"));
            let (exit_origin, exit_size) = (exit.absolute_position(), exit.size());
            assert!(
                exit_origin.y >= origin.y + size.height
                    && exit_origin.y + exit_size.height <= height,
                "{way_out:?} is covered or pushed out: {place}, {exit_origin:?}"
            );

            assert!(click(&window, "Retry"), "{place}");
            assert_eq!(*calls.retried.borrow(), 1, "Retry is covered: {place}");

            // An error still there when the dialog closes moves to the content.
            raise_retryable_error(&window);
            set_open(&window, false);
            settle();
            assert_eq!(error_banner_count(&window), 1, "{place}");
            assert!(click(&window, "Dismiss the error"), "{place}");
            assert_eq!(*calls.dismissed.borrow(), 1, "{place}");
        }
    }
}

/// Tabs until `done`, probing with Down on the way: every dialog ignores it,
/// and the task list behind them does not.
fn tab_until(window: &AppWindow, key: char, done: impl Fn() -> bool) -> bool {
    for _ in 0..80 {
        press_key(window, key);
        press_key(window, slint::platform::Key::DownArrow.into());
        press_key(window, ' ');
        if done() {
            return true;
        }
    }
    false
}

/// Escape only dismisses the error, so "Retry" has to be within reach of Tab,
/// and using it must not leave the window without a focused control.
fn an_error_can_be_handled_with_the_keyboard() {
    // Shift+Tab reaches the end of the strip from the start of the dialog, and
    // Tab its start from the end of the dialog.
    let back = char::from(slint::platform::Key::Backtab);
    for (name, set_open, _) in DIALOGS {
        let (window, calls) = window_for_errors(1200.0, 800.0);
        set_open(&window, true);
        // Dialogs take the focus by a timer.
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(1));
        raise_retryable_error(&window);
        assert!(
            !focus_escapes_while_tabbing(&window, &calls.moved),
            "the focus left the {name} while the error was shown"
        );
        window.global::<AppState>().set_error_message("".into());
        settle();
        assert!(
            !focus_escapes_while_tabbing(&window, &calls.moved),
            "the focus left the {name} after the error went"
        );
    }

    // The tag manager writes while it stays open, so there is something to retry.
    for (key, retried, dismissed) in [('\t', 1, 0), (back, 0, 1)] {
        let (window, calls) = window_for_errors(1200.0, 800.0);
        window.global::<AppState>().set_tag_manager_open(true);
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(1));
        raise_retryable_error(&window);
        assert!(
            tab_until(&window, key, || error_banner_count(&window) == 0),
            "the strip is out of reach of {key:?}"
        );
        assert_eq!(
            (*calls.retried.borrow(), *calls.dismissed.borrow()),
            (retried, dismissed)
        );
        assert!(calls.moved.borrow().is_empty());
        // The button went with the error; Escape still reaches the dialog.
        settle();
        press_key(&window, slint::platform::Key::Escape.into());
        assert!(!window.global::<AppState>().get_tag_manager_open());
    }

    // Escape on the strip's own button, with the settings over another dialog:
    // the focus returns to the settings, not to what they cover.
    let (window, calls) = window_for_errors(1200.0, 800.0);
    let weak = window.as_weak();
    window.global::<Actions>().on_close_settings(move || {
        let window = weak.unwrap();
        window.global::<SettingsState>().set_open(false);
    });
    window.global::<AppState>().set_tag_manager_open(true);
    settle();
    window.global::<SettingsState>().set_open(true);
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(1));
    raise_retryable_error(&window);
    // From the settings' first control over their start to "Dismiss the error".
    press_key(&window, back);
    press_key(&window, back);
    press_key(&window, slint::platform::Key::Escape.into());
    settle();
    assert_eq!(*calls.dismissed.borrow(), 1);
    assert!(window.global::<SettingsState>().get_open());
    press_key(&window, '\t');
    press_key(&window, ' ');
    assert!(
        !window.global::<SettingsState>().get_open(),
        "the focus is not at the start of the settings"
    );

    // The focused button can also go without being used.
    for only_retry in [true, false] {
        let (window, calls) = window_for_errors(1200.0, 800.0);
        let state = window.global::<AppState>();
        state.set_tag_manager_open(true);
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(1));
        raise_retryable_error(&window);
        // Over the start of the dialog and "Dismiss the error" to "Retry".
        for _ in 0..3 {
            press_key(&window, back);
        }
        if only_retry {
            state.set_error_retryable(false);
            settle();
            // On to "Dismiss the error".
            press_key(&window, ' ');
            assert_eq!(*calls.dismissed.borrow(), 1);
        } else {
            state.set_error_message("".into());
        }
        settle();
        assert!(state.get_tag_manager_open());
        press_key(&window, slint::platform::Key::Escape.into());
        assert!(
            !state.get_tag_manager_open(),
            "no key reaches the dialog, only_retry: {only_retry}"
        );
    }

    // Without a dialog the strip is an ordinary stop, and the shortcuts work
    // after it is gone.
    let (window, calls) = window_for_errors(1200.0, 800.0);
    raise_retryable_error(&window);
    let on_strip = || error_banner_count(&window) == 0;
    assert!(tab_until(&window, '\t', on_strip));
    assert_eq!(*calls.retried.borrow(), 1);
    let before = window.global::<AppState>().get_focus_search_request();
    press_key(&window, slint::platform::Key::F6.into());
    press_key(&window, slint::platform::Key::F6.into());
    assert!(window.global::<AppState>().get_focus_search_request() > before);
}

/// Out of reach of the server, the page says so and offers to try at once.
fn the_offline_notice_comes_and_goes_with_the_server() {
    let window = window_with_content();
    let calls = Rc::new(RefCell::new(0));
    let seen = Rc::clone(&calls);
    let actions = window.global::<Actions>();
    actions.on_sync_folder_now(move || *seen.borrow_mut() += 1);
    settle();
    assert!(!activate(&window, "Connect now"));

    flequit_ui::show_connection(&window, false, true);
    settle();
    assert!(activate(&window, "Connect now"));
    assert_eq!(*calls.borrow(), 1);

    flequit_ui::show_connection(&window, true, false);
    settle();
    assert!(!activate(&window, "Connect now"));
}

/// In the browser everything is on the server: people can be approved, but
/// others joined, but nothing that needs this device's keys is offered.
fn the_browser_offers_only_what_works_there() {
    let window = window_with_content();
    let calls = Rc::new(RefCell::new(Vec::<String>::new()));
    let seen = Rc::clone(&calls);
    let actions = window.global::<Actions>();
    actions.on_approve_server_member(move |project, user, _, _| {
        seen.borrow_mut().push(format!("{project} {user}"))
    });
    let seen = Rc::clone(&calls);
    actions.on_leave_project(move |project| seen.borrow_mut().push(format!("leave {project}")));
    let seen = Rc::clone(&calls);
    actions.on_join_shared_project(move |code| seen.borrow_mut().push(format!("join {code}")));
    let seen = Rc::clone(&calls);
    actions.on_copy_invite_code(move |code| seen.borrow_mut().push(format!("copy {code}")));
    let capabilities = window.global::<Capabilities>();
    capabilities.set_folder_picker(false);
    capabilities.set_credential_store(false);
    capabilities.set_browser_login(false);
    capabilities.set_server_storage(true);
    capabilities.set_copy_button(true);
    let settings = window.global::<SettingsState>();
    settings.set_server_url("https://example.com/".into());
    settings.set_shared_projects(ModelRc::new(VecModel::from(vec![
        SharedProjectItem {
            project_id: "p1".into(),
            name: "Work".into(),
            on_server: true,
            is_owner: true,
            received: true,
            server_invite_code: "FLQS1-WORK".into(),
            members: ModelRc::new(VecModel::from(vec![
                MemberItem {
                    user_id: "u1".into(),
                    display_name: "Ann".into(),
                    role: "owner".into(),
                    is_me: true,
                },
                MemberItem {
                    user_id: "u4".into(),
                    display_name: "Dan".into(),
                    role: "editor".into(),
                    is_me: false,
                },
            ])),
            requests: ModelRc::new(VecModel::from(vec![MemberRequestItem {
                user_id: "u3".into(),
                display_name: "Carol".into(),
                fingerprint: "abcd 1234".into(),
                on_server: true,
            }])),
            ..Default::default()
        },
        SharedProjectItem {
            project_id: "p2".into(),
            name: "Band".into(),
            on_server: true,
            received: true,
            ..Default::default()
        },
    ])));
    settings.set_selected_category(SettingsCategory::DataSync);
    settings.set_open(true);
    settle();

    scroll_settings_to(&window, "Approve Carol");
    assert!(activate(&window, "Approve Carol"));
    for hidden in [
        "Make Dan the owner",
        "Log in to a server",
        "Choose a sync folder",
    ] {
        assert!(!activate(&window, hidden), "{hidden}");
    }
    scroll_settings_to(&window, "Invite people to Work");
    assert!(activate(&window, "Invite people to Work"));
    settle();
    // Whether it fits on the screen without scrolling depends on the fonts.
    scroll_settings_to(&window, "Server invite code for Work");
    let code = ElementHandle::find_by_accessible_label(&window, "Server invite code for Work")
        .next()
        .expect("the code to send");
    assert_eq!(code.accessible_value().as_deref(), Some("FLQS1-WORK"));
    scroll_settings_to(&window, "Copy the code");
    assert!(activate(&window, "Copy the code"));
    settings.set_copied_code("FLQS1-WORK".into());
    scroll_settings_to(&window, "Copied");

    scroll_settings_to(&window, "Leave Band");
    assert!(activate(&window, "Leave Band"));
    settle();
    assert_eq!(calls.borrow().len(), 2, "it asks once more");
    let warned =
        "The project is no longer shown here. To come back, the owner has to approve you again.";
    scroll_settings_to(&window, warned);
    scroll_settings_to(&window, "Leave now");
    assert!(activate(&window, "Leave now"));

    settings.set_join_code("FLQS1-BAND".into());
    settle();
    scroll_settings_to(&window, "Ask to join");
    assert!(activate(&window, "Ask to join"));
    assert_eq!(
        *calls.borrow(),
        ["p1 u3", "copy FLQS1-WORK", "leave p2", "join FLQS1-BAND"]
    );
}

fn the_app_lock_hides_everything_until_it_is_opened() {
    let window = window_with_content();
    let asked = Rc::new(RefCell::new(0));
    let seen = Rc::clone(&asked);
    let actions = window.global::<Actions>();
    actions.on_unlock(move || *seen.borrow_mut() += 1);
    let settings_opened = Rc::new(RefCell::new(0));
    let seen = Rc::clone(&settings_opened);
    actions.on_open_settings(move || *seen.borrow_mut() += 1);
    let state = window.global::<AppState>();
    settle();
    assert!(accessible_labels(&window).contains(&"Open account menu".to_string()));

    // A popup is open while the app locks.
    assert!(activate(&window, "Open account menu"));
    settle();
    state.set_locked(true);
    settle();
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(300));
    assert_eq!(*asked.borrow(), 1, "the dialog opens by itself, once");
    let labels = accessible_labels(&window);
    assert!(
        labels
            .iter()
            .all(|label| { ["Flequit", "Flequit is locked", "Unlock"].contains(&label.as_str()) }),
        "{labels:?}"
    );

    // Neither the shortcuts nor Tab reach what is hidden.
    let control = SharedString::from(slint::platform::Key::Control);
    let press = |text: SharedString| {
        window
            .window()
            .dispatch_event(slint::platform::WindowEvent::KeyPressed { text });
    };
    press(control.clone());
    press_key(&window, ',');
    window
        .window()
        .dispatch_event(slint::platform::WindowEvent::KeyReleased { text: control });
    assert_eq!(*settings_opened.borrow(), 0);
    for _ in 0..5 {
        press_key(&window, slint::platform::Key::Tab.into());
        press_key(&window, ' ');
    }
    assert_eq!(*asked.borrow(), 6, "Tab stays on the button");
    assert_eq!(*settings_opened.borrow(), 0);

    state.set_unlocking(true);
    settle();
    assert!(activate(&window, "Unlock"));
    assert_eq!(*asked.borrow(), 6, "the dialog is open already");
    state.set_unlocking(false);
    state.set_unlock_failed(true);
    settle();
    assert!(
        accessible_labels(&window)
            .contains(&"Your device could not ask who you are. Try again.".to_string())
    );

    state.set_locked(false);
    settle();
    assert!(accessible_labels(&window).contains(&"Open account menu".to_string()));
}

fn the_app_lock_setting_asks_its_handler() {
    let window = window_with_content();
    let changes = Rc::new(RefCell::new(Vec::new()));
    let seen = Rc::clone(&changes);
    window
        .global::<Actions>()
        .on_update_app_lock(move |is_on| seen.borrow_mut().push(is_on));
    let settings = window.global::<SettingsState>();
    settings.set_selected_category(SettingsCategory::Account);
    settings.set_open(true);
    settle();
    assert!(!activate(&window, "Turn on app lock"));

    window.global::<Capabilities>().set_os_authentication(true);
    settle();
    scroll_settings_to(&window, "Turn on app lock");
    assert!(activate(&window, "Turn on app lock"));
    // It stays off until the ViewModel says otherwise.
    assert!(activate(&window, "Turn on app lock"));
    settings.set_app_lock(true);
    settle();
    scroll_settings_to(&window, "Turn off app lock");
    assert!(activate(&window, "Turn off app lock"));
    assert_eq!(*changes.borrow(), [true, true, false]);
}
