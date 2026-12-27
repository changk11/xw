//! Background refresh engine and scheduler.
//!
//! Owns its own thread + Tokio runtime + SQLite connection so UI threads never block on network or SQL.
//! Communicates with the UI via `tokio::sync::mpsc` unbounded commands (sendable from any thread)
//! and an `std::sync::mpsc` event channel drained on the Slint UI event loop.

use crate::config::AppSettings;
use crate::fetcher::{FetchOutcome, Fetcher};
use crate::model::{
    Article, ArticleQuery, ArticleView, FeedFilter, SourceConfig, SourceStatusView,
};
use crate::parser::parse_feed;
use crate::pipeline::rank_for_ticker;
use crate::storage::{Storage, UserFlag, merge_source_status};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

#[derive(Debug)]
pub enum AppCommand {
    RefreshSource(String),
    RefreshAll,
    AddSource {
        name: String,
        url: String,
        category: String,
    },
    RemoveSource(String),
    ToggleSource(String, bool),
    ToggleFlag {
        id: String,
        flag: FlagKind,
    },
    MarkRead {
        id: String,
    },
    MarkAllRead(Option<String>),
    Query {
        query: ArticleQuery,
        target: QueryTarget,
    },
    ReloadSettings(AppSettings),
    /// Sync UI-owned display/geometry fields into engine memory without touching engine state.
    ReloadUiSettings(AppSettings),
    ExportSourcesTo(PathBuf),
    ImportSourcesFrom(PathBuf),
    Shutdown,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum FlagKind {
    Read,
    Favorite,
    ReadLater,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum QueryTarget {
    MainList,
    TickerPool,
    TickerRecent,
}

#[derive(Debug, Clone)]
pub enum AppEvent {
    ListUpdated {
        target: QueryTarget,
        items: Vec<ArticleView>,
    },
    SourcesUpdated {
        sources: Vec<SourceStatusView>,
        settings: AppSettings,
    },
    StatusMessage {
        text: String,
        is_error: bool,
    },
    RefreshFinished {
        source_id: String,
        source_name: String,
        new_count: usize,
        ok: bool,
        message: String,
    },
    ArticleCounts {
        total: i64,
        favorites: i64,
        unread: i64,
        db_bytes: u64,
    },
    ImportExportResult {
        ok: bool,
        message: String,
    },
    /// Requests UI to re-issue its current MainList query (after flags/DB changed).
    MainListInvalidated,
}

#[derive(Clone)]
pub struct EngineHandle {
    pub cmd_tx: UnboundedSender<AppCommand>,
}

impl EngineHandle {
    pub fn send(&self, cmd: AppCommand) {
        let _ = self.cmd_tx.send(cmd);
    }
}

struct SourceRuntime {
    next_due: Instant,
    last_attempt: Option<Instant>,
}

enum FetchTaskResult {
    NotModified {
        etag: Option<String>,
        last_modified: Option<String>,
    },
    Parsed {
        articles: Vec<Article>,
        etag: Option<String>,
        last_modified: Option<String>,
    },
    Error {
        message: String,
        network_down: bool,
        retryable: bool,
    },
}

type SharedFetchResults = Arc<Mutex<Vec<(String, u64, FetchTaskResult)>>>;

type AddSourceResult = Result<(SourceConfig, Vec<Article>, Option<String>, Option<String>), String>;

struct Engine {
    settings: AppSettings,
    settings_path: PathBuf,
    storage: Storage,
    fetcher: Fetcher,
    cmd_rx: UnboundedReceiver<AppCommand>,
    event_tx: Sender<AppEvent>,
    completed: SharedFetchResults,
    add_completed: Arc<Mutex<Vec<AddSourceResult>>>,
    runtimes: HashMap<String, SourceRuntime>,
    fetching: HashSet<String>,
    adding_sources: usize,
    network_down: bool,
    paused_network_until: Option<Instant>,
    /// Bumped when proxy/settings change or user triggers RefreshAll; results from older fetches
    /// (e.g. started while proxy pointed to a dead server) are discarded and re-fetched immediately.
    epoch: u64,
}

pub struct EngineChannels {
    pub handle: EngineHandle,
    pub event_rx: Receiver<AppEvent>,
    pub thread: thread::JoinHandle<()>,
}

/// Spawn the engine thread with its own Tokio runtime and dedicated SQLite connection.
pub fn spawn_engine(
    settings: AppSettings,
    settings_path: PathBuf,
    db_path: PathBuf,
) -> std::io::Result<EngineChannels> {
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel::<AppCommand>();
    let (event_tx, event_rx) = mpsc::channel::<AppEvent>();

    let join_handle = thread::Builder::new()
        .name("news-engine".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("news-http")
                .enable_time()
                .enable_io()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = event_tx.send(AppEvent::StatusMessage {
                        text: format!("后台运行时初始化失败: {e}"),
                        is_error: true,
                    });
                    return;
                }
            };

            rt.block_on(async move {
                let storage = match Storage::open(&db_path) {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = event_tx.send(AppEvent::StatusMessage {
                            text: format!("无法打开本地数据库: {e}"),
                            is_error: true,
                        });
                        return;
                    }
                };

                let fetcher = match Fetcher::new(
                    settings.http_timeout_secs,
                    settings.max_feed_bytes,
                    &settings.proxy_url,
                ) {
                    Ok(f) => f,
                    Err(e) => {
                        let _ = event_tx.send(AppEvent::StatusMessage {
                            text: e.to_string(),
                            is_error: true,
                        });
                        return;
                    }
                };

                let completed: SharedFetchResults = Arc::new(Mutex::new(Vec::new()));
                let add_completed: Arc<Mutex<Vec<AddSourceResult>>> =
                    Arc::new(Mutex::new(Vec::new()));
                let mut engine = Engine {
                    settings,
                    settings_path,
                    storage,
                    fetcher,
                    cmd_rx,
                    event_tx,
                    completed,
                    add_completed,
                    runtimes: HashMap::new(),
                    fetching: HashSet::new(),
                    adding_sources: 0,
                    network_down: false,
                    paused_network_until: None,
                    epoch: 0,
                };
                engine.initialize();
                engine.run().await;
            });
        })?;

    Ok(EngineChannels {
        handle: EngineHandle { cmd_tx },
        event_rx,
        thread: join_handle,
    })
}

impl Engine {
    fn initialize(&mut self) {
        self.rebuild_runtimes(true);
        self.emit_sources_updated();
        self.emit_counts();
        self.push_ticker_views();

        // Stagger initial background refresh of enabled sources
        let now = Instant::now();
        let mut offset_ms = 500u64;
        for s in self.settings.sources.clone() {
            if !s.enabled {
                continue;
            }
            if let Some(rt) = self.runtimes.get_mut(&s.id) {
                rt.next_due = now + Duration::from_millis(offset_ms);
            }
            offset_ms += 450;
        }

        let now_ts = chrono::Utc::now().timestamp();
        if let Ok(removed) =
            self.storage
                .cleanup_old(self.settings.effective_retention_days(), now_ts, 25_000)
        {
            if removed > 0 {
                self.emit_counts();
            }
        }
    }

    fn rebuild_runtimes(&mut self, stagger_initial: bool) {
        let now = Instant::now();
        let valid_ids: HashSet<&str> = self
            .settings
            .sources
            .iter()
            .map(|s| s.id.as_str())
            .collect();
        self.runtimes.retain(|k, _| valid_ids.contains(k.as_str()));
        for (i, s) in self.settings.sources.iter().enumerate() {
            self.runtimes.entry(s.id.clone()).or_insert_with(|| {
                let initial_offset = if stagger_initial {
                    Duration::from_millis((i as u64) * 400 + 500)
                } else {
                    Duration::from_secs(3)
                        + Duration::from_millis(deterministic_jitter_ms(&s.id, 20_000))
                };
                SourceRuntime {
                    next_due: now + initial_offset,
                    last_attempt: None,
                }
            });
        }
    }

    async fn run(&mut self) {
        let mut tick = tokio::time::interval(Duration::from_millis(350));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_cleanup_hour: i64 = chrono::Utc::now().timestamp() / 3600;
        // Force first tick immediate
        tokio::time::sleep(Duration::from_millis(10)).await;

        loop {
            tokio::select! {
                cmd_opt = self.cmd_rx.recv() => {
                    match cmd_opt {
                        Some(cmd) => {
                            if matches!(cmd, AppCommand::Shutdown) {
                                break;
                            }
                            self.handle_command(cmd).await;
                        }
                        None => break,
                    }
                }
                _ = tick.tick() => {
                    self.process_completed_fetches();
                    self.process_completed_add_sources();
                    self.poll_due_sources();
                    self.prune_expired_periodically(&mut last_cleanup_hour);
                }
            }
        }
    }

    fn poll_due_sources(&mut self) {
        if let Some(until) = self.paused_network_until {
            if Instant::now() < until {
                return;
            }
            self.paused_network_until = None;
            self.network_down = false;
            self.emit_status("正在探测网络连接，后台自动恢复更新…", false);
        }

        let now = Instant::now();
        let enabled_ids: HashSet<&str> = self
            .settings
            .sources
            .iter()
            .filter(|s| s.enabled)
            .map(|s| s.id.as_str())
            .collect();
        let mut due_ids: Vec<(String, Instant)> = self
            .runtimes
            .iter()
            .filter(|(id, rt)| {
                enabled_ids.contains(id.as_str())
                    && rt.next_due <= now
                    && !self.fetching.contains(*id)
            })
            .map(|(k, rt)| (k.clone(), rt.next_due))
            .collect();
        // Oldest overdue first so long-backoff or newly enabled sources don't starve.
        due_ids.sort_by_key(|(_, due)| *due);

        for (id, _) in due_ids.into_iter().take(4) {
            self.spawn_fetch_task(&id, false);
        }
    }

    fn spawn_fetch_task(&mut self, source_id: &str, manual: bool) {
        let Some(src) = self
            .settings
            .sources
            .iter()
            .find(|s| s.id == source_id)
            .cloned()
        else {
            return;
        };
        if self.fetching.contains(&src.id) {
            return;
        }
        if !src.enabled && !manual {
            return;
        }

        self.fetching.insert(src.id.clone());
        if let Some(rt) = self.runtimes.get_mut(&src.id) {
            rt.last_attempt = Some(Instant::now());
            // Advance next_due so polling doesn't re-enqueue while fetching
            rt.next_due = Instant::now() + Duration::from_secs(src.effective_interval_secs());
        }

        let _ = self.event_tx.send(AppEvent::SourcesUpdated {
            sources: self.build_source_status(),
            settings: self.settings.clone(),
        });

        let fetcher = self.fetcher.clone();
        let completed = Arc::clone(&self.completed);
        let id = src.id.clone();
        let epoch = self.epoch;
        tokio::spawn(async move {
            let res = run_fetch_and_parse(&fetcher, &src).await;
            completed.lock().unwrap().push((id, epoch, res));
        });
    }

    async fn handle_command(&mut self, cmd: AppCommand) {
        match cmd {
            AppCommand::RefreshSource(id) => {
                self.paused_network_until = None;
                self.spawn_fetch_task(&id, true);
            }
            AppCommand::RefreshAll => {
                self.paused_network_until = None;
                self.network_down = false;
                // Invalidate in-flight fetches started with an old proxy/fetcher config.
                self.epoch = self.epoch.wrapping_add(1);
                let ids: Vec<String> = self
                    .settings
                    .sources
                    .iter()
                    .filter(|s| s.enabled)
                    .map(|s| s.id.clone())
                    .collect();
                let mut immediate = 0;
                for (idx, id) in ids.into_iter().enumerate() {
                    if immediate < 4 {
                        self.spawn_fetch_task(&id, true);
                        immediate += 1;
                    } else if let Some(rt) = self.runtimes.get_mut(&id) {
                        rt.next_due =
                            Instant::now() + Duration::from_millis(700 * (idx as u64 - 3));
                    }
                }
                self.emit_status("已开始后台刷新启用的资讯源", false);
            }
            AppCommand::AddSource {
                name,
                url,
                category,
            } => {
                self.start_add_source(name, url, category);
            }
            AppCommand::RemoveSource(id) => {
                self.settings.sources.retain(|s| s.id != id);
                self.runtimes.remove(&id);
                let _ = self.save_settings();
                self.emit_sources_updated();
                self.emit_status("已移除资讯源（已缓存文章保留）", false);
            }
            AppCommand::ToggleSource(id, enabled) => {
                if let Some(s) = self.settings.sources.iter_mut().find(|s| s.id == id) {
                    s.enabled = enabled;
                    if enabled && let Some(rt) = self.runtimes.get_mut(&id) {
                        rt.next_due = Instant::now();
                    }
                    let _ = self.save_settings();
                    self.emit_sources_updated();
                }
            }
            AppCommand::ToggleFlag { id, flag } => {
                let uf = match flag {
                    FlagKind::Read => UserFlag::Read,
                    FlagKind::Favorite => UserFlag::Favorite,
                    FlagKind::ReadLater => UserFlag::ReadLater,
                };
                let _ = self.storage.toggle_flag(&id, uf);
                self.push_ticker_views();
                self.emit_counts();
                let _ = self.event_tx.send(AppEvent::MainListInvalidated);
            }
            AppCommand::MarkRead { id } => {
                let _ = self.storage.set_flag(&id, UserFlag::Read, true);
                self.push_ticker_views();
                self.emit_counts();
                let _ = self.event_tx.send(AppEvent::MainListInvalidated);
            }
            AppCommand::MarkAllRead(category) => {
                let n = self.storage.mark_all_read(category.as_deref()).unwrap_or(0);
                self.push_ticker_views();
                self.emit_counts();
                let _ = self.event_tx.send(AppEvent::MainListInvalidated);
                self.emit_status(&format!("已将 {n} 条资讯标记为已读"), false);
            }
            AppCommand::Query { query, target } => {
                self.execute_query(&query, target);
            }
            AppCommand::ReloadSettings(new_settings) => {
                self.apply_settings(new_settings);
            }
            AppCommand::ExportSourcesTo(path) => {
                let (ok, message) = match export_sources_toml(&self.settings.sources, &path) {
                    Ok(()) => (
                        true,
                        format!(
                            "已导出 {} 个资讯源到 {}",
                            self.settings.sources.len(),
                            path.display()
                        ),
                    ),
                    Err(e) => (false, format!("导出失败：{e}")),
                };
                let _ = self
                    .event_tx
                    .send(AppEvent::ImportExportResult { ok, message });
            }
            AppCommand::ImportSourcesFrom(path) => match import_sources_toml(&path) {
                Ok(imported) => {
                    let count = imported.len();
                    let mut touched_ids = Vec::new();
                    for src in imported {
                        if let Some(existing) = self
                            .settings
                            .sources
                            .iter_mut()
                            .find(|s| s.url == src.url || s.id == src.id)
                        {
                            existing.enabled = true;
                            existing.name = src.name.clone();
                            existing.category = src.category.clone();
                            existing.priority = src.priority;
                            touched_ids.push(existing.id.clone());
                        } else {
                            touched_ids.push(src.id.clone());
                            self.settings.sources.push(src);
                        }
                    }
                    self.rebuild_runtimes(false);
                    for (i, id) in touched_ids.iter().enumerate() {
                        if let Some(rt) = self.runtimes.get_mut(id) {
                            rt.next_due = Instant::now() + Duration::from_millis(150 * i as u64);
                        }
                    }
                    let _ = self.save_settings();
                    self.emit_sources_updated();
                    let _ = self.event_tx.send(AppEvent::ImportExportResult {
                        ok: true,
                        message: format!("成功导入 {count} 个资讯源，正在后台拉取"),
                    });
                }
                Err(e) => {
                    let _ = self.event_tx.send(AppEvent::ImportExportResult {
                        ok: false,
                        message: format!("导入失败：{e}"),
                    });
                }
            },
            AppCommand::ReloadUiSettings(s) => {
                self.settings.ticker_interval_secs = s.ticker_interval_secs;
                self.settings.pause_on_hover = s.pause_on_hover;
                self.settings.ticker_always_on_top = s.ticker_always_on_top;
                self.settings.ticker_opacity = s.ticker_opacity;
                self.settings.show_ticker = s.show_ticker;
                self.settings.ticker_width = s.ticker_width;
                self.settings.retention_days = s.retention_days;
                self.settings.ticker_position = s.ticker_position;
            }
            AppCommand::Shutdown => {}
        }
    }

    /// Persist engine state (sources + their fetch metadata) without clobbering UI-owned settings
    /// that the UI thread may have written to disk since the engine's last snapshot.
    fn save_settings(&self) {
        let mut merged = self.settings.clone();
        if let Ok(disk) = AppSettings::load(&self.settings_path) {
            merged.ticker_interval_secs = disk.ticker_interval_secs;
            merged.pause_on_hover = disk.pause_on_hover;
            merged.ticker_always_on_top = disk.ticker_always_on_top;
            merged.ticker_opacity = disk.ticker_opacity;
            merged.ticker_width = disk.ticker_width;
            merged.show_ticker = disk.show_ticker;
            merged.start_minimized = disk.start_minimized;
            merged.launch_on_startup = disk.launch_on_startup;
            merged.ticker_position = disk.ticker_position;
        }
        let _ = merged.save(&self.settings_path);
    }

    fn apply_settings(&mut self, new_settings: AppSettings) {
        let prev_sources = std::mem::take(&mut self.settings.sources);
        let mut merged_sources = Vec::new();
        for s in &new_settings.sources {
            if let Some(prev) = prev_sources.iter().find(|p| p.id == s.id) {
                let mut merged = prev.clone();
                merged.enabled = s.enabled;
                merged.priority = s.priority;
                merged.refresh_interval_secs = s.refresh_interval_secs;
                merged.category = s.category.clone();
                merged.is_cs2 = s.is_cs2;
                merged.filter_cs2_only = s.filter_cs2_only;
                merged_sources.push(merged);
            } else {
                merged_sources.push(s.clone());
            }
        }
        let mut s = new_settings;
        s.sources = merged_sources;
        let fetch_cfg_changed = self.settings.proxy_url != s.proxy_url
            || self.settings.http_timeout_secs != s.http_timeout_secs
            || self.settings.max_feed_bytes != s.max_feed_bytes;
        self.settings = s;
        self.settings.normalize();
        if fetch_cfg_changed {
            self.epoch = self.epoch.wrapping_add(1);
            self.paused_network_until = None;
            self.network_down = false;
        }
        let _ = self.save_settings();
        self.rebuild_runtimes(false);
        if let Ok(f) = Fetcher::new(
            self.settings.http_timeout_secs,
            self.settings.max_feed_bytes,
            &self.settings.proxy_url,
        ) {
            self.fetcher = f;
        }
        self.emit_sources_updated();
        self.push_ticker_views();
    }

    fn start_add_source(&mut self, name: String, url: String, category: String) {
        let url_trim = url.trim().to_string();
        let parsed = match url::Url::parse(&url_trim) {
            Ok(p) if p.scheme() == "http" || p.scheme() == "https" => p,
            Ok(_) => {
                let _ = self.event_tx.send(AppEvent::ImportExportResult {
                    ok: false,
                    message: "添加失败：仅支持 http/https 地址".into(),
                });
                return;
            }
            Err(e) => {
                let _ = self.event_tx.send(AppEvent::ImportExportResult {
                    ok: false,
                    message: format!("添加失败：URL 无效: {e}"),
                });
                return;
            }
        };
        if self.settings.sources.iter().any(|s| s.url == url_trim) {
            let _ = self.event_tx.send(AppEvent::ImportExportResult {
                ok: false,
                message: "添加失败：该订阅地址已存在".into(),
            });
            return;
        }

        self.adding_sources += 1;
        self.emit_status("正在验证自定义订阅源…", false);
        let fetcher = self.fetcher.clone();
        let slot = Arc::clone(&self.add_completed);
        tokio::spawn(async move {
            let res = async {
                let outcome = fetcher
                    .fetch_feed(&url_trim, None, None)
                    .await
                    .map_err(|e| e.message)?;
                let FetchOutcome::Success {
                    body,
                    content_type,
                    etag,
                    last_modified,
                    ..
                } = outcome
                else {
                    return Err("服务器返回 304，首次添加无法验证内容".to_string());
                };
                let id = format!("custom-{}", short_hash(&url_trim));
                let src = SourceConfig {
                    id,
                    name: if name.trim().is_empty() {
                        parsed.host_str().unwrap_or("自定义源").to_string()
                    } else {
                        name.trim().to_string()
                    },
                    url: url_trim.clone(),
                    category: if category.trim().is_empty() {
                        "科技".into()
                    } else {
                        category.trim().to_string()
                    },
                    enabled: true,
                    priority: 60,
                    refresh_interval_secs: 600,
                    interest_weight: 1.0,
                    is_cs2: category.trim() == crate::model::category::CS2,
                    filter_cs2_only: false,
                    etag: etag.clone(),
                    last_modified: last_modified.clone(),
                    last_fetched_at: None,
                    last_success_at: None,
                    last_error: None,
                    consecutive_failures: 0,
                };
                let articles =
                    parse_feed(&src, &body, content_type.as_deref()).map_err(|e| e.to_string())?;
                Ok((src, articles, etag, last_modified))
            }
            .await;
            slot.lock().unwrap().push(res);
        });
    }

    fn process_completed_add_sources(&mut self) {
        let batch: Vec<AddSourceResult> = {
            let mut guard = self.add_completed.lock().unwrap();
            std::mem::take(&mut *guard)
        };
        for res in batch {
            self.adding_sources = self.adding_sources.saturating_sub(1);
            match res {
                Ok((mut src, articles, _etag, _lm)) => {
                    let parsed_count = articles.len();
                    match self.storage.ingest_articles(&articles) {
                        Ok(ingested) => {
                            let now_ts = chrono::Utc::now().timestamp();
                            src.last_success_at = Some(now_ts);
                            src.last_fetched_at = Some(now_ts);
                            let message = format!(
                                "已添加订阅源并解析 {parsed_count} 条（新增 {} 条）",
                                ingested.inserted
                            );
                            self.settings.sources.push(src.clone());
                            let _ = self.save_settings();
                            self.rebuild_runtimes(false);
                            if let Some(rt) = self.runtimes.get_mut(&src.id) {
                                rt.next_due = Instant::now() + Duration::from_secs(600);
                            }
                            self.emit_sources_updated();
                            self.emit_counts();
                            self.push_ticker_views();
                            let _ = self.event_tx.send(AppEvent::MainListInvalidated);
                            let _ = self
                                .event_tx
                                .send(AppEvent::ImportExportResult { ok: true, message });
                        }
                        Err(e) => {
                            let _ = self.event_tx.send(AppEvent::ImportExportResult {
                                ok: false,
                                message: format!("写入数据库失败：{e}"),
                            });
                        }
                    }
                }
                Err(e) => {
                    let message = format!("添加失败：{e}");
                    self.emit_status(&message, true);
                    let _ = self
                        .event_tx
                        .send(AppEvent::ImportExportResult { ok: false, message });
                }
            }
        }
    }

    fn execute_query(&self, query: &ArticleQuery, kind: QueryTarget) {
        let prio_map: HashMap<String, i32> = self
            .settings
            .sources
            .iter()
            .map(|s| (s.id.clone(), s.priority))
            .collect();
        let cs2_map: HashMap<String, bool> = self
            .settings
            .sources
            .iter()
            .map(|s| (s.id.clone(), s.is_cs2))
            .collect();
        let focus: &[&str] = if kind == QueryTarget::MainList
            && matches!(query.filter, FeedFilter::All)
            && query.search.trim().is_empty()
        {
            &[crate::model::category::CS2, crate::model::category::ESPORTS]
        } else {
            &[]
        };
        let mut items = self
            .storage
            .query_articles_with_focus(query, &prio_map, focus)
            .unwrap_or_default();
        if kind == QueryTarget::TickerPool {
            let now_ts = chrono::Utc::now().timestamp();
            let weights = self.settings.clone();
            for item in &mut items {
                let prio = prio_map.get(&item.source_id).copied().unwrap_or(50);
                let is_cs2_source = cs2_map.get(&item.source_id).copied().unwrap_or(false);
                item.score = crate::pipeline::compute_ticker_score(
                    item.published_at,
                    prio,
                    &item.category,
                    item.is_read,
                    &weights,
                    now_ts,
                    is_cs2_source,
                );
            }
            items = rank_for_ticker(items, &self.settings, now_ts, 60);
        }
        let _ = self.event_tx.send(AppEvent::ListUpdated {
            target: kind,
            items,
        });
    }

    fn push_ticker_views(&self) {
        self.execute_query(
            &ArticleQuery {
                filter: FeedFilter::All,
                search: String::new(),
                limit: 250,
                offset: 0,
            },
            QueryTarget::TickerPool,
        );
        // Query CS2 separately so high-frequency general feeds (ithome, chinanews) cannot crowd
        // CS2 out of a raw "newest 150" window before pick_cs2_first_recent runs.
        let cs2_pool = self
            .storage
            .query_articles(
                &ArticleQuery {
                    filter: FeedFilter::Category(crate::model::category::CS2.into()),
                    search: String::new(),
                    limit: 60,
                    offset: 0,
                },
                &HashMap::new(),
            )
            .unwrap_or_default();
        let mut recent = cs2_pool;
        let other = self
            .storage
            .query_articles(
                &ArticleQuery {
                    filter: FeedFilter::All,
                    search: String::new(),
                    limit: 150,
                    offset: 0,
                },
                &HashMap::new(),
            )
            .unwrap_or_default();
        recent.extend(other);
        recent = crate::pipeline::pick_cs2_first_recent(recent, 10, 3, 6);
        let _ = self.event_tx.send(AppEvent::ListUpdated {
            target: QueryTarget::TickerRecent,
            items: recent,
        });
    }

    fn process_completed_fetches(&mut self) {
        let batch: Vec<(String, u64, FetchTaskResult)> = {
            let mut guard = self.completed.lock().unwrap();
            std::mem::take(&mut *guard)
        };
        if batch.is_empty() {
            return;
        }

        let mut retry_now: Vec<String> = Vec::new();
        for (source_id, task_epoch, res) in batch {
            self.fetching.remove(&source_id);
            if task_epoch != self.epoch {
                // Result was produced by an obsolete fetcher/proxy or superseded by an explicit
                // manual refresh. Do not poison source error/backoff state; fetch again right away.
                let still_enabled = self
                    .settings
                    .sources
                    .iter()
                    .any(|s| s.id == source_id && s.enabled);
                if still_enabled {
                    retry_now.push(source_id);
                }
                continue;
            }
            let now_ts = chrono::Utc::now().timestamp();
            let interval = self
                .settings
                .sources
                .iter()
                .find(|s| s.id == source_id)
                .map(|s| s.effective_interval_secs())
                .unwrap_or(600);

            match res {
                FetchTaskResult::NotModified {
                    etag,
                    last_modified,
                } => {
                    if let Some(s) = self.settings.sources.iter_mut().find(|s| s.id == source_id) {
                        s.last_fetched_at = Some(now_ts);
                        s.last_success_at = Some(now_ts);
                        s.last_error = None;
                        s.consecutive_failures = 0;
                        if etag.is_some() {
                            s.etag = etag;
                        }
                        if last_modified.is_some() {
                            s.last_modified = last_modified;
                        }
                    }
                    self.schedule_next(&source_id, interval, 0);
                    self.network_down = false;
                    let name = self.source_name(&source_id);
                    let _ = self.event_tx.send(AppEvent::RefreshFinished {
                        source_id,
                        source_name: name,
                        new_count: 0,
                        ok: true,
                        message: "内容无变化 (304)".into(),
                    });
                }
                FetchTaskResult::Parsed {
                    articles,
                    etag,
                    last_modified,
                } => {
                    let parsed_count = articles.len();
                    let inserted = self
                        .storage
                        .ingest_articles(&articles)
                        .map(|r| r.inserted)
                        .unwrap_or(0);
                    if let Some(s) = self.settings.sources.iter_mut().find(|s| s.id == source_id) {
                        s.last_fetched_at = Some(now_ts);
                        s.last_success_at = Some(now_ts);
                        s.last_error = None;
                        s.consecutive_failures = 0;
                        if etag.is_some() {
                            s.etag = etag;
                        }
                        if last_modified.is_some() {
                            s.last_modified = last_modified;
                        }
                    }
                    self.schedule_next(&source_id, interval, 0);
                    if self.network_down {
                        self.network_down = false;
                        self.emit_status("网络已恢复，资讯缓存已自动更新", false);
                    }
                    let name = self.source_name(&source_id);
                    let _ = self.event_tx.send(AppEvent::RefreshFinished {
                        source_id,
                        source_name: name,
                        new_count: inserted,
                        ok: true,
                        message: format!("解析 {parsed_count} 条，新增 {inserted} 条"),
                    });
                }
                FetchTaskResult::Error {
                    message,
                    network_down,
                    retryable,
                } => {
                    let failures = {
                        let mut fcount = 1u32;
                        if let Some(s) =
                            self.settings.sources.iter_mut().find(|s| s.id == source_id)
                        {
                            s.last_fetched_at = Some(now_ts);
                            s.consecutive_failures = s.consecutive_failures.saturating_add(1);
                            s.last_error = Some(message.clone());
                            fcount = s.consecutive_failures;
                        }
                        fcount
                    };

                    // Backoff: 1m, 2m, 4m, 8m, ... capped at min(interval, 3600s) and at most 30m.
                    // Never back off less than a normal refresh interval after recovery: success resets failures=0.
                    let cap = interval.min(1800).max(60);
                    let backoff_secs = if retryable {
                        let base = 60u64;
                        let factor = 1u64 << failures.saturating_sub(1).min(6);
                        (base * factor).min(cap)
                    } else {
                        // Non-retryable (HTML page, 404, parse error): retry after normal interval (at most hourly)
                        interval.min(3600)
                    };
                    self.schedule_next(&source_id, backoff_secs, failures as u64 * 7_000);

                    let mut global_net_down = false;
                    if network_down {
                        let net_errs = self
                            .settings
                            .sources
                            .iter()
                            .filter(|s| {
                                s.enabled
                                    && s.last_error.as_deref().is_some_and(|m| {
                                        m.contains("无法连接") || m.contains("请求超时")
                                    })
                            })
                            .count();
                        if net_errs >= 3 {
                            global_net_down = true;
                            if !self.network_down {
                                self.emit_status(
                                    "网络连接异常，当前展示本地缓存；恢复后自动更新",
                                    true,
                                );
                            }
                            self.network_down = true;
                            self.paused_network_until =
                                Some(Instant::now() + Duration::from_secs(60));
                        }
                    }
                    let _ = global_net_down;

                    let name = self.source_name(&source_id);
                    let _ = self.event_tx.send(AppEvent::RefreshFinished {
                        source_id,
                        source_name: name,
                        new_count: 0,
                        ok: false,
                        message,
                    });
                }
            }
        }

        for id in retry_now {
            self.spawn_fetch_task(&id, true);
        }

        let _ = self.save_settings();
        self.emit_sources_updated();
        self.emit_counts();
        self.push_ticker_views();
        let _ = self.event_tx.send(AppEvent::MainListInvalidated);
    }

    fn schedule_next(&mut self, id: &str, delay_secs: u64, jitter_ms: u64) {
        if let Some(rt) = self.runtimes.get_mut(id) {
            rt.next_due =
                Instant::now() + Duration::from_secs(delay_secs) + Duration::from_millis(jitter_ms);
        }
    }

    fn source_name(&self, id: &str) -> String {
        self.settings
            .sources
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| id.to_string())
    }

    fn build_source_status(&self) -> Vec<SourceStatusView> {
        let counts = self.storage.count_by_source().unwrap_or_default();
        merge_source_status(&self.settings.sources, &self.fetching, &counts)
    }

    fn emit_sources_updated(&self) {
        let _ = self.event_tx.send(AppEvent::SourcesUpdated {
            sources: self.build_source_status(),
            settings: self.settings.clone(),
        });
    }

    fn emit_counts(&self) {
        let total = self.storage.count_articles().unwrap_or(0);
        let unread = self.storage.count_where_unread().unwrap_or(0);
        let favorites = self.storage.count_where_favorite().unwrap_or(0);
        let db_bytes = self.storage.db_file_size_bytes();
        let _ = self.event_tx.send(AppEvent::ArticleCounts {
            total,
            favorites,
            unread,
            db_bytes,
        });
    }

    fn emit_status(&self, text: &str, is_error: bool) {
        let _ = self.event_tx.send(AppEvent::StatusMessage {
            text: text.to_string(),
            is_error,
        });
    }

    fn prune_expired_periodically(&mut self, last_cleanup_hour: &mut i64) {
        let now_ts = chrono::Utc::now().timestamp();
        let hour = now_ts / 3600;
        if *last_cleanup_hour != hour {
            *last_cleanup_hour = hour;
            if let Ok(n) =
                self.storage
                    .cleanup_old(self.settings.effective_retention_days(), now_ts, 25_000)
                && n > 0
            {
                self.emit_counts();
                self.push_ticker_views();
                let _ = self.event_tx.send(AppEvent::MainListInvalidated);
            }
        }
    }
}

async fn run_fetch_and_parse(fetcher: &Fetcher, src: &SourceConfig) -> FetchTaskResult {
    match fetcher
        .fetch_feed(&src.url, src.etag.as_deref(), src.last_modified.as_deref())
        .await
    {
        Ok(FetchOutcome::NotModified {
            etag,
            last_modified,
        }) => FetchTaskResult::NotModified {
            etag,
            last_modified,
        },
        Ok(FetchOutcome::Success {
            body,
            content_type,
            etag,
            last_modified,
            ..
        }) => match parse_feed(src, &body, content_type.as_deref()) {
            Ok(articles) => FetchTaskResult::Parsed {
                articles,
                etag,
                last_modified,
            },
            Err(e) => FetchTaskResult::Error {
                message: format!("解析失败：{e}"),
                network_down: false,
                retryable: false,
            },
        },
        Err(e) => FetchTaskResult::Error {
            message: e.message,
            network_down: e.is_network_down,
            retryable: e.retryable,
        },
    }
}

fn deterministic_jitter_ms(key: &str, max_ms: u64) -> u64 {
    if max_ms == 0 {
        return 0;
    }
    let h = short_hash(key);
    u64::from_str_radix(&h[..8], 16).unwrap_or(0) % max_ms
}

fn short_hash(s: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(s.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn export_sources_toml(sources: &[SourceConfig], path: &std::path::Path) -> Result<(), String> {
    #[derive(serde::Serialize)]
    struct Export<'a> {
        sources: Vec<&'a SourceConfig>,
    }
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    let s = toml::to_string_pretty(&Export {
        sources: sources.iter().collect(),
    })
    .map_err(|e| e.to_string())?;
    std::fs::write(path, s).map_err(|e| e.to_string())
}

pub fn import_sources_toml(path: &std::path::Path) -> Result<Vec<SourceConfig>, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let text = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    #[derive(serde::Deserialize)]
    struct Wrap {
        sources: Vec<SourceConfig>,
    }
    if let Ok(w) = toml::from_str::<Wrap>(&text) {
        validate_imported_sources(w.sources)
    } else if let Ok(list) = toml::from_str::<Vec<SourceConfig>>(&text) {
        validate_imported_sources(list)
    } else {
        Err("TOML 格式不正确，未找到 [[sources]] 列表".into())
    }
}

fn validate_imported_sources(sources: Vec<SourceConfig>) -> Result<Vec<SourceConfig>, String> {
    let mut out = Vec::new();
    for mut s in sources {
        let u = url::Url::parse(&s.url).map_err(|e| format!("无效 URL {}: {}", s.url, e))?;
        if u.scheme() != "http" && u.scheme() != "https" {
            continue;
        }
        s.id = if s.id.trim().is_empty() {
            format!("imported-{}", &short_hash(&s.url)[..12])
        } else {
            s.id
        };
        s.refresh_interval_secs = s.refresh_interval_secs.clamp(60, 86_400);
        s.etag = None;
        s.last_modified = None;
        s.last_error = None;
        out.push(s);
        if out.len() >= 100 {
            break;
        }
    }
    if out.is_empty() {
        return Err("文件中没有可用的资讯源".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::default_sources;

    #[test]
    fn export_import_roundtrip_and_validation() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sources.toml");
        let sources: Vec<SourceConfig> = default_sources().into_iter().take(3).collect();
        export_sources_toml(&sources, &p).unwrap();
        let loaded = import_sources_toml(&p).unwrap();
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[0].url, sources[0].url);
        assert!(loaded[0].etag.is_none());

        // BOM-prefixed TOML from Windows Notepad parses too.
        let mut bom_text = String::from("\u{feff}");
        bom_text.push_str(&std::fs::read_to_string(&p).unwrap());
        std::fs::write(&p, bom_text).unwrap();
        assert_eq!(import_sources_toml(&p).unwrap().len(), 3);

        // Non-http schemes filtered out; all-invalid import errors cleanly.
        std::fs::write(
            &p,
            "[[sources]]\nid=\"x\"\nname=\"x\"\nurl=\"file:///C:/a.xml\"\n",
        )
        .unwrap();
        assert!(import_sources_toml(&p).is_err());
        std::fs::write(&p, "not valid toml ===").unwrap();
        assert!(import_sources_toml(&p).is_err());
    }
}
