use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::clipboard;
use iced::event::{self, Event};
use iced::keyboard::{self, Key, Modifiers, key::Named};
use iced::widget::image as iced_image;
use iced::widget::scrollable::{AbsoluteOffset, RelativeOffset};
use iced::widget::{
    button, column, container, horizontal_rule, horizontal_space, rich_text, row, scrollable, span,
    text, text_input,
};
use iced::{
    Alignment, Background, Border, Color, Element, Length, Size, Subscription, Task, Theme, window,
};
use klar_run_core::{
    EntryKind, FrecencyStore, IconBitmap, Launcher, OsLauncher, RpcRequest, RpcResponse, RunConfig,
    SearchIndex, SearchResult, call_daemon, extract_os_icon, fuzzy_match_indices,
};

const ICON_RGBA_64: &[u8] = include_bytes!("../assets/klar-run-64.rgba");

// Shared Klarware dark palette
const BG_WINDOW: Color = Color::from_rgb(0.118, 0.122, 0.133); // #1E1F22
const BG_INPUT: Color = Color::from_rgb(0.149, 0.153, 0.169); // #26272B
const BG_HOVER: Color = Color::from_rgb(0.200, 0.212, 0.243); // #33363E
const BG_SELECTED: Color = Color::from_rgb(0.180, 0.357, 0.600); // #2E5B99
const BORDER_SUBTLE: Color = Color::from_rgb(0.240, 0.251, 0.278); // #3D4047
const FG_TEXT: Color = Color::from_rgb(0.902, 0.906, 0.918); // #E6E7EA
const FG_MUTED: Color = Color::from_rgb(0.600, 0.620, 0.667); // #999EAA
const FG_MATCH: Color = Color::from_rgb(0.420, 0.760, 1.000); // #6BC2FF
const FG_MATCH_SEL: Color = Color::from_rgb(0.750, 0.920, 1.000); // #BFEAFF
const ROW_STEP_PX: f32 = 48.0;
const BADGE_APP: Color = Color::from_rgb(0.220, 0.455, 0.780);
const BADGE_FILE: Color = Color::from_rgb(0.240, 0.545, 0.435);
const BADGE_DIR: Color = Color::from_rgb(0.675, 0.486, 0.215);

#[derive(Debug, Clone, Default)]
pub struct GuiConfig {
    pub initial_query: Option<String>,
}

#[derive(Debug, Clone)]
enum Message {
    QueryChanged(String),
    QueryResults {
        req_id: u64,
        items: Vec<SearchResult>,
        indexed_count: usize,
        via_daemon: bool,
    },
    IndexRebuilt {
        index: SearchIndex,
        via_daemon: bool,
    },
    LocalIndexLoaded(SearchIndex),
    IconsLoaded(Vec<(PathBuf, Option<IconBitmap>)>),
    SelectNext,
    SelectPrev,
    LaunchSelected,
    CopySelectedPath,
    LaunchAt(usize),
    ResultsScrolled(scrollable::Viewport),
    ModifiersChanged(Modifiers),
    WindowUnfocused,
    ToggleSettings,
    HotkeyInputChanged(String),
    ApplyHotkey,
    SetHotkeyPreset(String),
    HotkeyApplied,
    PickFolder,
    FolderPicked(Option<PathBuf>),
    RemoveFolder(PathBuf),
    TriggerReindex,
    KeyEvent {
        key: Key,
        modified_key: Key,
        modifiers: Modifiers,
    },
    ExitApp,
}

struct GuiApp {
    config: RunConfig,
    config_path: Option<PathBuf>,
    index_path: Option<PathBuf>,
    frecency_path: Option<PathBuf>,
    local_index: SearchIndex,
    local_index_loaded: bool,
    frecency: FrecencyStore,
    launcher: Arc<dyn Launcher>,
    query: String,
    query_gen: u64,
    results: Vec<SearchResult>,
    selected: usize,
    indexed_count: usize,
    via_daemon: bool,
    reindexing: bool,
    show_settings: bool,
    hotkey_input: String,
    picking_folder: bool,
    modifiers: Modifiers,
    launched_at: Instant,
    status_msg: String,
    search_input_id: text_input::Id,
    results_scroll_id: scrollable::Id,
    results_viewport: Option<scrollable::Viewport>,
    icon_cache: HashMap<PathBuf, Option<iced_image::Handle>>,
    icons_in_flight: HashSet<PathBuf>,
}

impl GuiApp {
    fn new(cfg: GuiConfig) -> (Self, Task<Message>) {
        let config_path = RunConfig::default_config_path();
        let index_path = SearchIndex::default_cache_path();
        let frecency_path = FrecencyStore::default_path();

        let config = config_path
            .as_deref()
            .map(RunConfig::load_or_default)
            .unwrap_or_default();
        let frecency = frecency_path
            .as_deref()
            .map(FrecencyStore::load_or_default)
            .unwrap_or_default();

        // Defer loading local index.json until needed (if daemon isn't running) so
        // daemon-backed popups open with zero disk-parse latency.
        let mut app = Self::from_parts(
            cfg,
            config,
            config_path,
            index_path,
            frecency_path,
            SearchIndex::default(),
            frecency,
            Arc::new(OsLauncher),
        );
        app.local_index_loaded = false;

        let focus_task = text_input::focus(app.search_input_id.clone());
        let query_task = app.dispatch_query();
        (app, Task::batch([focus_task, query_task]))
    }

    #[allow(clippy::too_many_arguments)]
    fn from_parts(
        cfg: GuiConfig,
        config: RunConfig,
        config_path: Option<PathBuf>,
        index_path: Option<PathBuf>,
        frecency_path: Option<PathBuf>,
        local_index: SearchIndex,
        frecency: FrecencyStore,
        launcher: Arc<dyn Launcher>,
    ) -> Self {
        let query = cfg.initial_query.unwrap_or_default();
        let indexed_count = local_index.len();
        let results = local_index.search(&query, &frecency, config.max_results);
        let hotkey_input = config.hotkey.clone();
        Self {
            config,
            config_path,
            index_path,
            frecency_path,
            local_index,
            local_index_loaded: true,
            frecency,
            launcher,
            query,
            query_gen: 0,
            results,
            selected: 0,
            indexed_count,
            via_daemon: false,
            reindexing: false,
            show_settings: false,
            hotkey_input,
            picking_folder: false,
            modifiers: Modifiers::empty(),
            launched_at: Instant::now(),
            status_msg: String::new(),
            search_input_id: text_input::Id::unique(),
            results_scroll_id: scrollable::Id::unique(),
            results_viewport: None,
            icon_cache: HashMap::new(),
            icons_in_flight: HashSet::new(),
        }
    }

    fn scroll_selected_into_view(&self) -> Task<Message> {
        let row_top = 6.0 + (self.selected as f32) * ROW_STEP_PX;
        let row_bottom = row_top + ROW_STEP_PX;
        let (vis_top, vis_h) = match self.results_viewport {
            Some(vp) => (vp.absolute_offset().y, vp.bounds().height.max(100.0)),
            None => (0.0, 340.0),
        };
        let vis_bottom = vis_top + vis_h;
        if row_top < vis_top {
            scrollable::scroll_to(
                self.results_scroll_id.clone(),
                AbsoluteOffset {
                    x: 0.0,
                    y: (row_top - 6.0).max(0.0),
                },
            )
        } else if row_bottom > vis_bottom {
            scrollable::scroll_to(
                self.results_scroll_id.clone(),
                AbsoluteOffset {
                    x: 0.0,
                    y: (row_bottom - vis_h + 6.0).max(0.0),
                },
            )
        } else {
            Task::none()
        }
    }

    fn reveal_index(&mut self, idx: usize) -> Task<Message> {
        let Some(item) = self.results.get(idx).cloned() else {
            return Task::none();
        };
        if let Err(e) = self.launcher.open_containing_folder(&item.entry) {
            self.status_msg = format!("{e}");
            return Task::none();
        }
        fast_exit()
    }

    fn request_missing_icons(&mut self) -> Task<Message> {
        let mut missing = Vec::new();
        for item in &self.results {
            let p = &item.entry.target;
            if !self.icon_cache.contains_key(p) && self.icons_in_flight.insert(p.clone()) {
                missing.push(p.clone());
            }
        }
        if missing.is_empty() {
            return Task::none();
        }
        let fallback_paths = missing.clone();
        Task::perform(
            async move {
                match tokio::task::spawn_blocking(move || {
                    missing
                        .into_iter()
                        .map(|p| {
                            let icon = extract_os_icon(&p);
                            (p, icon)
                        })
                        .collect()
                })
                .await
                {
                    Ok(v) => v,
                    Err(_) => fallback_paths.into_iter().map(|p| (p, None)).collect(),
                }
            },
            Message::IconsLoaded,
        )
    }

    fn spawn_load_local_index(&mut self) -> Task<Message> {
        self.local_index_loaded = true;
        let Some(index_path) = self.index_path.clone() else {
            return Task::none();
        };
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || SearchIndex::load_or_default(&index_path))
                    .await
                    .unwrap_or_default()
            },
            Message::LocalIndexLoaded,
        )
    }

    fn dispatch_query(&mut self) -> Task<Message> {
        self.query_gen = self.query_gen.wrapping_add(1);
        let req_id = self.query_gen;
        let q = self.query.clone();
        let limit = self.config.max_results;

        // Immediately compute local results so typing feels instantaneous even if daemon is absent.
        if !self.local_index.is_empty() {
            self.results = self.local_index.search(&q, &self.frecency, limit);
            self.selected = 0;
        }

        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    match call_daemon(RpcRequest::Query { text: q, limit }) {
                        Ok(RpcResponse::Results {
                            items,
                            indexed_count,
                        }) => Some((items, indexed_count)),
                        _ => None,
                    }
                })
                .await
                .ok()
                .flatten()
            },
            move |daemon_res| match daemon_res {
                Some((items, indexed_count)) => Message::QueryResults {
                    req_id,
                    items,
                    indexed_count,
                    via_daemon: true,
                },
                None => Message::QueryResults {
                    req_id,
                    items: Vec::new(),
                    indexed_count: 0,
                    via_daemon: false,
                },
            },
        )
    }

    fn spawn_local_reindex(&mut self) -> Task<Message> {
        self.reindexing = true;
        self.status_msg = "Indexing apps & folders...".to_owned();
        let cfg = self.config.clone();
        let index_path = self.index_path.clone();
        let prefer_daemon = self.via_daemon;
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    // When daemon is active, delegate reindexing exclusively to it to avoid
                    // split-brain concurrent writes to index.json.
                    if prefer_daemon && call_daemon(RpcRequest::Reindex).is_ok() {
                        return (SearchIndex::default(), true);
                    }
                    let index = SearchIndex::build(&cfg);
                    if let Some(ref p) = index_path {
                        let _ = index.save(p);
                    }
                    (index, false)
                })
                .await
                .unwrap_or_else(|_| (SearchIndex::default(), false))
            },
            |(index, via_daemon)| Message::IndexRebuilt { index, via_daemon },
        )
    }

    fn save_config(&mut self) {
        if let Some(ref p) = self.config_path
            && let Err(e) = self.config.save(p)
        {
            self.status_msg = format!("Config save error: {e}");
        }
    }

    fn launch_index(&mut self, idx: usize) -> Task<Message> {
        let Some(item) = self.results.get(idx).cloned() else {
            return Task::none();
        };
        if let Err(e) = self.launcher.launch(&item.entry) {
            klar_run_core::diag::error(&format!("launch failed: {e}"));
            self.status_msg = format!("Launch error: {e}");
            return Task::none();
        }
        let id = item.entry.id.clone();
        self.frecency.record_launch(&id);
        // Avoid split-brain writes: let the daemon own frecency.json when connected.
        if self.via_daemon {
            let _ = call_daemon(RpcRequest::RecordLaunch { id });
        } else if let Some(ref p) = self.frecency_path {
            let _ = self.frecency.save(p);
        }
        fast_exit()
    }

    fn title(&self) -> String {
        "Klar Run".to_owned()
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::QueryChanged(s) => {
                self.query = s;
                self.selected = 0;
                self.results_viewport = None;
                let q_task = self.dispatch_query();
                let icon_task = self.request_missing_icons();
                let snap =
                    scrollable::snap_to(self.results_scroll_id.clone(), RelativeOffset::START);
                return Task::batch([q_task, icon_task, snap]);
            }
            Message::QueryResults {
                req_id,
                items,
                indexed_count,
                via_daemon,
            } => {
                if req_id != self.query_gen {
                    return Task::none();
                }
                if via_daemon {
                    self.via_daemon = true;
                    self.indexed_count = indexed_count;
                    self.results = items;
                    if self.selected >= self.results.len() {
                        self.selected = 0;
                    }
                } else {
                    let was_daemon = self.via_daemon;
                    self.via_daemon = false;
                    if !self.local_index_loaded {
                        return self.spawn_load_local_index();
                    }
                    if was_daemon || self.results.is_empty() {
                        self.indexed_count = self.local_index.len();
                        self.results = self.local_index.search(
                            &self.query,
                            &self.frecency,
                            self.config.max_results,
                        );
                        if self.selected >= self.results.len() {
                            self.selected = 0;
                        }
                    }
                }
                return self.request_missing_icons();
            }
            Message::LocalIndexLoaded(index) => {
                if index.is_empty() && !self.reindexing {
                    return self.spawn_local_reindex();
                }
                self.indexed_count = index.len();
                self.local_index = index;
                self.results =
                    self.local_index
                        .search(&self.query, &self.frecency, self.config.max_results);
                self.selected = 0;
                return self.request_missing_icons();
            }
            Message::IndexRebuilt { index, via_daemon } => {
                self.reindexing = false;
                if via_daemon {
                    self.status_msg = "Daemon reindex triggered".to_owned();
                    return self.dispatch_query();
                }
                self.indexed_count = index.len();
                self.local_index = index;
                self.results =
                    self.local_index
                        .search(&self.query, &self.frecency, self.config.max_results);
                self.selected = 0;
                self.status_msg = format!("Indexed {} items", self.indexed_count);
                return self.request_missing_icons();
            }
            Message::IconsLoaded(loaded) => {
                for (path, bitmap) in loaded {
                    self.icons_in_flight.remove(&path);
                    if self.icon_cache.len() >= 256 {
                        self.icon_cache.clear();
                    }
                    let handle =
                        bitmap.map(|b| iced_image::Handle::from_rgba(b.width, b.height, b.rgba));
                    self.icon_cache.insert(path, handle);
                }
            }
            Message::SelectNext => {
                if !self.results.is_empty() {
                    self.selected = (self.selected + 1) % self.results.len();
                    return self.scroll_selected_into_view();
                }
            }
            Message::SelectPrev => {
                if !self.results.is_empty() {
                    self.selected = if self.selected == 0 {
                        self.results.len() - 1
                    } else {
                        self.selected - 1
                    };
                    return self.scroll_selected_into_view();
                }
            }
            Message::LaunchSelected => {
                if self.modifiers.command() {
                    return self.reveal_index(self.selected);
                }
                return self.launch_index(self.selected);
            }
            Message::CopySelectedPath => {
                if let Some(item) = self.results.get(self.selected) {
                    let path_str = item.entry.target.display().to_string();
                    self.status_msg = format!("Copied: {path_str}");
                    return clipboard::write(path_str);
                }
            }
            Message::LaunchAt(idx) => {
                return self.launch_index(idx);
            }
            Message::ResultsScrolled(vp) => {
                self.results_viewport = Some(vp);
            }
            Message::ModifiersChanged(m) => {
                self.modifiers = m;
            }
            Message::WindowUnfocused => {
                self.modifiers = Modifiers::empty();
                if !self.picking_folder
                    && !self.show_settings
                    && self.launched_at.elapsed() >= Duration::from_millis(250)
                {
                    return fast_exit();
                }
            }
            Message::ToggleSettings => {
                self.show_settings = !self.show_settings;
                if self.show_settings {
                    self.hotkey_input = self.config.hotkey.clone();
                } else {
                    return text_input::focus(self.search_input_id.clone());
                }
            }
            Message::HotkeyInputChanged(s) => {
                self.hotkey_input = s;
            }
            Message::SetHotkeyPreset(preset) => {
                self.hotkey_input = preset;
                return self.update(Message::ApplyHotkey);
            }
            Message::ApplyHotkey => {
                let trimmed = self.hotkey_input.trim().to_owned();
                if !trimmed.is_empty() {
                    self.config.hotkey = trimmed.clone();
                    self.save_config();
                    self.status_msg = format!("Hotkey set to {trimmed}");
                    return Task::perform(
                        async move {
                            let _ = tokio::task::spawn_blocking(move || {
                                let _ = call_daemon(RpcRequest::ReloadHotkey { hotkey: trimmed });
                            })
                            .await;
                        },
                        |()| Message::HotkeyApplied,
                    );
                }
            }
            Message::HotkeyApplied => {}
            Message::PickFolder => {
                self.picking_folder = true;
                return Task::perform(
                    async move {
                        rfd::AsyncFileDialog::new()
                            .pick_folder()
                            .await
                            .map(|h| h.path().to_path_buf())
                    },
                    Message::FolderPicked,
                );
            }
            Message::FolderPicked(Some(dir)) => {
                self.picking_folder = false;
                if self.config.add_dir(dir, 6) {
                    self.save_config();
                    return self.spawn_local_reindex();
                }
            }
            Message::FolderPicked(None) => {
                self.picking_folder = false;
            }
            Message::RemoveFolder(dir) => {
                if self.config.remove_dir(&dir) {
                    self.save_config();
                    return self.spawn_local_reindex();
                }
            }
            Message::TriggerReindex => {
                if !self.reindexing {
                    return self.spawn_local_reindex();
                }
            }
            Message::KeyEvent {
                key,
                modified_key,
                modifiers,
            } => {
                let cmd = modifiers.command();
                let is_char = |target: char| -> bool {
                    let check = |k: &Key| -> bool {
                        let Key::Character(s) = k else {
                            return false;
                        };
                        let mut chars = s.chars();
                        let Some(ch) = chars.next() else {
                            return false;
                        };
                        if chars.next().is_some() {
                            return false;
                        }
                        let norm = if ('\x01'..='\x1a').contains(&ch) {
                            ((ch as u8) - 1 + b'a') as char
                        } else {
                            ch.to_ascii_lowercase()
                        };
                        norm == target
                    };
                    check(&key) || check(&modified_key)
                };

                if matches!(key, Key::Named(Named::Escape)) {
                    if self.show_settings {
                        self.show_settings = false;
                        return text_input::focus(self.search_input_id.clone());
                    }
                    return self.update(Message::ExitApp);
                }
                if cmd && is_char(',') {
                    return self.update(Message::ToggleSettings);
                }
                if cmd && is_char('q') {
                    return self.update(Message::ExitApp);
                }
                if !self.show_settings {
                    if cmd && modifiers.shift() && is_char('c') {
                        return self.update(Message::CopySelectedPath);
                    }
                    if matches!(key, Key::Named(Named::ArrowDown))
                        || (matches!(key, Key::Named(Named::Tab)) && !modifiers.shift())
                        || (cmd && is_char('n'))
                    {
                        return self.update(Message::SelectNext);
                    }
                    if matches!(key, Key::Named(Named::ArrowUp))
                        || (matches!(key, Key::Named(Named::Tab)) && modifiers.shift())
                        || (cmd && is_char('p'))
                    {
                        return self.update(Message::SelectPrev);
                    }
                }
            }
            Message::ExitApp => return fast_exit(),
        }
        Task::none()
    }

    fn subscription(&self) -> Subscription<Message> {
        let events = event::listen_with(|evt, _status, _id| match evt {
            Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                modified_key,
                modifiers,
                ..
            }) => Some(Message::KeyEvent {
                key,
                modified_key,
                modifiers,
            }),
            Event::Keyboard(keyboard::Event::ModifiersChanged(m)) => {
                Some(Message::ModifiersChanged(m))
            }
            Event::Window(window::Event::Unfocused) => Some(Message::WindowUnfocused),
            _ => None,
        });
        let close = window::close_requests().map(|_| Message::ExitApp);
        Subscription::batch([events, close])
    }

    fn view(&self) -> Element<'_, Message> {
        let search_bar = container(
            row![
                text(">").size(18).color(BADGE_APP),
                text_input("Search apps & indexed files...", &self.query)
                    .id(self.search_input_id.clone())
                    .on_input(Message::QueryChanged)
                    .on_submit(Message::LaunchSelected)
                    .size(16)
                    .padding([8, 10])
                    .width(Length::Fill),
                action_button(
                    if self.show_settings {
                        "Back"
                    } else {
                        "Settings"
                    },
                    if self.show_settings {
                        BG_SELECTED
                    } else {
                        BG_INPUT
                    },
                    Message::ToggleSettings,
                ),
            ]
            .spacing(10)
            .padding([10, 14])
            .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .style(|_theme| container::Style {
            background: Some(Background::Color(BG_INPUT)),
            ..container::Style::default()
        });

        let body: Element<'_, Message> = if self.show_settings {
            self.view_settings()
        } else {
            self.view_results()
        };

        let mode_tag = if self.via_daemon { "daemon" } else { "local" };
        let footer_text = if !self.status_msg.is_empty() {
            self.status_msg.clone()
        } else {
            format!(
                "{} indexed ({mode_tag})  |  Enter: Open  |  Ctrl+Enter: Folder  |  Ctrl+Shift+C: Copy",
                self.indexed_count
            )
        };
        let footer = container(
            row![
                text(footer_text).size(11).color(FG_MUTED),
                horizontal_space(),
                text(format!("Hotkey: {}", self.config.hotkey))
                    .size(11)
                    .color(FG_MUTED),
            ]
            .padding([6, 14])
            .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .style(|_theme| container::Style {
            background: Some(Background::Color(BG_INPUT)),
            ..container::Style::default()
        });

        container(
            column![
                search_bar,
                horizontal_rule(1),
                body,
                horizontal_rule(1),
                footer,
            ]
            .width(Length::Fill)
            .height(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_theme| container::Style {
            background: Some(Background::Color(BG_WINDOW)),
            border: Border {
                color: BORDER_SUBTLE,
                width: 1.0,
                radius: 8.0.into(),
            },
            ..container::Style::default()
        })
        .into()
    }

    fn view_results(&self) -> Element<'_, Message> {
        if self.results.is_empty() {
            let msg = if self.reindexing {
                "Building initial index..."
            } else if self.query.trim().is_empty() {
                "Type to search installed apps and indexed folders"
            } else {
                "No matches found"
            };
            return container(text(msg).size(13).color(FG_MUTED))
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Alignment::Center)
                .align_y(Alignment::Center)
                .into();
        }

        let mut rows: Vec<Element<'_, Message>> = Vec::with_capacity(self.results.len());
        for (idx, item) in self.results.iter().enumerate() {
            let is_sel = idx == self.selected;
            let badge_color = match item.entry.kind {
                EntryKind::App => BADGE_APP,
                EntryKind::File => BADGE_FILE,
                EntryKind::Directory => BADGE_DIR,
            };
            let leading: Element<'_, Message> =
                if let Some(Some(handle)) = self.icon_cache.get(&item.entry.target) {
                    container(
                        iced_image::Image::new(handle.clone())
                            .width(Length::Fixed(26.0))
                            .height(Length::Fixed(26.0)),
                    )
                    .width(Length::Fixed(30.0))
                    .height(Length::Fixed(30.0))
                    .align_x(Alignment::Center)
                    .align_y(Alignment::Center)
                    .into()
                } else {
                    container(text(item.entry.kind.badge()).size(9).color(FG_TEXT))
                        .width(Length::Fixed(30.0))
                        .height(Length::Fixed(26.0))
                        .align_x(Alignment::Center)
                        .align_y(Alignment::Center)
                        .style(move |_theme| container::Style {
                            background: Some(Background::Color(badge_color)),
                            border: Border {
                                radius: 4.0.into(),
                                ..Border::default()
                            },
                            ..container::Style::default()
                        })
                        .into()
                };

            let kind_pill = container(text(item.entry.kind.badge()).size(9).color(FG_MUTED))
                .padding([2, 6])
                .style(|_theme| container::Style {
                    background: Some(Background::Color(BG_INPUT)),
                    border: Border {
                        color: BORDER_SUBTLE,
                        width: 1.0,
                        radius: 3.0.into(),
                    },
                    ..container::Style::default()
                });

            let name_el = highlighted_name(&self.query, &item.entry.name, is_sel);
            let row_content = row![
                leading,
                column![
                    name_el,
                    text(&item.entry.subtitle)
                        .size(11)
                        .color(FG_MUTED)
                        .wrapping(text::Wrapping::None),
                ]
                .spacing(1)
                .width(Length::Fill),
                kind_pill,
            ]
            .spacing(10)
            .align_y(Alignment::Center);

            let item_btn = button(row_content)
                .width(Length::Fill)
                .padding([7, 12])
                .style(move |_theme, status| {
                    let bg = if is_sel {
                        BG_SELECTED
                    } else {
                        match status {
                            button::Status::Hovered | button::Status::Pressed => BG_HOVER,
                            _ => Color::TRANSPARENT,
                        }
                    };
                    button::Style {
                        background: Some(Background::Color(bg)),
                        text_color: FG_TEXT,
                        border: Border {
                            radius: 4.0.into(),
                            ..Border::default()
                        },
                        ..button::Style::default()
                    }
                })
                .on_press(Message::LaunchAt(idx));
            rows.push(item_btn.into());
        }

        scrollable(column(rows).spacing(2).padding([6, 8]))
            .id(self.results_scroll_id.clone())
            .on_scroll(Message::ResultsScrolled)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn view_settings(&self) -> Element<'_, Message> {
        let mut items: Vec<Element<'_, Message>> = vec![
            text("Global Hotkey").size(13).color(FG_TEXT).into(),
            row![
                text_input("e.g. Alt+Space or Win+E", &self.hotkey_input)
                    .on_input(Message::HotkeyInputChanged)
                    .on_submit(Message::ApplyHotkey)
                    .size(12)
                    .padding([5, 8])
                    .width(Length::Fixed(180.0)),
                action_button("Apply", BG_SELECTED, Message::ApplyHotkey),
                action_button(
                    "Alt+Space",
                    BG_INPUT,
                    Message::SetHotkeyPreset("Alt+Space".to_owned()),
                ),
                action_button(
                    "Win+E",
                    BG_INPUT,
                    Message::SetHotkeyPreset("Win+E".to_owned()),
                ),
                action_button(
                    "Ctrl+Space",
                    BG_INPUT,
                    Message::SetHotkeyPreset("Ctrl+Space".to_owned()),
                ),
            ]
            .spacing(6)
            .align_y(Alignment::Center)
            .into(),
            horizontal_rule(1).into(),
            row![
                text("Indexed Folders (opt-in fuzzy file search)")
                    .size(13)
                    .color(FG_TEXT),
                horizontal_space(),
                action_button("+ Add Folder", BG_SELECTED, Message::PickFolder),
                action_button(
                    if self.reindexing {
                        "Indexing..."
                    } else {
                        "Reindex Now"
                    },
                    BG_INPUT,
                    Message::TriggerReindex,
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into(),
        ];

        if self.config.indexed_dirs.is_empty() {
            items.push(
                container(
                    text("No folders opted in yet. Click '+ Add Folder' to index documents, projects, or downloads.")
                        .size(12)
                        .color(FG_MUTED),
                )
                .padding([12, 4])
                .into(),
            );
        } else {
            for dir in &self.config.indexed_dirs {
                let path = dir.path.clone();
                items.push(
                    container(
                        row![
                            column![
                                text(dir.path.display().to_string()).size(12).color(FG_TEXT),
                                text(format!("Max depth: {}", dir.max_depth))
                                    .size(10)
                                    .color(FG_MUTED),
                            ]
                            .width(Length::Fill),
                            action_button("Remove", BG_INPUT, Message::RemoveFolder(path)),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                    )
                    .padding([6, 10])
                    .style(|_theme| container::Style {
                        background: Some(Background::Color(BG_INPUT)),
                        border: Border {
                            color: BORDER_SUBTLE,
                            width: 1.0,
                            radius: 4.0.into(),
                        },
                        ..container::Style::default()
                    })
                    .into(),
                );
            }
        }

        scrollable(column(items).spacing(8).padding(14))
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }
}

fn highlighted_name<'a>(query: &str, name: &str, is_selected: bool) -> Element<'a, Message> {
    let indices = fuzzy_match_indices(query, name);
    if indices.is_empty() {
        return text(name.to_owned())
            .size(14)
            .color(FG_TEXT)
            .wrapping(text::Wrapping::None)
            .into();
    }
    let hit_set: HashSet<usize> = indices.into_iter().collect();
    let accent = if is_selected { FG_MATCH_SEL } else { FG_MATCH };
    let mut spans = Vec::new();
    let mut run = String::new();
    let mut run_is_hit = false;

    for (i, ch) in name.chars().enumerate() {
        let is_hit = hit_set.contains(&i);
        if !run.is_empty() && is_hit != run_is_hit {
            let color = if run_is_hit { accent } else { FG_TEXT };
            spans.push(span(std::mem::take(&mut run)).color(color));
        }
        run_is_hit = is_hit;
        run.push(ch);
    }
    if !run.is_empty() {
        let color = if run_is_hit { accent } else { FG_TEXT };
        spans.push(span(run).color(color));
    }
    rich_text(spans)
        .size(14)
        .wrapping(text::Wrapping::None)
        .into()
}

fn action_button<'a>(label: &'a str, bg_color: Color, msg: Message) -> Element<'a, Message> {
    button(text(label).size(12).color(FG_TEXT))
        .padding([4, 10])
        .style(move |_theme, status| {
            let bg = match status {
                button::Status::Hovered | button::Status::Pressed => BG_HOVER,
                _ => bg_color,
            };
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: FG_TEXT,
                border: Border {
                    color: BORDER_SUBTLE,
                    width: 1.0,
                    radius: 4.0.into(),
                },
                ..button::Style::default()
            }
        })
        .on_press(msg)
        .into()
}

fn fast_exit() -> Task<Message> {
    #[cfg(not(test))]
    {
        klar_run_core::diag::info("popup exit");
        std::process::exit(0);
    }
    #[cfg(test)]
    iced::exit()
}

/// Launch the centered Spotlight-style `wgpu` popup window.
pub fn run(cfg: GuiConfig) -> iced::Result {
    let icon = window::icon::from_rgba(ICON_RGBA_64.to_vec(), 64, 64).ok();
    iced::application(GuiApp::title, GuiApp::update, GuiApp::view)
        .subscription(GuiApp::subscription)
        .theme(|_| Theme::Dark)
        .window(window::Settings {
            size: Size::new(680.0, 460.0),
            position: window::Position::Centered,
            decorations: false,
            resizable: false,
            level: window::Level::AlwaysOnTop,
            icon,
            exit_on_close_request: false,
            ..window::Settings::default()
        })
        .run_with(move || GuiApp::new(cfg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use klar_run_core::{CoreError, IndexEntry};
    use std::sync::Mutex;

    struct MockLauncher {
        launched: Mutex<Vec<String>>,
    }

    impl Launcher for MockLauncher {
        fn launch(&self, entry: &IndexEntry) -> Result<(), CoreError> {
            self.launched.lock().unwrap().push(entry.name.clone());
            Ok(())
        }
    }

    #[test]
    fn gui_filters_navigates_launches_and_renders_settings() {
        let index = SearchIndex {
            updated_unix: 1,
            entries: vec![
                IndexEntry {
                    id: "app:firefox".to_owned(),
                    name: "Firefox".to_owned(),
                    subtitle: "Start Menu".to_owned(),
                    target: PathBuf::from("firefox.exe"),
                    kind: EntryKind::App,
                },
                IndexEntry {
                    id: "file:tax".to_owned(),
                    name: "Quarterly_Tax_2026.pdf".to_owned(),
                    subtitle: "Documents".to_owned(),
                    target: PathBuf::from("C:/Docs/Quarterly_Tax_2026.pdf"),
                    kind: EntryKind::File,
                },
            ],
        };
        let launcher = Arc::new(MockLauncher {
            launched: Mutex::new(Vec::new()),
        });
        let mut app = GuiApp::from_parts(
            GuiConfig::default(),
            RunConfig::default(),
            None,
            None,
            None,
            index,
            FrecencyStore::default(),
            Arc::clone(&launcher) as Arc<dyn Launcher>,
        );

        let _ = app.update(Message::QueryChanged("qtax".to_owned()));
        assert_eq!(app.results.len(), 1);
        assert_eq!(app.results[0].entry.name, "Quarterly_Tax_2026.pdf");
        let _ = app.view();

        let _ = app.update(Message::LaunchSelected);
        assert_eq!(
            launcher.launched.lock().unwrap().as_slice(),
            &["Quarterly_Tax_2026.pdf"]
        );
        assert!(app.frecency.bonus("file:tax") > 0);

        let _ = app.update(Message::ToggleSettings);
        assert!(app.show_settings);
        let _ = app.view();
    }
}
