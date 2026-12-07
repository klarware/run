use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::CoreError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexedDir {
    pub path: PathBuf,
    #[serde(default = "default_max_depth")]
    pub max_depth: usize,
    #[serde(default = "default_true")]
    pub include_dirs: bool,
}

fn default_max_depth() -> usize {
    6
}

fn default_true() -> bool {
    true
}

fn default_ignore_dirs() -> Vec<String> {
    vec![
        ".git".to_owned(),
        "target".to_owned(),
        "node_modules".to_owned(),
        ".cache".to_owned(),
        "__pycache__".to_owned(),
        ".venv".to_owned(),
        "dist".to_owned(),
        "build".to_owned(),
    ]
}

fn default_hotkey() -> String {
    "Alt+Space".to_owned()
}

fn default_max_results() -> usize {
    24
}

fn default_reindex_interval_secs() -> u64 {
    300
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunConfig {
    #[serde(default)]
    pub indexed_dirs: Vec<IndexedDir>,
    #[serde(default = "default_ignore_dirs")]
    pub ignore_dirs: Vec<String>,
    #[serde(default = "default_hotkey")]
    pub hotkey: String,
    #[serde(default = "default_max_results")]
    pub max_results: usize,
    #[serde(default = "default_reindex_interval_secs")]
    pub reindex_interval_secs: u64,
}

impl Default for RunConfig {
    fn default() -> Self {
        Self {
            indexed_dirs: Vec::new(),
            ignore_dirs: default_ignore_dirs(),
            hotkey: default_hotkey(),
            max_results: default_max_results(),
            reindex_interval_secs: default_reindex_interval_secs(),
        }
    }
}

impl RunConfig {
    pub fn default_config_path() -> Option<PathBuf> {
        #[cfg(target_os = "windows")]
        {
            std::env::var_os("APPDATA")
                .map(|dir| PathBuf::from(dir).join("klar-run").join("config.toml"))
        }
        #[cfg(not(target_os = "windows"))]
        {
            std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
                .map(|dir| dir.join("klar-run").join("config.toml"))
        }
    }

    pub fn default_state_dir() -> Option<PathBuf> {
        #[cfg(target_os = "windows")]
        {
            std::env::var_os("LOCALAPPDATA")
                .or_else(|| std::env::var_os("APPDATA"))
                .map(|dir| PathBuf::from(dir).join("klar-run"))
        }
        #[cfg(not(target_os = "windows"))]
        {
            std::env::var_os("XDG_STATE_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
                .map(|dir| dir.join("klar-run"))
        }
    }

    pub fn load_or_default(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(raw) => match toml::from_str(&raw) {
                Ok(cfg) => cfg,
                Err(e) => {
                    crate::diag::error(&format!("config.toml parse error: {e}"));
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), CoreError> {
        let body = toml::to_string_pretty(self).map_err(|e| CoreError::Config(e.to_string()))?;
        crate::fs_util::atomic_write(path, body.as_bytes(), false)
    }

    pub fn add_dir(&mut self, path: PathBuf, max_depth: usize) -> bool {
        if self.indexed_dirs.iter().any(|d| d.path == path) {
            return false;
        }
        self.indexed_dirs.push(IndexedDir {
            path,
            max_depth: max_depth.clamp(1, 16),
            include_dirs: true,
        });
        true
    }

    pub fn remove_dir(&mut self, path: &Path) -> bool {
        let before = self.indexed_dirs.len();
        self.indexed_dirs.retain(|d| d.path != path);
        self.indexed_dirs.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trips_and_deduplicates_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let mut cfg = RunConfig::default();
        assert!(cfg.add_dir(PathBuf::from("/tmp/docs"), 5));
        assert!(!cfg.add_dir(PathBuf::from("/tmp/docs"), 5));
        cfg.save(&cfg_path).unwrap();

        let loaded = RunConfig::load_or_default(&cfg_path);
        assert_eq!(loaded.indexed_dirs.len(), 1);
        assert_eq!(loaded.indexed_dirs[0].max_depth, 5);
        assert_eq!(loaded.hotkey, "Alt+Space");
    }
}
