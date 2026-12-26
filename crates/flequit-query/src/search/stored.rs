//! Queries kept apart from the search box, in their internal form.

use super::document::{QueryDocument, Segment};
use super::eval::Prepared;
use super::parser::parse;
use super::resolve::NameIndex;
use super::vocabulary::Lang;

impl Prepared {
    /// Reads a stored query. `None` when a condition cannot be read, e.g. it
    /// names a deleted project. The search box ignores such a condition, which
    /// here would hand out tasks the user never chose.
    pub fn from_stored(canonical: &str, index: &NameIndex) -> Option<Self> {
        let document = QueryDocument::from_canonical(canonical, index, Lang::En);
        let is_broken = document
            .segments()
            .iter()
            .any(|segment| matches!(segment, Segment::Broken(_)));
        let parsed = parse(&document);
        let prepared = Self::new(&parsed, index, None);
        let is_readable = !is_broken && parsed.issues.is_empty() && prepared.unresolved.is_empty();
        is_readable.then_some(prepared)
    }
}

/// The internal form of a query to keep. A name still being typed is settled
/// first, so renaming what it names does not break the copy.
pub fn settle(canonical: &str, index: &NameIndex) -> String {
    QueryDocument::from_canonical(canonical, index, Lang::En).canonical()
}

/// A stored query as the search box would show it.
pub fn stored_text(canonical: &str, index: &NameIndex, lang: Lang) -> String {
    QueryDocument::from_canonical(canonical, index, lang).text()
}
