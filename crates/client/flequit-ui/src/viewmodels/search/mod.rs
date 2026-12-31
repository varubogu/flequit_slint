//! The search box: its suggestions, and how the query drives the task list.
//!
//! The specification is `docs/ja/develop/design/ui/page/main/search.md`. In
//! short: `@` names a due date, a state, a project, a list or a user; `#` names
//! a tag; anything else is free text; conditions combine with AND (space), OR
//! (`|`), NOT (`-`) and parentheses. The box shows short names while the
//! internal query keeps what each confirmed `@` token points at.
//!
//! The language itself is in [`flequit_query::search`], which the sync server
//! shares. Everything here is pure so the rules can be tested without a window.

mod session;
mod sidebar;
mod suggestion;

use flequit_query::search::{document, eval, lexer, normalize, parser, resolve, vocabulary};

pub use flequit_query::search::{due, settle, stored_text};

pub use document::Segment;
pub use due::{DueKeyword, DueName, DueSpec};
pub use eval::{EvalContext, Prepared, SearchUnit, UnitText};
pub use normalize::fold;
pub use resolve::{ListEntry, NameIndex, ProjectEntry, Reference, UserEntry};
pub use session::{SearchSession, SearchView};
pub use sidebar::{Highlight, ItemKey, QueryEdit, tag_key};
pub use suggestion::{Suggestion, SuggestionKind};
pub use vocabulary::{Lang, StatusKey, UnitStatus};

use super::settings::supported;

/// The vocabulary language for a UI locale tag, English when unknown.
pub fn lang_of(locale: &str) -> Lang {
    match supported(locale) {
        Some("ja") => Lang::Ja,
        _ => Lang::En,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viewmodels::settings::{CustomDueFilter, CustomDueUnit};

    pub fn index() -> NameIndex {
        NameIndex::new(
            vec![
                project("p-work", "仕事"),
                project("p-work2", "仕事"),
                project("p-home", "Home"),
                project("p-today", "今日"),
                project("p-yamada", "山田"),
                project("p-ver", "v1.2"),
            ],
            vec![
                list("l-inbox", "p-home", "Inbox"),
                list("l-week", "p-work", "今週やる"),
                list("l-inbox2", "p-work", "Inbox"),
                list("l-bug", "p-ver", "バグ"),
            ],
            vec![UserEntry {
                id: "u-yamada".into(),
                display_name: "山田".into(),
                handle: "yamada".into(),
            }],
        )
    }

    fn project(id: &str, name: &str) -> ProjectEntry {
        ProjectEntry {
            id: id.into(),
            name: name.into(),
            color: String::new(),
            list_count: 0,
            archived: false,
        }
    }

    fn list(id: &str, project_id: &str, name: &str) -> ListEntry {
        ListEntry {
            id: id.into(),
            project_id: project_id.into(),
            name: name.into(),
        }
    }

    #[test]
    fn a_custom_filter_button_maps_to_a_keyword() {
        // The sidebar counts a custom filter by parsing the query it writes into
        // the search box, so the two spellings must not drift apart.
        for (filter, expected) in [
            (
                CustomDueFilter::new(10, CustomDueUnit::Minute),
                DueKeyword::WithinMinutes { minutes: 10 },
            ),
            (
                CustomDueFilter::new(1, CustomDueUnit::Hour),
                DueKeyword::WithinMinutes { minutes: 60 },
            ),
            (
                CustomDueFilter::new(5, CustomDueUnit::Day),
                DueKeyword::Within { days: 5 },
            ),
        ] {
            let query = filter.query();
            assert_eq!(
                DueKeyword::parse(query.trim_start_matches('@')),
                Some(expected),
                "the custom filter `{query}` has no matching keyword"
            );
        }
    }

    #[test]
    fn the_ui_locale_picks_the_vocabulary() {
        assert_eq!(lang_of("ja"), Lang::Ja);
        assert_eq!(lang_of("en"), Lang::En);
        assert_eq!(lang_of("de"), Lang::En);
    }
}
