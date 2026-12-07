//! Application discovery (Windows Start Menu, Linux `$PATH` + `.desktop`) and
//! opt-in directory file indexer with disk caching.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::{IndexedDir, RunConfig};
use crate::entry::{EntryKind, IndexEntry, SearchResult};
use crate::error::CoreError;
use crate::frecency::{FrecencyStore, now_unix};
use crate::fuzzy::PreparedQuery;

const MAX_FILES_TOTAL: usize = 100_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchIndex {
    pub updated_unix: u64,
    pub entries: Vec<IndexEntry>,
}

impl SearchIndex {
    pub fn default_cache_path() -> Option<PathBuf> {
        RunConfig::default_state_dir().map(|d| d.join("index.json"))
    }

    pub fn load_or_default(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(raw) => match serde_json::from_str(&raw) {
                Ok(idx) => idx,
                Err(e) => {
                    crate::diag::error(&format!("index.json parse error: {e}"));
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), CoreError> {
        let body = serde_json::to_string(self).map_err(|e| CoreError::Serde(e.to_string()))?;
        crate::fs_util::atomic_write(path, body.as_bytes(), true)
    }

    /// Build a fresh index from OS applications + user's opted-in directories.
    pub fn build(cfg: &RunConfig) -> Self {
        let mut entries = discover_apps();
        let file_entries = index_directories(&cfg.indexed_dirs, &cfg.ignore_dirs);
        entries.extend(file_entries);
        let updated_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Self {
            updated_unix,
            entries,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Fuzzy search across all indexed apps, files, and directories with frecency boost.
    ///
    /// Pre-normalizes query tokens once, hoists `now_unix()`, reuses scratch buffers across
    /// all entries, and clones only the final top `limit` results.
    pub fn search(&self, query: &str, frecency: &FrecencyStore, limit: usize) -> Vec<SearchResult> {
        if limit == 0 || self.entries.is_empty() {
            return Vec::new();
        }
        let now = now_unix();
        let prepared = PreparedQuery::new(query);
        let mut scored: Vec<(i64, usize)> = Vec::new();

        if prepared.is_empty() {
            for (idx, entry) in self.entries.iter().enumerate() {
                let f = frecency.bonus_at(&entry.id, now);
                if f > 0 || entry.kind == EntryKind::App {
                    let kind_bias = if entry.kind == EntryKind::App { 20 } else { 0 };
                    scored.push((f * 4 + kind_bias, idx));
                }
            }
        } else {
            let mut nc = Vec::with_capacity(64);
            let mut nl = Vec::with_capacity(64);
            let mut pc = Vec::with_capacity(128);
            let mut pl = Vec::with_capacity(128);
            for (idx, entry) in self.entries.iter().enumerate() {
                let full_path = entry.target.to_string_lossy();
                let Some(base) = prepared.score_path_with_scratch(
                    &entry.name,
                    &full_path,
                    &mut nc,
                    &mut nl,
                    &mut pc,
                    &mut pl,
                ) else {
                    continue;
                };
                let kind_bias = match entry.kind {
                    EntryKind::App => 35,
                    EntryKind::Directory => 5,
                    EntryKind::File => 0,
                };
                let total = base + kind_bias + frecency.bonus_at(&entry.id, now);
                scored.push((total, idx));
            }
        }

        let cmp = |a: &(i64, usize), b: &(i64, usize)| {
            b.0.cmp(&a.0)
                .then_with(|| {
                    self.entries[a.1]
                        .name
                        .len()
                        .cmp(&self.entries[b.1].name.len())
                })
                .then_with(|| self.entries[a.1].name.cmp(&self.entries[b.1].name))
        };

        if scored.len() > limit {
            scored.select_nth_unstable_by(limit - 1, cmp);
            scored.truncate(limit);
        }
        scored.sort_by(cmp);

        scored
            .into_iter()
            .map(|(score, idx)| SearchResult {
                entry: self.entries[idx].clone(),
                score,
            })
            .collect()
    }
}

/// Discover launchable applications for the current OS.
pub fn discover_apps() -> Vec<IndexEntry> {
    #[cfg(target_os = "windows")]
    {
        discover_windows_start_menu()
    }
    #[cfg(not(target_os = "windows"))]
    {
        discover_unix_apps()
    }
}

#[cfg(target_os = "windows")]
fn discover_windows_start_menu() -> Vec<IndexEntry> {
    let mut roots = Vec::new();
    if let Some(pd) = std::env::var_os("ProgramData") {
        roots.push(
            PathBuf::from(pd)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Some(ad) = std::env::var_os("APPDATA") {
        roots.push(
            PathBuf::from(ad)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for root in roots {
        collect_start_menu_dir(&root, 0, &mut seen, &mut out);
    }
    collect_windows_apps_folder(&mut seen, &mut out);
    out
}

/// Enumerate Windows Store / UWP & built-in system apps from `shell:AppsFolder`
/// (Settings, Calculator, Windows Terminal, Store apps, etc.) via COM `IShellItem`.
#[cfg(target_os = "windows")]
fn collect_windows_apps_folder(seen: &mut HashSet<String>, out: &mut Vec<IndexEntry>) {
    use windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, KF_FLAG_DEFAULT,
        SHGetKnownFolderItem, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY,
    };

    // SAFETY: Standard Win32 COM enumeration of FOLDERID_AppsFolder with proper CoTaskMemFree.
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let need_uninit = hr.is_ok();

        let _ = (|| -> windows::core::Result<()> {
            let folder: IShellItem =
                SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
            let enumerator: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
            let mut items = [None; 1];
            loop {
                let mut fetched = 0u32;
                let ok = enumerator.Next(&mut items, Some(&mut fetched));
                if ok.is_err() || fetched == 0 {
                    break;
                }
                let Some(item) = items[0].take() else {
                    break;
                };
                let name_pw = match item.GetDisplayName(SIGDN_NORMALDISPLAY) {
                    Ok(p) => p,
                    Err(_) => continue,
                };
                let name = name_pw.to_string().unwrap_or_default();
                CoTaskMemFree(Some(name_pw.0.cast()));

                let parse_pw = match item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) {
                    Ok(p) => p,
                    Err(_) => continue,
                };
                let aumid = parse_pw.to_string().unwrap_or_default();
                CoTaskMemFree(Some(parse_pw.0.cast()));

                let name = name.trim();
                let aumid = aumid.trim();
                if name.is_empty() || aumid.is_empty() {
                    continue;
                }
                let lower = name.to_ascii_lowercase();
                if lower.starts_with("uninstall") || !seen.insert(lower) {
                    continue;
                }
                let target_str = format!("shell:AppsFolder\\{aumid}");
                out.push(IndexEntry {
                    id: format!("uwp:{aumid}"),
                    name: name.to_owned(),
                    subtitle: "Windows App".to_owned(),
                    target: PathBuf::from(target_str),
                    kind: EntryKind::App,
                });
            }
            Ok(())
        })();

        if need_uninit {
            CoUninitialize();
        }
    }
}

#[cfg(target_os = "windows")]
fn collect_start_menu_dir(
    dir: &Path,
    depth: usize,
    seen: &mut HashSet<String>,
    out: &mut Vec<IndexEntry>,
) {
    if depth > 6 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for item in rd.flatten() {
        let path = item.path();
        let Ok(ft) = item.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            collect_start_menu_dir(&path, depth + 1, seen, out);
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(ext.as_str(), "lnk" | "exe" | "url" | "appref-ms") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let lower = stem.to_ascii_lowercase();
        if lower.starts_with("uninstall") || lower.contains("unins00") {
            continue;
        }
        if !seen.insert(lower) {
            continue;
        }
        let subtitle = path
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Start Menu".to_owned());
        out.push(IndexEntry {
            id: format!("app:{}", path.display()),
            name: stem.to_owned(),
            subtitle,
            target: path,
            kind: EntryKind::App,
        });
    }
}

#[cfg(not(target_os = "windows"))]
fn discover_unix_apps() -> Vec<IndexEntry> {
    use std::os::unix::fs::PermissionsExt;

    let mut seen = HashSet::new();
    let mut out = Vec::new();

    // 1. Desktop applications (.desktop files)
    let mut desktop_dirs = vec![PathBuf::from("/usr/share/applications")];
    if let Some(home) = std::env::var_os("HOME") {
        desktop_dirs.push(PathBuf::from(home).join(".local/share/applications"));
    }
    for dir in desktop_dirs {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for item in rd.flatten() {
            let path = item.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            if let Some((name, exec)) = parse_desktop_file(&path)
                && seen.insert(name.to_ascii_lowercase())
            {
                out.push(IndexEntry {
                    id: format!("app:{}", path.display()),
                    name,
                    subtitle: exec.clone(),
                    target: PathBuf::from(exec),
                    kind: EntryKind::App,
                });
            }
        }
    }

    // 2. Executables in $PATH
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let Ok(rd) = fs::read_dir(&dir) else {
                continue;
            };
            for item in rd.flatten() {
                let path = item.path();
                let Ok(meta) = fs::metadata(&path) else {
                    continue;
                };
                if !meta.is_file() || (meta.permissions().mode() & 0o111) == 0 {
                    continue;
                }
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !seen.insert(name.to_ascii_lowercase()) {
                    continue;
                }
                out.push(IndexEntry {
                    id: format!("bin:{}", path.display()),
                    name: name.to_owned(),
                    subtitle: dir.display().to_string(),
                    target: path,
                    kind: EntryKind::App,
                });
            }
        }
    }

    out
}

#[cfg(not(target_os = "windows"))]
fn parse_desktop_file(path: &Path) -> Option<(String, String)> {
    let raw = fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let mut name: Option<String> = None;
    let mut exec: Option<String> = None;
    let mut no_display = false;
    for line in raw.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some(v) = line.strip_prefix("Name=")
            && name.is_none()
        {
            name = Some(v.trim().to_owned());
        } else if let Some(v) = line.strip_prefix("Exec=") {
            let cmd = v
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches('"')
                .to_owned();
            if !cmd.is_empty() {
                exec = Some(cmd);
            }
        } else if line == "NoDisplay=true" || line == "Hidden=true" {
            no_display = true;
        }
    }
    if no_display {
        return None;
    }
    Some((name?, exec?))
}

/// Walk user-opted-in directories, skipping ignored folder names and symlinks.
pub fn index_directories(dirs: &[IndexedDir], ignore_dirs: &[String]) -> Vec<IndexEntry> {
    let ignore_set: HashSet<String> = ignore_dirs.iter().map(|s| s.to_ascii_lowercase()).collect();
    let mut out = Vec::new();
    for cfg in dirs {
        if out.len() >= MAX_FILES_TOTAL {
            break;
        }
        if cfg.path.is_dir() {
            walk_dir(
                &cfg.path,
                &cfg.path,
                0,
                cfg.max_depth,
                cfg.include_dirs,
                &ignore_set,
                &mut out,
            );
        }
    }
    out
}

fn walk_dir(
    root: &Path,
    dir: &Path,
    depth: usize,
    max_depth: usize,
    include_dirs: bool,
    ignore_set: &HashSet<String>,
    out: &mut Vec<IndexEntry>,
) {
    if depth > max_depth || out.len() >= MAX_FILES_TOTAL {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for item in rd.flatten() {
        if out.len() >= MAX_FILES_TOTAL {
            return;
        }
        let Ok(ft) = item.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let path = item.path();
        let Some(name_os) = path.file_name() else {
            continue;
        };
        let name = name_os.to_string_lossy().into_owned();
        if ft.is_dir() {
            if ignore_set.contains(&name.to_ascii_lowercase()) {
                continue;
            }
            if include_dirs {
                let subtitle = parent_display(root, &path);
                out.push(IndexEntry {
                    id: format!("dir:{}", path.display()),
                    name,
                    subtitle,
                    target: path.clone(),
                    kind: EntryKind::Directory,
                });
            }
            walk_dir(
                root,
                &path,
                depth + 1,
                max_depth,
                include_dirs,
                ignore_set,
                out,
            );
        } else if ft.is_file() {
            let subtitle = parent_display(root, &path);
            out.push(IndexEntry {
                id: format!("file:{}", path.display()),
                name,
                subtitle,
                target: path,
                kind: EntryKind::File,
            });
        }
    }
}

fn parent_display(root: &Path, path: &Path) -> String {
    path.parent()
        .map(|p| {
            p.strip_prefix(root)
                .ok()
                .filter(|rel| !rel.as_os_str().is_empty())
                .map(|rel| {
                    let root_name = root
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| root.display().to_string());
                    format!("{root_name}/{}", rel.display())
                })
                .unwrap_or_else(|| p.display().to_string())
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexer_respects_ignore_dirs_and_ranks_fuzzy_with_frecency() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("docs")).unwrap();
        fs::create_dir_all(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join("docs/Quarterly_Tax_2026.pdf"), b"pdf").unwrap();
        fs::write(dir.path().join("docs/notes.txt"), b"txt").unwrap();
        fs::write(dir.path().join(".git/config"), b"ignored").unwrap();

        let indexed = index_directories(
            &[IndexedDir {
                path: dir.path().to_path_buf(),
                max_depth: 4,
                include_dirs: true,
            }],
            &[".git".to_owned()],
        );
        assert!(indexed.iter().any(|e| e.name == "Quarterly_Tax_2026.pdf"));
        assert!(!indexed.iter().any(|e| e.name == "config"));

        let index = SearchIndex {
            updated_unix: 0,
            entries: indexed,
        };
        let mut frecency = FrecencyStore::default();
        let hits = index.search("qtax26", &frecency, 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry.name, "Quarterly_Tax_2026.pdf");

        frecency.record_launch(&hits[0].entry.id);
        let boosted = index.search("qtax26", &frecency, 10);
        assert!(boosted[0].score > hits[0].score);
    }
}
