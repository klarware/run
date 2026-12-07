pub mod config;
pub mod diag;
pub mod entry;
pub mod error;
pub mod frecency;
pub mod fuzzy;
pub mod indexer;
pub mod launcher;
pub mod rpc;

pub use config::{IndexedDir, RunConfig};
pub use entry::{EntryKind, IndexEntry, SearchResult};
pub use error::CoreError;
pub use frecency::FrecencyStore;
pub use fuzzy::fuzzy_score;
pub use indexer::{SearchIndex, discover_apps, index_directories};
pub use launcher::{Launcher, OsLauncher};
pub use rpc::{DaemonEndpoint, RpcEnvelope, RpcRequest, RpcResponse, call_daemon, call_endpoint};
