//! Browser build of the Flequit UI.
//!
//! **Stage 1: the UI only.** This crate renders the real `.slint` shell against
//! sample data. It is a layout and interaction preview — a way to look at the
//! app on a phone-sized viewport without a device, and to check the responsive
//! breakpoints — not a usable task manager.
//!
//! # Why it does not use `flequit-ui`
//!
//! `flequit-ui` depends on `flequit-core` and `flequit-infrastructure`, and so
//! on `sea-orm`/`sqlx`, none of which build for `wasm32-unknown-unknown`.
//! Nothing below the UI runs in a browser today:
//!
//! | Layer | Blocker |
//! |---|---|
//! | Storage | `sea-orm` + `sqlx-sqlite` have no wasm backend |
//! | Runtime | the multi-threaded Tokio runtime needs threads the browser does not give a wasm module by default |
//! | Platform | `directories`, `rfd`, `notify-rust`, `opener`, `trash`, `dark-light` are all desktop-only |
//!
//! None of that is going to be fixed by porting the storage layer to the
//! browser. The plan is that a browser build never stores anything locally: it
//! talks to a Flequit backend server, which is also what the desktop and mobile
//! builds will offer as an alternative to local storage. So there is no
//! IndexedDB or OPFS repository to write — what this crate is missing is an API
//! client, and the server it would talk to is not designed yet.
//!
//! # Running it
//!
//! See `web/README.md`.

slint::include_modules!();

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

/// Entry point, called by `web/start.js`.
///
/// `language` is a bundled translation or anything else for English. `font` adds
/// the characters Slint's built-in font lacks: a browser build cannot use the
/// fonts of the device.
///
/// Gated on the `wasm` feature, not on `target_arch`: `cfg(target_arch = ...)`
/// is reserved for `flequit-platform`. Without the feature everything here
/// builds and runs on the desktop too, which is how the demo is checked without
/// a wasm toolchain.
#[cfg(feature = "wasm")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn start(language: &str, font: Vec<u8>) {
    // Turns a Rust panic into a readable JS stack trace instead of the
    // "unreachable executed" the browser would otherwise show.
    console_error_panic_hook::set_once();
    run(language, font);
}

/// Opens the window and runs the event loop. In a browser this does not return:
/// winit hands control back by throwing.
pub fn run(language: &str, font: Vec<u8>) {
    let window = match AppWindow::new() {
        Ok(window) => window,
        Err(error) => {
            // No logging subscriber in this build; the console hook above is
            // the only sink, and it only sees panics.
            eprintln!("flequit-web: could not create the window: {error}");
            return;
        }
    };
    add_font(font);
    track_touch_input(&window);
    // The strings in the sources are English, so an unknown language is too.
    let _ = slint::select_bundled_translation(language);

    populate(&window);

    if let Err(error) = window.run() {
        eprintln!("flequit-web: the event loop failed: {error}");
    }
}

/// Lets fingers scroll by dragging, as `flequit-app` does.
fn track_touch_input(window: &AppWindow) {
    use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};

    let window_weak = window.as_weak();
    window.window().on_winit_window_event(move |_, event| {
        let touch = match event {
            WindowEvent::Touch(_) => true,
            WindowEvent::MouseInput { .. } => false,
            _ => return EventResult::Propagate,
        };
        if let Some(window) = window_weak.upgrade() {
            window.global::<Layout>().set_touch_input(touch);
        }
        EventResult::Propagate
    });
}

/// Uses `font` for Japanese, after the built-in one.
#[cfg(feature = "wasm")]
fn add_font(font: Vec<u8>) {
    use slint::fontique_010::{fontique, shared_collection};

    let mut collection = shared_collection();
    let fonts = collection.register_fonts(fontique::Blob::new(std::sync::Arc::new(font)), None);
    for script in ["Hira", "Kana", "Hani", "Zyyy"] {
        collection.append_fallbacks(
            fontique::FallbackKey::new(fontique::Script::from_str_unchecked(script), None),
            fonts.iter().map(|(family, _)| *family),
        );
    }
}

#[cfg(not(feature = "wasm"))]
fn add_font(_font: Vec<u8>) {}

/// Fills the shell's globals with enough sample data to exercise the layout.
///
/// Deliberately small: the point is to see the sidebar, the list and the detail
/// pane at each breakpoint, not to mirror a real database.
fn populate(window: &AppWindow) {
    let state = window.global::<AppState>();

    let lists = vec![
        TaskListItem {
            id: "list-inbox".into(),
            project_id: "project-demo".into(),
            name: "Inbox".into(),
            task_count: 2,
            ..Default::default()
        },
        TaskListItem {
            id: "list-later".into(),
            project_id: "project-demo".into(),
            name: "Later".into(),
            task_count: 1,
            ..Default::default()
        },
    ];

    let projects = vec![ProjectItem {
        id: "project-demo".into(),
        name: "Demo".into(),
        short_label: "De".into(),
        task_lists: ModelRc::new(VecModel::from(lists)),
        expanded: true,
        ..Default::default()
    }];

    let tasks = vec![
        sample_task("task-1", "list-inbox", "Try the responsive layout", false),
        sample_task("task-2", "list-inbox", "Resize the window to 600px", false),
        sample_task("task-3", "list-later", "Read plans/plan.md", true),
    ];

    let selected = tasks[0].clone();
    state.set_projects(ModelRc::new(VecModel::from(projects)));
    state.set_tasks(ModelRc::new(VecModel::from(tasks)));
    state.set_selected_project_id(SharedString::from("project-demo"));
    state.set_add_target(SharedString::from("list-inbox"));
    state.set_add_target_project_name(SharedString::from("Demo"));
    state.set_add_target_list_name(SharedString::from("Inbox"));
    state.set_selected_task_id(selected.id.clone());
    state.set_selected_task(selected);
    state.set_has_selected_task(true);

    // Enough to try text input: a title that arrives twice, or before the input
    // method is done, shows up in the list.
    let window_weak = window.as_weak();
    window
        .global::<Actions>()
        .on_add_task(move |target, title| {
            let Some(window) = window_weak.upgrade() else {
                return;
            };
            let state = window.global::<AppState>();
            let mut tasks: Vec<TaskItem> = state.get_tasks().iter().collect();
            let id = format!("task-{}", tasks.len() + 1);
            tasks.push(sample_task(&id, &target, &title, false));
            state.set_tasks(ModelRc::new(VecModel::from(tasks)));
        });
}

fn sample_task(id: &str, list_id: &str, title: &str, completed: bool) -> TaskItem {
    TaskItem {
        id: id.into(),
        project_id: "project-demo".into(),
        list_id: list_id.into(),
        title: title.into(),
        completed,
        status: if completed {
            TaskStatus::Completed
        } else {
            TaskStatus::NotStarted
        },
        priority: TaskPriority::Medium,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_demo_publishes_a_selectable_task() {
        // Runs headless so the assertion does not need a display.
        i_slint_backend_testing::init_no_event_loop();

        let window = AppWindow::new().expect("window");
        populate(&window);

        let state = window.global::<AppState>();
        assert_eq!(state.get_projects().row_count(), 1);
        assert_eq!(state.get_tasks().row_count(), 3);
        assert!(state.get_has_selected_task());

        window
            .global::<Actions>()
            .invoke_add_task("list-inbox".into(), "日本語".into());
        assert_eq!(state.get_tasks().row_data(3).unwrap().title, "日本語");
        assert_eq!(state.get_selected_task().title, "Try the responsive layout");
    }
}
