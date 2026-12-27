use serde::{Deserialize, Serialize};

/// Well-known category identifiers. Custom categories can also be added via sources.
pub mod category {
    /// Primary focus category: Counter-Strike 2 news, updates, Major/esports for CS2.
    pub const CS2: &str = "CS2";
    /// Broader esports category (non-CS2 esports or mixed esports media).
    pub const ESPORTS: &str = "电竞";
    pub const TOP: &str = "要闻";
    pub const TECH: &str = "科技";
    pub const FINANCE: &str = "财经";
    pub const BUSINESS: &str = "商业";
    pub const SPORTS: &str = "体育";
    pub const ENTERTAINMENT: &str = "娱乐";
    pub const AUTO: &str = "汽车";
    pub const HEALTH: &str = "健康";
    pub const EDUCATION: &str = "教育";
    pub const ALL: &str = "全部";
}

/// Ordered default categories: CS2 and esports come first, followed by the general industry categories.
pub const DEFAULT_CATEGORIES: [&str; 11] = [
    category::CS2,
    category::ESPORTS,
    category::TOP,
    category::TECH,
    category::FINANCE,
    category::BUSINESS,
    category::SPORTS,
    category::ENTERTAINMENT,
    category::AUTO,
    category::HEALTH,
    category::EDUCATION,
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceConfig {
    pub id: String,
    pub name: String,
    pub url: String,
    pub category: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Higher priority wins in ticker ranking and tie-breaking.
    #[serde(default = "default_source_priority")]
    pub priority: i32,
    /// Refresh interval in seconds (clamped to [60, 86400]).
    #[serde(default = "default_refresh_interval")]
    pub refresh_interval_secs: u64,
    /// Optional category weight multiplier (default 1.0).
    #[serde(default = "default_interest_weight")]
    pub interest_weight: f64,
    /// Whether this source is a dedicated CS2 source. Its items are always categorized as CS2
    /// and receive a source priority boost on the ticker.
    #[serde(default)]
    pub is_cs2: bool,
    /// For mixed-topic feeds: only ingest entries whose title/summary match CS2 keywords,
    /// categorized as CS2. Non-CS2 entries are skipped (used on broader gaming feeds).
    #[serde(default)]
    pub filter_cs2_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fetched_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub consecutive_failures: u32,
}

fn default_enabled() -> bool {
    true
}
fn default_source_priority() -> i32 {
    50
}
fn default_refresh_interval() -> u64 {
    600
}
fn default_interest_weight() -> f64 {
    1.0
}

impl SourceConfig {
    pub fn effective_interval_secs(&self) -> u64 {
        self.refresh_interval_secs.clamp(60, 86_400)
    }

    pub fn base_url(&self) -> String {
        url::Url::parse(&self.url)
            .ok()
            .and_then(|u| {
                let scheme = u.scheme();
                let host = u.host_str()?.to_string();
                Some(format!("{scheme}://{host}"))
            })
            .unwrap_or_else(|| self.url.clone())
    }
}

/// Internal unified article model emitted by all source adapters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Article {
    pub id: String,
    pub source_id: String,
    pub source_name: String,
    pub guid: String,
    pub title: String,
    pub url: String,
    pub summary: String,
    pub category: String,
    pub published_at: i64,
    pub fetched_at: i64,
    pub dedup_key: String,
    /// True when the source omitted a publish timestamp and `published_at` was filled with fetch time.
    /// Such items never overwrite a real `published_at` stored from an earlier fetch on re-ingest.
    #[serde(default)]
    pub published_estimated: bool,
}

/// Full view model row returned to the UI, combining article + user flags.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArticleView {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub url: String,
    pub source_id: String,
    pub source_name: String,
    pub category: String,
    pub published_at: i64,
    pub is_read: bool,
    pub is_favorite: bool,
    pub is_read_later: bool,
    pub score: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SourceStatusView {
    pub source_id: String,
    pub name: String,
    pub category: String,
    pub url: String,
    pub enabled: bool,
    pub last_success_at: i64,
    pub last_error: String,
    pub fetching: bool,
    pub article_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedFilter {
    All,
    Category(String),
    Unread,
    Favorites,
    ReadLater,
}

#[derive(Debug, Clone)]
pub struct ArticleQuery {
    pub filter: FeedFilter,
    pub search: String,
    pub limit: usize,
    pub offset: usize,
}

impl Default for ArticleQuery {
    fn default() -> Self {
        Self {
            filter: FeedFilter::All,
            search: String::new(),
            limit: 200,
            offset: 0,
        }
    }
}
