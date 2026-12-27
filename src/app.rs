//! Application coordinator: Slint windows, tray, UI timers, and background engine bridge.

use crate::config::{AppPaths, AppSettings};
use crate::model::{ArticleQuery, ArticleView, FeedFilter, SourceStatusView, category};
use crate::platform::{format_relative_time, now_unix_secs, open_in_browser, set_autostart};
use crate::scheduler::{AppCommand, AppEvent, EngineHandle, FlagKind, QueryTarget, spawn_engine};
use crate::{AppTray, ArticleRow, CategoryRow, MainWindow, SourceRow, Theme, TickerWindow, UiBridge};
use raw_window_handle::HasWindowHandle;
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

/// Ticker window logical heights; must match ui/ticker.slint preferred-height.
const TICKER_H_COLLAPSED: f32 = 44.0;
const TICKER_H_EXPANDED: f32 = 392.0;

/// UI-only preferences persisted separately from settings.toml so frontend changes
/// never touch the content/settings pipeline owned by the backend.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct UiPrefs {
    light_mode: bool,
}

impl Default for UiPrefs {
    fn default() -> Self {
        // White minimalist UI is the default look; dark remains available in settings.
        Self { light_mode: true }
    }
}

#[derive(Debug, Clone)]
pub struct UiFilterState {
    pub filter: FeedFilter,
    pub label: String,
    pub search: String,
}

impl Default for UiFilterState {
    fn default() -> Self {
        Self {
            filter: FeedFilter::All,
            label: "全部".into(),
            search: String::new(),
        }
    }
}

pub struct AppContext {
    pub paths: AppPaths,
    pub engine: EngineHandle,
    pub ticker: TickerWindow,
    pub main: MainWindow,
    pub tray: AppTray,
    pub settings: Rc<RefCell<AppSettings>>,
    pub ticker_recent: Rc<RefCell<Vec<ArticleView>>>,
    pub ticker_pool: Rc<RefCell<Vec<ArticleView>>>,
    pub main_items: Rc<RefCell<Vec<ArticleView>>>,
    pub sources: Rc<RefCell<Vec<SourceStatusView>>>,
    pub filter_state: Rc<RefCell<UiFilterState>>,
    pub settings_dirty: Rc<Cell<bool>>,
    pub quitting: Rc<Cell<bool>>,
    /// Shared rotation accumulator so manual stepping can reset the auto-rotation countdown.
    pub rotation_elapsed_ms: Rc<Cell<u64>>,
    /// Ticker y position before expanding, restored on collapse.
    pub pre_expand_y: Rc<Cell<Option<i32>>>,
}

pub fn run_app() -> Result<(), Box<dyn std::error::Error>> {
    let paths = AppPaths::discover();
    paths.ensure_dirs()?;
    init_tracing(&paths.log_path);

    let mut settings = match AppSettings::load(&paths.settings_path) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("failed to load settings.toml ({e}); falling back to defaults");
            AppSettings::default()
        }
    };
    settings.normalize();
    // Reconcile launch_on_startup with registry if platform supports it
    let _ = set_autostart(settings.launch_on_startup);

    let channels = spawn_engine(
        settings.clone(),
        paths.settings_path.clone(),
        paths.db_path.clone(),
    )?;

    let ticker = TickerWindow::new()?;
    let main = MainWindow::new()?;
    let tray = AppTray::new()?;

    let ctx = Rc::new(AppContext {
        paths,
        engine: channels.handle.clone(),
        ticker: ticker.clone_strong(),
        main: main.clone_strong(),
        tray: tray.clone_strong(),
        settings: Rc::new(RefCell::new(settings.clone())),
        ticker_recent: Rc::new(RefCell::new(Vec::new())),
        ticker_pool: Rc::new(RefCell::new(Vec::new())),
        main_items: Rc::new(RefCell::new(Vec::new())),
        sources: Rc::new(RefCell::new(Vec::new())),
        filter_state: Rc::new(RefCell::new(UiFilterState::default())),
        settings_dirty: Rc::new(Cell::new(false)),
        quitting: Rc::new(Cell::new(false)),
        rotation_elapsed_ms: Rc::new(Cell::new(0)),
        pre_expand_y: Rc::new(Cell::new(None)),
    });

    setup_bridge(&ctx);
    setup_windows(&ctx);
    setup_tray(&ctx);
    setup_event_pump(&ctx, channels.event_rx);
    setup_window_pollers(&ctx);

    // Initial properties and models
    apply_settings_to_ui(&ctx, &settings);
    let prefs = load_ui_prefs(&ctx);
    apply_light_mode(&ctx, prefs.light_mode);
    refresh_categories_model(&ctx);
    refresh_source_rows(&ctx);

    let global = ctx.main.global::<UiBridge>();
    global.set_data_dir_text(ctx.paths.data_dir.display().to_string().into());
    global.set_status_text("正在从本地缓存加载，并后台刷新资讯源…".into());

    // Show windows according to settings
    if settings.show_ticker {
        show_ticker(&ctx, true);
    }
    if !settings.start_minimized {
        show_main(&ctx);
    }
    ctx.tray.show()?;
    // Set initial position after window exists
    position_ticker_initial(&ctx);

    crate::verify_mode::start_if_requested(&ctx);

    // Run event loop even if all windows are hidden (tray is visible and keeps loop alive, but ensure quit-on-last-window-closed doesn't fire)
    slint::run_event_loop_until_quit()?;

    // Graceful shutdown of engine
    ctx.engine.send(AppCommand::Shutdown);
    Ok(())
}

fn init_tracing(log_path: &std::path::Path) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,xw=info"));
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .ok();
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .without_time();
    if let Some(f) = file {
        builder
            .with_writer(move || FdWriter(f.try_clone().unwrap()))
            .init();
    } else {
        builder.init();
    }
}

struct FdWriter(std::fs::File);
impl std::io::Write for FdWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        std::io::Write::write(&mut self.0, buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        std::io::Write::flush(&mut self.0)
    }
}

fn to_main_rows(items: &[ArticleView]) -> Vec<ArticleRow> {
    let now = now_unix_secs();
    items
        .iter()
        .map(|a| ArticleRow {
            id: a.id.clone().into(),
            title: a.title.clone().into(),
            summary: a.summary.clone().into(),
            source: a.source_name.clone().into(),
            category: a.category.clone().into(),
            time_text: format_relative_time(a.published_at, now).into(),
            url: a.url.clone().into(),
            is_read: a.is_read,
            is_favorite: a.is_favorite,
            is_read_later: a.is_read_later,
        })
        .collect()
}

fn refresh_categories_model(ctx: &Rc<AppContext>) {
    let mut cats: Vec<String> = vec![category::ALL.to_string()];
    for c in crate::model::DEFAULT_CATEGORIES {
        cats.push(c.to_string());
    }
    for s in ctx.sources.borrow().iter() {
        if !s.category.is_empty() && !cats.contains(&s.category) {
            cats.push(s.category.clone());
        }
    }
    let pinned = &ctx.settings.borrow().pinned_categories;
    let rows: Vec<CategoryRow> = cats
        .into_iter()
        .map(|c| CategoryRow {
            pinned: pinned.contains(&c),
            label: c.into(),
        })
        .collect();
    let model = ModelRc::new(VecModel::from(rows));
    ctx.main.global::<UiBridge>().set_categories(model.clone());
    ctx.ticker.global::<UiBridge>().set_categories(model);
}

fn refresh_source_rows(ctx: &Rc<AppContext>) {
    let now = now_unix_secs();
    let mut sorted = ctx.sources.borrow().clone();
    // Show sources with errors first (enabled ones first), then enabled normal, then disabled
    sorted.sort_by(|a, b| {
        let rank = |s: &SourceStatusView| {
            if s.enabled && !s.last_error.is_empty() {
                0
            } else if s.enabled {
                1
            } else {
                2
            }
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| b.article_count.cmp(&a.article_count))
    });
    let rows: Vec<SourceRow> = sorted
        .iter()
        .map(|s| {
            let (status_text, is_error) = if s.fetching {
                ("正在刷新…".to_string(), false)
            } else if !s.last_error.is_empty() {
                let prefix = if s.enabled { "" } else { "（已停用）" };
                (
                    format!(
                        "{prefix}错误：{} · 上次成功：{}",
                        s.last_error,
                        if s.last_success_at > 0 {
                            format_relative_time(s.last_success_at, now)
                        } else {
                            "从未".into()
                        }
                    ),
                    true,
                )
            } else if !s.enabled {
                ("已停用".to_string(), false)
            } else if s.last_success_at > 0 {
                (
                    format!(
                        "正常 · 上次更新：{}",
                        format_relative_time(s.last_success_at, now)
                    ),
                    false,
                )
            } else {
                ("等待首次刷新".to_string(), false)
            };
            SourceRow {
                id: s.source_id.clone().into(),
                name: s.name.clone().into(),
                url: s.url.clone().into(),
                category: s.category.clone().into(),
                enabled: s.enabled,
                status_text: status_text.into(),
                is_error: is_error,
                article_count: s.article_count as i32,
                fetching: s.fetching,
            }
        })
        .collect();
    ctx.main
        .global::<UiBridge>()
        .set_sources(ModelRc::new(VecModel::from(rows)));
}

fn apply_settings_to_ui(ctx: &Rc<AppContext>, s: &AppSettings) {
    for win in [
        &ctx.main.global::<UiBridge>(),
        &ctx.ticker.global::<UiBridge>(),
    ] {
        win.set_ticker_visible(s.show_ticker);
        win.set_always_on_top(s.ticker_always_on_top);
        win.set_ticker_opacity(s.ticker_opacity);
        win.set_rotation_interval(s.ticker_interval_secs as i32);
        win.set_ticker_width(s.ticker_width as i32);
        win.set_autostart(s.launch_on_startup);
        win.set_retention_days(s.retention_days as i32);
        win.set_proxy_text(s.proxy_url.clone().into());
    }
}

fn ui_prefs_path(ctx: &AppContext) -> PathBuf {
    ctx.paths.data_dir.join("ui_prefs.toml")
}

fn load_ui_prefs(ctx: &AppContext) -> UiPrefs {
    std::fs::read_to_string(ui_prefs_path(ctx))
        .ok()
        .and_then(|text| toml::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_ui_prefs(ctx: &AppContext, prefs: &UiPrefs) {
    if let Ok(text) = toml::to_string_pretty(prefs) {
        let _ = std::fs::write(ui_prefs_path(ctx), text);
    }
}

/// Apply the color scheme to both windows (custom Theme colors + std-widget Palette).
fn apply_light_mode(ctx: &AppContext, light: bool) {
    ctx.main.global::<Theme>().set_light(light);
    ctx.ticker.global::<Theme>().set_light(light);
    ctx.main.global::<UiBridge>().set_light_mode(light);
    ctx.ticker.global::<UiBridge>().set_light_mode(light);
}

fn setup_bridge(ctx: &Rc<AppContext>) {
    // Helper to bind each callback onto both MainWindow's UiBridge and TickerWindow's UiBridge
    macro_rules! bind_both {
        ($method:ident, $closure:expr) => {{
            let f = $closure;
            ctx.main.global::<UiBridge>().$method(f.clone());
            ctx.ticker.global::<UiBridge>().$method(f);
        }};
    }

    bind_both!(on_filter_changed, {
        let ctx = Rc::downgrade(ctx);
        move |label: slint::SharedString| {
            if let Some(ctx) = ctx.upgrade() {
                let l = label.to_string();
                let filter = match l.as_str() {
                    "全部" => FeedFilter::All,
                    "未读" => FeedFilter::Unread,
                    "收藏" => FeedFilter::Favorites,
                    "稍后读" => FeedFilter::ReadLater,
                    cat => FeedFilter::Category(cat.to_string()),
                };
                ctx.filter_state.borrow_mut().filter = filter;
                ctx.filter_state.borrow_mut().label = l.clone();
                for win in [
                    &ctx.main.global::<UiBridge>(),
                    &ctx.ticker.global::<UiBridge>(),
                ] {
                    win.set_active_filter_label(l.clone().into());
                }
                request_main_query(&ctx);
            }
        }
    });

    bind_both!(on_search_submitted, {
        let ctx = Rc::downgrade(ctx);
        move |text: slint::SharedString| {
            if let Some(ctx) = ctx.upgrade() {
                let s = text.trim().to_string();
                ctx.filter_state.borrow_mut().search = s.clone();
                ctx.main.global::<UiBridge>().set_search_text(s.into());
                request_main_query(&ctx);
            }
        }
    });

    bind_both!(on_open_article, {
        let ctx = Rc::downgrade(ctx);
        move |idx: i32| {
            if let Some(ctx) = ctx.upgrade() {
                let items = ctx.main_items.borrow();
                if let Some(item) = items.get(idx.max(0) as usize) {
                    let id = item.id.clone();
                    let url = item.url.clone();
                    drop(items);
                    open_url_and_mark_read(&ctx, &id, &url);
                }
            }
        }
    });

    bind_both!(on_open_pool_article, {
        let ctx = Rc::downgrade(ctx);
        move |idx: i32| {
            if let Some(ctx) = ctx.upgrade() {
                let items = ctx.ticker_pool.borrow();
                if let Some(item) = items.get(idx.max(0) as usize) {
                    let id = item.id.clone();
                    let url = item.url.clone();
                    drop(items);
                    open_url_and_mark_read(&ctx, &id, &url);
                }
            }
        }
    });

    bind_both!(on_open_recent_article, {
        let ctx = Rc::downgrade(ctx);
        move |idx: i32| {
            if let Some(ctx) = ctx.upgrade() {
                let items = ctx.ticker_recent.borrow();
                if let Some(item) = items.get(idx.max(0) as usize) {
                    let id = item.id.clone();
                    let url = item.url.clone();
                    drop(items);
                    open_url_and_mark_read(&ctx, &id, &url);
                }
            }
        }
    });

    bind_both!(on_toggle_read, {
        let ctx = Rc::downgrade(ctx);
        move |idx: i32| {
            if let Some(ctx) = ctx.upgrade() {
                if let Some(id) = ctx
                    .main_items
                    .borrow()
                    .get(idx.max(0) as usize)
                    .map(|a| a.id.clone())
                {
                    ctx.engine.send(AppCommand::ToggleFlag {
                        id,
                        flag: FlagKind::Read,
                    });
                }
            }
        }
    });

    bind_both!(on_toggle_favorite, {
        let ctx = Rc::downgrade(ctx);
        move |idx: i32| {
            if let Some(ctx) = ctx.upgrade() {
                if let Some(id) = ctx
                    .main_items
                    .borrow()
                    .get(idx.max(0) as usize)
                    .map(|a| a.id.clone())
                {
                    ctx.engine.send(AppCommand::ToggleFlag {
                        id,
                        flag: FlagKind::Favorite,
                    });
                }
            }
        }
    });

    bind_both!(on_toggle_read_later, {
        let ctx = Rc::downgrade(ctx);
        move |idx: i32| {
            if let Some(ctx) = ctx.upgrade() {
                if let Some(id) = ctx
                    .main_items
                    .borrow()
                    .get(idx.max(0) as usize)
                    .map(|a| a.id.clone())
                {
                    ctx.engine.send(AppCommand::ToggleFlag {
                        id,
                        flag: FlagKind::ReadLater,
                    });
                }
            }
        }
    });

    bind_both!(on_mark_all_read, {
        let ctx = Rc::downgrade(ctx);
        move || {
            if let Some(ctx) = ctx.upgrade() {
                let cat = match &ctx.filter_state.borrow().filter {
                    FeedFilter::Category(c) => Some(c.clone()),
                    _ => None,
                };
                ctx.engine.send(AppCommand::MarkAllRead(cat));
            }
        }
    });

    bind_both!(on_refresh_all, {
        let ctx = Rc::downgrade(ctx);
        move || {
            if let Some(ctx) = ctx.upgrade() {
                ctx.main.global::<UiBridge>().set_is_refreshing(true);
                ctx.ticker.global::<UiBridge>().set_is_refreshing(true);
                ctx.engine.send(AppCommand::RefreshAll);
            }
        }
    });

    bind_both!(on_refresh_source, {
        let ctx = Rc::downgrade(ctx);
        move |id: slint::SharedString| {
            if let Some(ctx) = ctx.upgrade() {
                ctx.engine.send(AppCommand::RefreshSource(id.to_string()));
            }
        }
    });

    bind_both!(on_toggle_source, {
        let ctx = Rc::downgrade(ctx);
        move |id: slint::SharedString, enabled: bool| {
            if let Some(ctx) = ctx.upgrade() {
                ctx.engine
                    .send(AppCommand::ToggleSource(id.to_string(), enabled));
            }
        }
    });

    bind_both!(on_remove_source, {
        let ctx = Rc::downgrade(ctx);
        move |id: slint::SharedString| {
            if let Some(ctx) = ctx.upgrade() {
                ctx.engine.send(AppCommand::RemoveSource(id.to_string()));
            }
        }
    });

    bind_both!(on_add_source, {
        let ctx = Rc::downgrade(ctx);
        move |name: slint::SharedString, url: slint::SharedString, cat: slint::SharedString| {
            if let Some(ctx) = ctx.upgrade() {
                ctx.engine.send(AppCommand::AddSource {
                    name: name.to_string(),
                    url: url.to_string(),
                    category: cat.to_string(),
                });
            }
        }
    });

    bind_both!(on_export_sources, {
        let ctx = Rc::downgrade(ctx);
        move || {
            if let Some(ctx) = ctx.upgrade() {
                let path = ctx.paths.data_dir.join("sources-export.toml");
                ctx.engine.send(AppCommand::ExportSourcesTo(path));
            }
        }
    });

    bind_both!(on_import_sources, {
        let ctx = Rc::downgrade(ctx);
        move |path: slint::SharedString| {
            if let Some(ctx) = ctx.upgrade() {
                let p = PathBuf::from(path.to_string());
                ctx.engine.send(AppCommand::ImportSourcesFrom(p));
            }
        }
    });

    bind_both!(on_set_ticker_visible, {
        let ctx = Rc::downgrade(ctx);
        move |visible: bool| {
            if let Some(ctx) = ctx.upgrade() {
                set_ticker_visible_setting(&ctx, visible);
            }
        }
    });

    bind_both!(on_set_rotation_paused, {
        let ctx = Rc::downgrade(ctx);
        move |paused: bool| {
            if let Some(ctx) = ctx.upgrade() {
                set_rotation_paused(&ctx, paused);
            }
        }
    });

    bind_both!(on_set_always_on_top, {
        let ctx = Rc::downgrade(ctx);
        move |ontop: bool| {
            if let Some(ctx) = ctx.upgrade() {
                {
                    let mut s = ctx.settings.borrow_mut();
                    s.ticker_always_on_top = ontop;
                    let _ = s.save(&ctx.paths.settings_path);
                    ctx.engine.send(AppCommand::ReloadUiSettings(s.clone()));
                }
                apply_settings_to_ui(&ctx, &ctx.settings.borrow());
                if ctx.ticker.window().is_visible() {
                    let _ = ctx.ticker.show(); // re-apply window level
                }
            }
        }
    });

    bind_both!(on_set_pause_on_hover, {
        let ctx = Rc::downgrade(ctx);
        move |v: bool| {
            if let Some(ctx) = ctx.upgrade() {
                let mut s = ctx.settings.borrow_mut();
                s.pause_on_hover = v;
                let _ = s.save(&ctx.paths.settings_path);
                ctx.engine.send(AppCommand::ReloadUiSettings(s.clone()));
                drop(s);
                apply_settings_to_ui(&ctx, &ctx.settings.borrow());
            }
        }
    });

    bind_both!(on_set_ticker_opacity, {
        let ctx = Rc::downgrade(ctx);
        move |v: f32| {
            if let Some(ctx) = ctx.upgrade() {
                let mut s = ctx.settings.borrow_mut();
                s.ticker_opacity = v.clamp(0.4, 1.0);
                let _ = s.save(&ctx.paths.settings_path);
                ctx.engine.send(AppCommand::ReloadUiSettings(s.clone()));
                drop(s);
                apply_settings_to_ui(&ctx, &ctx.settings.borrow());
            }
        }
    });

    bind_both!(on_set_rotation_interval, {
        let ctx = Rc::downgrade(ctx);
        move |v: i32| {
            if let Some(ctx) = ctx.upgrade() {
                let mut s = ctx.settings.borrow_mut();
                s.ticker_interval_secs = (v as u64).clamp(5, 300);
                let _ = s.save(&ctx.paths.settings_path);
                ctx.engine.send(AppCommand::ReloadUiSettings(s.clone()));
                drop(s);
                apply_settings_to_ui(&ctx, &ctx.settings.borrow());
            }
        }
    });

    bind_both!(on_set_ticker_width, {
        let ctx = Rc::downgrade(ctx);
        move |v: i32| {
            if let Some(ctx) = ctx.upgrade() {
                let mut s = ctx.settings.borrow_mut();
                s.ticker_width = (v as u32).clamp(420, 1920);
                let _ = s.save(&ctx.paths.settings_path);
                ctx.engine.send(AppCommand::ReloadUiSettings(s.clone()));
                let width_now = s.ticker_width;
                drop(s);
                ctx.ticker
                    .global::<UiBridge>()
                    .set_ticker_width(width_now as i32);
                ctx.main
                    .global::<UiBridge>()
                    .set_ticker_width(width_now as i32);
                set_ticker_width(&ctx);
            }
        }
    });

    bind_both!(on_set_autostart, {
        let ctx = Rc::downgrade(ctx);
        move |v: bool| {
            if let Some(ctx) = ctx.upgrade() {
                match set_autostart(v) {
                    Ok(()) => {
                        let mut s = ctx.settings.borrow_mut();
                        s.launch_on_startup = v;
                        let _ = s.save(&ctx.paths.settings_path);
                        ctx.engine.send(AppCommand::ReloadUiSettings(s.clone()));
                        drop(s);
                        apply_settings_to_ui(&ctx, &ctx.settings.borrow());
                        set_status(
                            &ctx,
                            if v {
                                "已开启开机自动启动"
                            } else {
                                "已关闭开机自动启动"
                            },
                            false,
                        );
                    }
                    Err(e) => set_status(&ctx, &format!("设置开机启动失败：{e}"), true),
                }
            }
        }
    });

    bind_both!(on_set_retention_days, {
        let ctx = Rc::downgrade(ctx);
        move |v: i32| {
            if let Some(ctx) = ctx.upgrade() {
                let mut s = ctx.settings.borrow_mut();
                s.retention_days = (v as i64).clamp(1, 365);
                let _ = s.save(&ctx.paths.settings_path);
                ctx.engine.send(AppCommand::ReloadUiSettings(s.clone()));
                drop(s);
                apply_settings_to_ui(&ctx, &ctx.settings.borrow());
            }
        }
    });

    bind_both!(on_set_proxy, {
        let ctx = Rc::downgrade(ctx);
        move |proxy: slint::SharedString| {
            if let Some(ctx) = ctx.upgrade() {
                let p = proxy.trim().to_string();
                let new_s = {
                    let mut s = ctx.settings.borrow_mut();
                    s.proxy_url = p.clone();
                    let _ = s.save(&ctx.paths.settings_path);
                    ctx.engine.send(AppCommand::ReloadUiSettings(s.clone()));
                    s.clone()
                };
                apply_settings_to_ui(&ctx, &new_s);
                ctx.engine.send(AppCommand::ReloadSettings(new_s));
                set_status(
                    &ctx,
                    if p.is_empty() {
                        "已保存并立即切换为系统代理"
                    } else {
                        "已保存并立即应用自定义代理"
                    },
                    false,
                );
            }
        }
    });

    bind_both!(on_toggle_pinned_category, {
        let ctx = Rc::downgrade(ctx);
        move |cat: slint::SharedString| {
            if let Some(ctx) = ctx.upgrade() {
                let c = cat.to_string();
                {
                    let mut s = ctx.settings.borrow_mut();
                    if let Some(pos) = s.pinned_categories.iter().position(|x| x == &c) {
                        s.pinned_categories.remove(pos);
                    } else {
                        s.pinned_categories.push(c.clone());
                    }
                    let _ = s.save(&ctx.paths.settings_path);
                    ctx.engine.send(AppCommand::ReloadUiSettings(s.clone()));
                }
                apply_settings_to_ui(&ctx, &ctx.settings.borrow());
                refresh_categories_model(&ctx);
                ctx.engine
                    .send(AppCommand::ReloadSettings(ctx.settings.borrow().clone()));
                set_status(&ctx, &format!("已更新桌面条置顶分类：{c}"), false);
            }
        }
    });

    bind_both!(on_open_main_window, {
        let ctx = Rc::downgrade(ctx);
        move || {
            if let Some(ctx) = ctx.upgrade() {
                show_main(&ctx);
            }
        }
    });

    bind_both!(on_toggle_ticker_expand, {
        let ctx = Rc::downgrade(ctx);
        move || {
            if let Some(ctx) = ctx.upgrade() {
                let next = !ctx.ticker.get_expanded();
                set_ticker_expanded(&ctx, next);
            }
        }
    });

    bind_both!(on_set_light_mode, {
        let ctx = Rc::downgrade(ctx);
        move |light: bool| {
            if let Some(ctx) = ctx.upgrade() {
                apply_light_mode(&ctx, light);
                save_ui_prefs(&ctx, &UiPrefs { light_mode: light });
                set_status(
                    &ctx,
                    if light {
                        "已切换为浅色主题"
                    } else {
                        "已切换为深色主题"
                    },
                    false,
                );
            }
        }
    });

    bind_both!(on_step_ticker, {
        let ctx = Rc::downgrade(ctx);
        move |delta: i32| {
            if let Some(ctx) = ctx.upgrade() {
                let len = ctx.ticker_pool.borrow().len() as i32;
                if len == 0 {
                    return;
                }
                let cur = ctx.ticker.get_current_index();
                let next = ((cur + delta) % len + len) % len;
                ctx.ticker.set_current_index(next);
                // Manual stepping restarts the auto-rotation countdown.
                ctx.rotation_elapsed_ms.set(0);
            }
        }
    });
}

fn open_url_and_mark_read(ctx: &Rc<AppContext>, id: &str, url: &str) {
    if url.is_empty() {
        return;
    }
    match open_in_browser(url) {
        Ok(()) => {
            ctx.engine.send(AppCommand::MarkRead { id: id.to_string() });
        }
        Err(e) => set_status(ctx, &format!("打开原文失败：{e}"), true),
    }
}

fn request_main_query(ctx: &AppContext) {
    let st = ctx.filter_state.borrow();
    ctx.engine.send(AppCommand::Query {
        query: ArticleQuery {
            filter: st.filter.clone(),
            search: st.search.clone(),
            limit: 300,
            offset: 0,
        },
        target: QueryTarget::MainList,
    });
}

fn set_status(ctx: &AppContext, text: &str, is_error: bool) {
    for g in [
        &ctx.main.global::<UiBridge>(),
        &ctx.ticker.global::<UiBridge>(),
    ] {
        g.set_status_text(text.into());
        g.set_status_is_error(is_error);
    }
}

fn setup_windows(ctx: &Rc<AppContext>) {
    // Close main window -> hide to tray, do not quit
    let quitting = Rc::clone(&ctx.quitting);
    let main_weak = ctx.main.as_weak();
    ctx.main.window().on_close_requested(move || {
        if quitting.get() {
            return slint::CloseRequestResponse::HideWindow;
        }
        if let Some(m) = main_weak.upgrade() {
            let _ = m.hide();
        }
        slint::CloseRequestResponse::KeepWindowShown
    });

    // Ticker close (Alt+F4) -> hide ticker, keep running
    let quitting_t = Rc::clone(&ctx.quitting);
    let ticker_weak = ctx.ticker.as_weak();
    ctx.ticker.window().on_close_requested(move || {
        if quitting_t.get() {
            return slint::CloseRequestResponse::HideWindow;
        }
        if let Some(t) = ticker_weak.upgrade() {
            let _ = t.hide();
        }
        slint::CloseRequestResponse::KeepWindowShown
    });
}

fn setup_tray(ctx: &Rc<AppContext>) {
    let weak = Rc::downgrade(ctx);
    ctx.tray.on_open_main(move || {
        if let Some(ctx) = weak.upgrade() {
            show_main(&ctx);
        }
    });

    let weak = Rc::downgrade(ctx);
    ctx.tray.on_toggle_ticker(move || {
        if let Some(ctx) = weak.upgrade() {
            let next = !ctx.settings.borrow().show_ticker;
            set_ticker_visible_setting(&ctx, next);
        }
    });

    let weak = Rc::downgrade(ctx);
    ctx.tray.on_toggle_pause(move || {
        if let Some(ctx) = weak.upgrade() {
            let cur = ctx.ticker.global::<UiBridge>().get_rotation_paused();
            set_rotation_paused(&ctx, !cur);
            ctx.tray.set_status_line(if cur {
                "继续轮换".into()
            } else {
                "已暂停轮换".into()
            });
        }
    });

    let weak = Rc::downgrade(ctx);
    ctx.tray.on_refresh_all(move || {
        if let Some(ctx) = weak.upgrade() {
            ctx.engine.send(AppCommand::RefreshAll);
            set_status(&ctx, "已从托盘触发立即刷新", false);
        }
    });

    let weak = Rc::downgrade(ctx);
    ctx.tray.on_quit_app(move || {
        if let Some(ctx) = weak.upgrade() {
            quit_app(&ctx);
        }
    });

    ctx.tray.set_status_line("就绪".into());
}

fn quit_app(ctx: &Rc<AppContext>) {
    ctx.quitting.set(true);
    save_ticker_geometry(ctx);
    {
        let s = ctx.settings.borrow();
        let _ = s.save(&ctx.paths.settings_path);
        ctx.engine.send(AppCommand::ReloadUiSettings(s.clone()));
    }
    ctx.engine.send(AppCommand::Shutdown);
    let _ = ctx.main.hide();
    let _ = ctx.ticker.hide();
    let _ = ctx.tray.hide();
    let _ = slint::quit_event_loop();
}

fn set_rotation_paused(ctx: &AppContext, paused: bool) {
    ctx.main.global::<UiBridge>().set_rotation_paused(paused);
    ctx.ticker.global::<UiBridge>().set_rotation_paused(paused);
}

fn set_ticker_visible_setting(ctx: &Rc<AppContext>, visible: bool) {
    {
        let mut s = ctx.settings.borrow_mut();
        s.show_ticker = visible;
        let _ = s.save(&ctx.paths.settings_path);
        ctx.engine.send(AppCommand::ReloadUiSettings(s.clone()));
    }
    apply_settings_to_ui(ctx, &ctx.settings.borrow());
    show_ticker(ctx, visible);
}

fn show_ticker(ctx: &AppContext, visible: bool) {
    if visible {
        let _ = ctx.ticker.show();
        apply_dwm_transparency(&ctx.ticker);
        position_ticker_initial(ctx);
    } else {
        let _ = ctx.ticker.hide();
    }
}

fn show_main(ctx: &AppContext) {
    let _ = ctx.main.show();
    request_main_query(ctx);
    bring_to_front_win32(ctx.main.window());
}

fn set_ticker_width(ctx: &AppContext) {
    let w = ctx.settings.borrow().ticker_width as f32;
    let h: f32 = if ctx.ticker.get_expanded() {
        TICKER_H_EXPANDED
    } else {
        TICKER_H_COLLAPSED
    };
    ctx.ticker
        .window()
        .set_size(slint::WindowSize::Logical(slint::LogicalSize::new(w, h)));
}

/// Clamp physical window position so the whole ticker stays inside its monitor work area.
/// All coordinates are physical pixels; work area tuples are (x, y, width, height).
fn clamp_ticker_pos(pos: (i32, i32), w: i32, h: i32) -> (i32, i32) {
    let (mx, my, mw, mh) = monitor_work_area_at(pos.0, pos.1)
        .or_else(primary_monitor_rect_physical)
        .unwrap_or((0, 0, 1920, 1040));
    let max_x = (mx + mw - w).max(mx);
    let max_y = (my + mh - h).max(my);
    (pos.0.clamp(mx, max_x), pos.1.clamp(my, max_y))
}

fn position_ticker_initial(ctx: &AppContext) {
    let (saved, logical_w) = {
        let s = ctx.settings.borrow();
        (s.ticker_position, s.ticker_width as f32)
    };
    set_ticker_width(ctx);
    let scale = ctx.ticker.window().scale_factor().max(0.5);
    let h_logical: f32 = if ctx.ticker.get_expanded() {
        TICKER_H_EXPANDED
    } else {
        TICKER_H_COLLAPSED
    };
    let phys_w = (logical_w * scale).round() as i32;
    let phys_h = (h_logical * scale).round() as i32;
    let (x, y) = if let Some((x, y)) = saved {
        clamp_ticker_pos((x, y), phys_w, phys_h)
    } else {
        // Default: top-center of primary work area, slightly below top edge
        if let Some((sx, sy, sw, _sh)) = primary_monitor_rect_physical() {
            let x = sx + ((sw - phys_w) / 2).max(0);
            let y = sy + (10.0 * scale).round() as i32;
            clamp_ticker_pos((x, y), phys_w, phys_h)
        } else {
            clamp_ticker_pos((80, 12), phys_w, phys_h)
        }
    };
    ctx.ticker
        .window()
        .set_position(slint::WindowPosition::Physical(
            slint::PhysicalPosition::new(x, y),
        ));
    tracing::debug!("ticker positioned at ({x},{y}) phys_size=({phys_w},{phys_h}) scale={scale}");
}

fn set_ticker_expanded(ctx: &Rc<AppContext>, expanded: bool) {
    // Resize immediately; the visual transition is a lightweight fade-in of the panel
    // content handled inside ticker.slint (no per-frame OS window resizing).
    let scale = ctx.ticker.window().scale_factor().max(0.5);
    let pos = ctx.ticker.window().position();
    let w_logical = ctx.ticker.window().size().width as f32 / scale;
    let h_logical: f32 = if expanded {
        TICKER_H_EXPANDED
    } else {
        TICKER_H_COLLAPSED
    };

    ctx.ticker.set_expanded(expanded);
    ctx.ticker
        .window()
        .set_size(slint::WindowSize::Logical(slint::LogicalSize::new(
            w_logical, h_logical,
        )));

    let target_h_phys = (h_logical * scale).round() as i32;
    let (mx, my, mw, mh) = monitor_work_area_at(pos.x, pos.y).unwrap_or((0, 0, 1920, 1080));
    // Clamp so the expanded list stays fully inside the monitor work area.
    let new_w = (w_logical * scale).round() as i32;
    let new_x = pos.x.clamp(mx, (mx + mw - new_w).max(mx));
    let new_y = if expanded {
        ctx.pre_expand_y.set(Some(pos.y));
        if pos.y + target_h_phys > my + mh - 8 {
            (my + mh - 8 - target_h_phys).max(my)
        } else {
            pos.y
        }
    } else {
        // Restore the pre-expand position (clamped for the collapsed height).
        let restore = ctx.pre_expand_y.take().unwrap_or(pos.y);
        restore.clamp(my, (my + mh - target_h_phys).max(my))
    };
    ctx.ticker
        .window()
        .set_position(slint::WindowPosition::Physical(
            slint::PhysicalPosition::new(new_x, new_y),
        ));
}

fn setup_window_pollers(ctx: &Rc<AppContext>) {
    // Persist ticker position if user dragged it (every 5s check)
    let last_saved_pos = Rc::new(Cell::new((0i32, 0i32)));
    let ctx_rc = Rc::clone(ctx);
    let timer = Rc::new(slint::Timer::default());
    {
        let timer_c = Rc::clone(&timer);
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(5),
            move || {
                if !ctx_rc.ticker.window().is_visible() {
                    return;
                }
                let pos = ctx_rc.ticker.window().position();
                if pos.x != 0 || pos.y != 0 {
                    if last_saved_pos.get() != (pos.x, pos.y) {
                        last_saved_pos.set((pos.x, pos.y));
                        save_ticker_geometry(&ctx_rc);
                    }
                }
                let _ = &timer_c;
            },
        );
    }
    std::mem::forget(timer);

    // Headline rotation: checked every 500ms in Rust so we can reliably honor window visibility,
    // hover-pause, manual pause, expansion, and interval changes without running hidden loops.
    // The accumulator lives in AppContext so manual stepping (on_step_ticker) can reset it.
    let last_tick = Rc::new(RefCell::new(std::time::Instant::now()));
    let ctx_rot = Rc::clone(ctx);
    let rot_timer = slint::Timer::default();
    rot_timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(500),
        move || {
            let now = std::time::Instant::now();
            let dt = now
                .saturating_duration_since(*last_tick.borrow())
                .as_millis() as u64;
            *last_tick.borrow_mut() = now;

            let g = ctx_rot.ticker.global::<UiBridge>();
            let paused = g.get_rotation_paused();
            let s = ctx_rot.settings.borrow();
            let hover_paused = s.pause_on_hover && ctx_rot.ticker.get_hovered();
            let interval_ms = (s.ticker_interval_secs.max(5)) * 1000;
            let pool_len = ctx_rot.ticker_pool.borrow().len();
            drop(s);

            let can_rotate = !paused
                && !hover_paused
                && !ctx_rot.ticker.get_expanded()
                && ctx_rot.ticker.window().is_visible()
                && !ctx_rot.quitting.get()
                && pool_len > 1;

            if can_rotate {
                let acc = ctx_rot.rotation_elapsed_ms.get() + dt.min(2000); // cap catch-up after sleep
                if acc >= interval_ms {
                    ctx_rot.rotation_elapsed_ms.set(0);
                    let cur = ctx_rot.ticker.get_current_index();
                    ctx_rot
                        .ticker
                        .set_current_index((cur + 1) % pool_len as i32);
                } else {
                    ctx_rot.rotation_elapsed_ms.set(acc);
                }
            } else {
                ctx_rot.rotation_elapsed_ms.set(0);
            }
        },
    );
    std::mem::forget(rot_timer);
}

fn save_ticker_geometry(ctx: &AppContext) {
    if !ctx.ticker.window().is_visible() {
        return;
    }
    let pos = ctx.ticker.window().position();
    let sz = ctx.ticker.window().size();
    let clamped = clamp_ticker_pos((pos.x, pos.y), sz.width as i32, sz.height as i32);
    let mut s = ctx.settings.borrow_mut();
    s.ticker_position = Some(clamped);
    let _ = s.save(&ctx.paths.settings_path);
    ctx.engine.send(AppCommand::ReloadUiSettings(s.clone()));
}

fn setup_event_pump(ctx: &Rc<AppContext>, event_rx: Receiver<AppEvent>) {
    let queue = Rc::new(RefCell::new(Vec::<AppEvent>::new()));
    let queue_push = Rc::clone(&queue);

    let ctx_rc = Rc::clone(ctx);
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(150),
        move || {
            while let Ok(ev) = event_rx.try_recv() {
                queue_push.borrow_mut().push(ev);
                if queue_push.borrow().len() > 2000 {
                    break;
                }
            }
            // Drain outside borrow
            let events: Vec<AppEvent> = {
                let mut q = queue_push.borrow_mut();
                std::mem::take(&mut *q)
            };
            for ev in events {
                handle_app_event(&ctx_rc, ev);
            }
        },
    );
    std::mem::forget(timer);

    // NOTE: the headline rotation timer lives in setup_window_pollers only.
    // (A second identical timer used to run here as well, doubling the rotation speed.)
}

fn handle_app_event(ctx: &Rc<AppContext>, ev: AppEvent) {
    match ev {
        AppEvent::ListUpdated { target, items } => {
            match target {
                QueryTarget::MainList => {
                    *ctx.main_items.borrow_mut() = items;
                    let rows = to_main_rows(&ctx.main_items.borrow());
                    // Keep the detail-preview selection stable across refreshes by article id.
                    let sel_id = ctx.main.get_selected_id().to_string();
                    let sel_idx = if sel_id.is_empty() {
                        -1
                    } else {
                        rows.iter()
                            .position(|r| r.id.as_str() == sel_id)
                            .map(|p| p as i32)
                            .unwrap_or(-1)
                    };
                    ctx.main.set_selected_index(sel_idx);
                    let model = ModelRc::new(VecModel::from(rows));
                    ctx.main.global::<UiBridge>().set_main_items(model);
                }
                QueryTarget::TickerPool => {
                    let old_len = ctx.ticker_pool.borrow().len();
                    *ctx.ticker_pool.borrow_mut() = items.clone();
                    // Keep ticker index within bounds if pool shrank
                    if ctx.ticker.get_current_index() >= items.len() as i32 && items.len() > 0 {
                        ctx.ticker.set_current_index(0);
                    }
                    let rows = to_main_rows(&items);
                    let model = ModelRc::new(VecModel::from(rows));
                    ctx.main.global::<UiBridge>().set_ticker_pool(model.clone());
                    ctx.ticker.global::<UiBridge>().set_ticker_pool(model);
                    let _ = old_len;
                }
                QueryTarget::TickerRecent => {
                    *ctx.ticker_recent.borrow_mut() = items.clone();
                    let rows = to_main_rows(&items);
                    let model = ModelRc::new(VecModel::from(rows));
                    ctx.main
                        .global::<UiBridge>()
                        .set_ticker_recent(model.clone());
                    ctx.ticker.global::<UiBridge>().set_ticker_recent(model);
                }
            }
        }
        AppEvent::SourcesUpdated { sources, settings } => {
            let any_fetching = sources.iter().any(|s| s.fetching);
            *ctx.sources.borrow_mut() = sources;
            {
                let mut cur = ctx.settings.borrow_mut();
                // Engine echoes source status; preserve local UI-adjusted display preferences that the
                // user may have changed since the engine snapshot was built.
                let (
                    ticker_iv,
                    pause_hov,
                    always_top,
                    opacity,
                    show_tk,
                    ret_days,
                    proxy,
                    autostart,
                    pinned,
                    weights,
                    tw,
                    tpos,
                ) = {
                    let c = &*cur;
                    (
                        c.ticker_interval_secs,
                        c.pause_on_hover,
                        c.ticker_always_on_top,
                        c.ticker_opacity,
                        c.show_ticker,
                        c.retention_days,
                        c.proxy_url.clone(),
                        c.launch_on_startup,
                        c.pinned_categories.clone(),
                        c.category_weights.clone(),
                        c.ticker_width,
                        c.ticker_position,
                    )
                };
                *cur = settings;
                cur.ticker_interval_secs = ticker_iv;
                cur.pause_on_hover = pause_hov;
                cur.ticker_always_on_top = always_top;
                cur.ticker_opacity = opacity;
                cur.show_ticker = show_tk;
                cur.retention_days = ret_days;
                cur.proxy_url = proxy;
                cur.launch_on_startup = autostart;
                cur.pinned_categories = pinned;
                cur.category_weights = weights;
                cur.ticker_width = tw;
                cur.ticker_position = tpos;
            }
            refresh_source_rows(ctx);
            refresh_categories_model(ctx);
            apply_settings_to_ui(ctx, &ctx.settings.borrow());
            ctx.main
                .global::<UiBridge>()
                .set_is_refreshing(any_fetching);
            ctx.ticker
                .global::<UiBridge>()
                .set_is_refreshing(any_fetching);
            let enabled_count = ctx
                .settings
                .borrow()
                .sources
                .iter()
                .filter(|s| s.enabled)
                .count();
            ctx.tray
                .set_status_line(format!("已启用 {} 个资讯源", enabled_count).into());
        }
        AppEvent::StatusMessage { text, is_error } => {
            set_status(ctx, &text, is_error);
        }
        AppEvent::RefreshFinished {
            source_name,
            ok,
            message,
            ..
        } => {
            if ok {
                set_status(ctx, &format!("{}：{}", source_name, message), false);
            } else {
                set_status(
                    ctx,
                    &format!("{} 刷新失败：{}（显示本地缓存）", source_name, message),
                    true,
                );
            }
        }
        AppEvent::ArticleCounts {
            total,
            favorites,
            unread,
            db_bytes,
        } => {
            let stats = format!(
                "缓存 {} 条 · 未读 {} · 收藏 {} · 库 {:.1} MB",
                total,
                unread,
                favorites,
                db_bytes as f64 / (1024.0 * 1024.0)
            );
            ctx.main
                .global::<UiBridge>()
                .set_stats_text(stats.clone().into());
            ctx.ticker.global::<UiBridge>().set_stats_text(stats.into());
        }
        AppEvent::ImportExportResult { ok, message } => {
            set_status(ctx, &message, !ok);
        }
        AppEvent::MainListInvalidated => {
            request_main_query(ctx);
        }
    }
}

fn bring_to_front_win32(window: &slint::Window) {
    window.set_minimized(false);
    #[cfg(target_os = "windows")]
    if let Ok(h) = HasWindowHandle::window_handle(&window.window_handle()).map(|w| w.as_raw()) {
        use raw_window_handle::RawWindowHandle;
        if let RawWindowHandle::Win32(wh) = h {
            unsafe {
                let hwnd = wh.hwnd.get() as *mut std::ffi::c_void;
                ShowWindow(hwnd, 5); // SW_SHOW
                SetForegroundWindow(hwnd);
            }
        }
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" {
    fn ShowWindow(hwnd: *mut std::ffi::c_void, ncmdshow: i32) -> i32;
    fn SetForegroundWindow(hwnd: *mut std::ffi::c_void) -> i32;
}

/// Enable DWM blur-behind + transparent frame so rounded frameless ticker corners blend cleanly on Windows.
fn apply_dwm_transparency(win: &TickerWindow) {
    #[cfg(target_os = "windows")]
    {
        let window = win.window();
        if let Ok(h) = HasWindowHandle::window_handle(&window.window_handle()).map(|w| w.as_raw()) {
            use raw_window_handle::RawWindowHandle;
            if let RawWindowHandle::Win32(wh) = h {
                unsafe {
                    let hwnd = wh.hwnd.get() as *mut std::ffi::c_void;
                    // Set background color key & DWM blur behind for transparent backdrop
                    let region = CreateRectRgn(0, 0, -1, -1);
                    if !region.is_null() {
                        let mut bb = DwmBlurBehind {
                            dwFlags: 1 | 2, // DWM_BB_ENABLE | DWM_BB_BLURREGION
                            fEnable: 1,
                            hRgnBlur: region,
                            fTransitionOnMaximized: 0,
                        };
                        DwmEnableBlurBehindWindow(hwnd, &mut bb);
                        gdi_delete_object(region);
                    }
                }
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = win;
}

#[cfg(target_os = "windows")]
#[allow(non_snake_case)]
#[repr(C)]
struct DwmBlurBehind {
    dwFlags: u32,
    fEnable: i32,
    hRgnBlur: *mut std::ffi::c_void,
    fTransitionOnMaximized: i32,
}

#[cfg(target_os = "windows")]
#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateRectRgn(x1: i32, y1: i32, x2: i32, y2: i32) -> *mut std::ffi::c_void;
    #[link_name = "DeleteObject"]
    fn gdi_delete_object(ho: *mut std::ffi::c_void) -> i32;
}

#[cfg(target_os = "windows")]
#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmEnableBlurBehindWindow(
        hwnd: *mut std::ffi::c_void,
        pblurbehind: *mut DwmBlurBehind,
    ) -> i32;
}

#[cfg(target_os = "windows")]
unsafe extern "system" {
    fn GetSystemMetrics(nindex: i32) -> i32;
    fn SystemParametersInfoW(
        uiaction: u32,
        uiparam: u32,
        pvparam: *mut std::ffi::c_void,
        fwinini: u32,
    ) -> i32;
}

/// Primary monitor work area as (x, y, width, height) in physical pixels.
#[cfg(target_os = "windows")]
fn primary_monitor_rect_physical() -> Option<(i32, i32, i32, i32)> {
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    let mut r = Rect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SPI_GETWORKAREA = 0x0030
    let ok = unsafe {
        SystemParametersInfoW(0x0030, 0, &mut r as *mut Rect as *mut std::ffi::c_void, 0)
    };
    if ok != 0 {
        Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
    } else {
        let w = unsafe { GetSystemMetrics(0) };
        let h = unsafe { GetSystemMetrics(1) };
        if w > 0 && h > 0 {
            Some((0, 0, w, h))
        } else {
            None
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn primary_monitor_rect_physical() -> Option<(i32, i32, i32, i32)> {
    None
}

/// Work area (left, top, width, height) in physical pixels of the monitor containing (x, y).
#[cfg(target_os = "windows")]
fn monitor_work_area_at(x: i32, y: i32) -> Option<(i32, i32, i32, i32)> {
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }
    #[repr(C)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[repr(C)]
    struct MonitorInfo {
        cb_size: u32,
        rc_monitor: Rect,
        rc_work: Rect,
        dw_flags: u32,
    }
    unsafe extern "system" {
        fn MonitorFromPoint(pt: Point, dwflags: u32) -> *mut std::ffi::c_void;
        fn GetMonitorInfoW(hmonitor: *mut std::ffi::c_void, lpmi: *mut MonitorInfo) -> i32;
    }
    unsafe {
        let hmon = MonitorFromPoint(Point { x, y }, 1 /* MONITOR_DEFAULTTOPRIMARY */);
        if hmon.is_null() {
            return None;
        }
        let mut mi = MonitorInfo {
            cb_size: std::mem::size_of::<MonitorInfo>() as u32,
            rc_monitor: Rect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            rc_work: Rect {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            },
            dw_flags: 0,
        };
        if GetMonitorInfoW(hmon, &mut mi) == 0 {
            return None;
        }
        let w = (mi.rc_work.right - mi.rc_work.left).max(0);
        let h = (mi.rc_work.bottom - mi.rc_work.top).max(0);
        if w == 0 || h == 0 {
            return None;
        }
        Some((mi.rc_work.left, mi.rc_work.top, w, h))
    }
}

#[cfg(not(target_os = "windows"))]
fn monitor_work_area_at(_x: i32, _y: i32) -> Option<(i32, i32, i32, i32)> {
    primary_monitor_rect_physical()
}
