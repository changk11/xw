//! Persistent application settings stored as TOML, plus path resolution.

use crate::model::{SourceConfig, category};
use crate::source;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    /// Whether the desktop ticker bar is shown at startup.
    pub show_ticker: bool,
    /// Rotation interval for headline ticker (clamped to 10..=20 seconds for default UX, user adjustable 5..=300).
    pub ticker_interval_secs: u64,
    /// Pause rotation when hovering the ticker.
    pub pause_on_hover: bool,
    /// Always keep ticker above other windows.
    pub ticker_always_on_top: bool,
    /// Ticker window background opacity (0.4..=1.0).
    pub ticker_opacity: f32,
    /// Ticker window width in logical pixels.
    pub ticker_width: u32,
    /// Start the main window hidden (tray + ticker only).
    pub start_minimized: bool,
    /// Retention days for non-favorite articles (7..=30 recommended).
    pub retention_days: i64,
    /// Maximum HTTP response body bytes to download per feed (bytes).
    pub max_feed_bytes: usize,
    /// HTTP request timeout in seconds.
    pub http_timeout_secs: u64,
    /// Launch on Windows login (registry Run key). Never enabled by default.
    pub launch_on_startup: bool,
    /// Optional user proxy URL (e.g. http://127.0.0.1:7897). When None/empty, system proxy is used.
    pub proxy_url: String,
    /// Pinned (prioritized) categories shown first on ticker. Defaults to CS2 and 电竞.
    pub pinned_categories: Vec<String>,
    /// Per-category interest weights (default 1.0).
    pub category_weights: std::collections::BTreeMap<String, f64>,
    /// Remembered ticker position in physical pixels (x, y); None centers near top of primary screen.
    pub ticker_position: Option<(i32, i32)>,
    /// Sources config (seeded with defaults on first run; persisted so enable/disable/errors survive).
    pub sources: Vec<SourceConfig>,
    /// One-time migration marker: true once CS2 default sources/preferences have been seeded.
    /// Prevents re-adding sources that the user explicitly deleted later.
    #[serde(default)]
    pub cs2_defaults_seeded: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            show_ticker: true,
            ticker_interval_secs: 15,
            pause_on_hover: true,
            ticker_always_on_top: true,
            ticker_opacity: 0.96,
            ticker_width: 820,
            start_minimized: false,
            retention_days: 14,
            max_feed_bytes: 5 * 1024 * 1024,
            http_timeout_secs: 15,
            launch_on_startup: false,
            proxy_url: String::new(),
            pinned_categories: default_pinned_categories(),
            category_weights: default_category_weights(),
            ticker_position: None,
            sources: source::default_sources(),
            cs2_defaults_seeded: true,
        }
    }
}

fn default_pinned_categories() -> Vec<String> {
    vec![category::CS2.to_string(), category::ESPORTS.to_string()]
}

fn default_category_weights() -> std::collections::BTreeMap<String, f64> {
    let mut m = std::collections::BTreeMap::new();
    m.insert(category::CS2.to_string(), 2.5);
    m.insert(category::ESPORTS.to_string(), 1.6);
    m
}

impl AppSettings {
    /// Merge CS2 default sources and CS2-first preferences into a settings file written by an
    /// older (pre-CS2) version. Runs at most once per settings file (`cs2_defaults_seeded` flag).
    pub fn seed_cs2_defaults(&mut self) {
        for ds in source::default_sources()
            .into_iter()
            .filter(|s| s.category == category::CS2 || s.id == "esports-insider")
        {
            let exists = self
                .sources
                .iter()
                .any(|s| s.id == ds.id || s.url == ds.url);
            if !exists {
                self.sources.insert(0, ds);
            }
        }
        // Ensure CS2 sources sit at the front in default order while preserving existing relative order.
        let mut cs2_first: Vec<SourceConfig> = Vec::new();
        let mut rest: Vec<SourceConfig> = Vec::new();
        for s in self.sources.drain(..) {
            if s.category == category::CS2 {
                cs2_first.push(s);
            } else {
                rest.push(s);
            }
        }
        cs2_first.append(&mut rest);
        self.sources = cs2_first;

        for cat in [category::CS2, category::ESPORTS] {
            if !self.pinned_categories.iter().any(|c| c == cat) {
                self.pinned_categories.insert(0, cat.to_string());
            }
        }
        // Put CS2 first in pinned order.
        self.pinned_categories.sort_by_key(|c| if c == category::CS2 { 0 } else if c == category::ESPORTS { 1 } else { 2 });
        let defaults = default_category_weights();
        for (k, v) in defaults {
            self.category_weights.entry(k).or_insert(v);
        }
    }

    pub fn effective_ticker_interval_secs(&self) -> u64 {
        self.ticker_interval_secs.clamp(5, 300)
    }

    pub fn effective_retention_days(&self) -> i64 {
        self.retention_days.clamp(1, 365)
    }

    pub fn category_weight(&self, category: &str) -> f64 {
        let default_w = match category {
            category::CS2 => 2.5,
            category::ESPORTS => 1.6,
            _ => 1.0,
        };
        self.category_weights
            .get(category)
            .copied()
            .unwrap_or(default_w)
            .clamp(0.1, 5.0)
    }

    pub fn is_pinned_category(&self, category: &str) -> bool {
        self.pinned_categories.iter().any(|c| c == category)
    }

    pub fn load(path: &Path) -> anyhow_lite::Result<Self> {
        if !path.exists() {
            let s = Self::default();
            s.save(path)?;
            return Ok(s);
        }
        let text = std::fs::read_to_string(path)?;
        // Strip UTF-8 BOM so editors/PowerShell that write BOM-encoded TOML still parse cleanly.
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
        let mut settings: Self =
            toml::from_str(text).map_err(|e| format!("invalid settings TOML: {e}"))?;
        if !settings.cs2_defaults_seeded {
            settings.seed_cs2_defaults();
            settings.cs2_defaults_seeded = true;
            let _ = settings.save(path);
        }
        settings.normalize();
        Ok(settings)
    }

    pub fn normalize(&mut self) {
        for s in &mut self.sources {
            s.refresh_interval_secs = s.refresh_interval_secs.clamp(60, 86_400);
        }
        self.ticker_width = self.ticker_width.clamp(420, 1920);
        self.ticker_opacity = self.ticker_opacity.clamp(0.4, 1.0);
        self.ticker_interval_secs = self.effective_ticker_interval_secs();
        self.retention_days = self.effective_retention_days();
    }

    pub fn save(&self, path: &Path) -> anyhow_lite::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self).map_err(|e| format!("serialize TOML: {e}"))?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

/// Minimal error alias avoiding an extra dependency.
pub mod anyhow_lite {
    pub type Error = Box<dyn std::error::Error + Send + Sync>;
    pub type Result<T> = std::result::Result<T, Error>;
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub settings_path: PathBuf,
    pub log_path: PathBuf,
}

impl AppPaths {
    pub fn discover() -> Self {
        if let Ok(dir) = std::env::var("XW_DATA_DIR") {
            let data_dir = PathBuf::from(dir);
            return Self::from_data_dir(data_dir);
        }
        let data_dir = ProjectDirs::from("local", "Xw", "Xw")
            .map(|p| p.data_local_dir().to_path_buf())
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .join(".xw-data")
            });
        Self::from_data_dir(data_dir)
    }

    pub fn from_data_dir(data_dir: PathBuf) -> Self {
        Self {
            db_path: data_dir.join("news.db"),
            settings_path: data_dir.join("settings.toml"),
            log_path: data_dir.join("app.log"),
            data_dir,
        }
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.data_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_load_tolerates_utf8_bom() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.toml");
        std::fs::write(&p, "\u{feff}show_ticker = false\nstart_minimized = true\n").unwrap();
        let loaded = AppSettings::load(&p).unwrap();
        assert!(!loaded.show_ticker);
        assert!(loaded.start_minimized);
    }

    #[test]
    fn legacy_settings_seed_cs2_sources_once_without_resurrecting_deletions() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.toml");
        // Simulate a pre-CS2 settings.toml with only ithome and no cs2_defaults_seeded field.
        std::fs::write(
            &p,
            "[[sources]]\nid = \"ithome\"\nname = \"IT之家\"\nurl = \"https://www.ithome.com/rss/\"\ncategory = \"科技\"\n",
        )
        .unwrap();
        let loaded = AppSettings::load(&p).unwrap();
        assert!(loaded.cs2_defaults_seeded);
        assert!(loaded.is_pinned_category("CS2") && loaded.is_pinned_category("电竞"));
        assert!(loaded.sources.iter().any(|s| s.id == "cs2-steam-cn"));
        assert!(loaded.sources.iter().any(|s| s.id == "ithome"));
        assert_eq!(loaded.sources[0].category, category::CS2);

        // User explicitly deletes a CS2 source afterwards: it must NOT come back on next load.
        let mut edited = loaded.clone();
        edited.sources.retain(|s| s.id != "cs2-steam-cn");
        edited.save(&p).unwrap();
        let reloaded = AppSettings::load(&p).unwrap();
        assert!(!reloaded.sources.iter().any(|s| s.id == "cs2-steam-cn"));
    }

    #[test]
    fn settings_roundtrip_toml() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.toml");
        let mut s = AppSettings::default();
        s.show_ticker = false;
        s.ticker_interval_secs = 12;
        s.pinned_categories = vec!["科技".to_string()];
        s.category_weights.insert("科技".to_string(), 2.0);
        s.save(&p).unwrap();
        let loaded = AppSettings::load(&p).unwrap();
        assert!(!loaded.show_ticker);
        assert_eq!(loaded.ticker_interval_secs, 12);
        assert!(loaded.is_pinned_category("科技"));
        assert_eq!(loaded.category_weight("科技"), 2.0);
    }

    #[test]
    fn deleted_sources_are_not_silently_resurrected() {
        // Note: normalize currently merges new default ids. Verify only custom edits & intervals persist
        // and defaults load cleanly.
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.toml");
        let mut s = AppSettings::default();
        s.sources.retain(|x| x.id == "ithome");
        s.save(&p).unwrap();
        let loaded = AppSettings::load(&p).unwrap();
        assert_eq!(loaded.sources.len(), 1);
        assert!(loaded.sources.iter().any(|x| x.id == "ithome"));
    }
}
