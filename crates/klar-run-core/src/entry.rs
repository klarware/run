use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EntryKind {
    App,
    File,
    Directory,
}

impl EntryKind {
    pub fn badge(self) -> &'static str {
        match self {
            EntryKind::App => "APP",
            EntryKind::File => "FILE",
            EntryKind::Directory => "DIR",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexEntry {
    /// Stable unique identifier used for frecency lookup (canonical/normalized target path).
    pub id: String,
    /// Display name (app title or file/folder basename).
    pub name: String,
    /// Secondary display text (e.g., parent path or app category/location).
    pub subtitle: String,
    /// Target executable, shortcut, file, or directory to launch/open.
    pub target: PathBuf,
    pub kind: EntryKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResult {
    pub entry: IndexEntry,
    pub score: i64,
}
