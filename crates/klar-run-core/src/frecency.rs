use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::RunConfig;
use crate::error::CoreError;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsageRecord {
    pub count: u32,
    pub last_used_unix: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FrecencyStore {
    records: HashMap<String, UsageRecord>,
}

impl FrecencyStore {
    pub fn default_path() -> Option<PathBuf> {
        RunConfig::default_state_dir().map(|d| d.join("frecency.json"))
    }

    pub fn load_or_default(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(raw) => match serde_json::from_str(&raw) {
                Ok(store) => store,
                Err(e) => {
                    crate::diag::error(&format!("frecency.json parse error: {e}"));
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), CoreError> {
        let body =
            serde_json::to_string_pretty(self).map_err(|e| CoreError::Serde(e.to_string()))?;
        crate::fs_util::atomic_write(path, body.as_bytes(), true)
    }

    pub fn record_launch(&mut self, id: &str) {
        let now = now_unix();
        self.record_launch_at(id, now);
    }

    pub fn record_launch_at(&mut self, id: &str, unix_secs: u64) {
        let rec = self.records.entry(id.to_owned()).or_default();
        rec.count = rec.count.saturating_add(1);
        rec.last_used_unix = unix_secs;
    }

    /// Compute a bounded frecency boost to add to fuzzy match scores.
    pub fn bonus(&self, id: &str) -> i64 {
        self.bonus_at(id, now_unix())
    }

    pub fn bonus_at(&self, id: &str, now_secs: u64) -> i64 {
        let Some(rec) = self.records.get(id) else {
            return 0;
        };
        let age = now_secs.saturating_sub(rec.last_used_unix);
        let weight = if age < 3_600 {
            40
        } else if age < 86_400 {
            28
        } else if age < 7 * 86_400 {
            18
        } else if age < 30 * 86_400 {
            10
        } else {
            4
        };
        let count_factor = (rec.count.min(20) as i64) * 6;
        (weight + count_factor).min(180)
    }
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frecency_prefers_recent_and_frequent_launches() {
        let mut store = FrecencyStore::default();
        let now = 1_700_000_000;
        store.record_launch_at("recent", now - 60);
        store.record_launch_at("old", now - 40 * 86_400);
        assert!(store.bonus_at("recent", now) > store.bonus_at("old", now));
        assert_eq!(store.bonus_at("unknown", now), 0);
    }
}
