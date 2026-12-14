//! Marklore's library index for full-text search, ported from Electron's
//! `native/index` crate (the notes' text read in parallel, ranked and cut
//! into snippets) without its Node binding. Every result is the one
//! desktop/note-search.mjs gives, so the gate's search lists what
//! Electron's lists: `query::search_notes` is native-index.mjs `search`.
//!
//! `js`, `fast`, `parse`, `paths`, `search`, `snippet` and `store` are
//! Electron's files; `store` gained a reader that skips links and anchors
//! (the gate's backlinks keep their own index), and `query` is new.

pub mod fast;
pub mod js;
pub mod parse;
pub mod paths;
pub mod query;
pub mod search;
pub mod snippet;
pub mod store;
