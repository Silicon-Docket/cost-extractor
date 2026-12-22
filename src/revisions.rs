//! The append-only history behind every human correction.
//!
//! Every change is appended, never overwritten, so correcting an amount twice
//! keeps both corrections and both timestamps, not just the latest.

use chrono::{DateTime, Utc};

/// One recorded change to a value, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision<T> {
    pub value: T,
    /// UTC, timezone-aware — unambiguous across machines/timezones.
    pub at: DateTime<Utc>,
    pub note: Option<String>,
}

/// Appends a new revision. `now` is injectable so callers (tests, and
/// anything that wants a consistent timestamp across a batch) don't depend
/// on the system clock at call time.
pub fn record_revision<T>(
    revisions: &mut Vec<Revision<T>>,
    value: T,
    note: Option<&str>,
    now: Option<DateTime<Utc>>,
) {
    revisions.push(Revision {
        value,
        at: now.unwrap_or_else(Utc::now),
        note: note.map(str::to_owned),
    });
}

/// The most recent revision's value, or `original` if nothing has been
/// recorded yet. `original` is never itself a Revision — it's the machine
/// reading that revisions supersede.
pub fn latest_value<T>(revisions: &[Revision<T>], original: T) -> T
where
    T: Clone,
{
    revisions
        .last()
        .map(|r| r.value.clone())
        .unwrap_or(original)
}

/// The one rendering of a revision's timestamp, shared by the GUI caption
/// and the exported Revisions sheet so they can never drift.
pub fn format_revision_timestamp(at: &DateTime<Utc>) -> String {
    at.format("%Y-%m-%d %H:%M UTC").to_string()
}
