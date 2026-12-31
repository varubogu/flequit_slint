//! The query language of the search box and of stored queries.
//!
//! The specification is `docs/ja/develop/design/ui/page/main/search.md`. In
//! short: `@` names a due date, a state, a project, a list or a user; `#` names
//! a tag; anything else is free text; conditions combine with AND (space), OR
//! (`|`), NOT (`-`) and parentheses. The box shows short names while the
//! internal query keeps what each confirmed `@` token points at.
//!
//! What belongs to the box itself, such as its suggestions, is in `flequit-ui`.

pub mod document;
pub mod due;
pub mod eval;
pub mod lexer;
pub mod normalize;
pub mod parser;
pub mod resolve;
pub mod stored;
pub mod vocabulary;

pub use stored::{settle, stored_text};
