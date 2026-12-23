//! Lists of short, dated facts that a model reads whole and edits a few items
//! at a time.
//!
//! [`format`], [`edit`] and [`markdown`] work on strings; only [`file`] touches
//! the file system. The crate is told the date by its caller, and never reads
//! the clock or the environment.

pub mod edit;
pub mod file;
pub mod format;
pub mod markdown;

pub use edit::{Change, ChangeKind, EDIT_SYNTAX, summarize};
pub use format::{Facts, Item, LineError, format_date};
