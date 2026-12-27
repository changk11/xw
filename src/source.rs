//! Default curated RSS/Atom sources and source adapter interface.
//!
//! Default sources were verified on Windows 11 without a proxy as well as with system proxy:
//! each returns real XML feeds with recent timestamps (checked 2026-12-27).

use crate::model::{SourceConfig, category};

pub trait SourceAdapter: Send + Sync {
    fn id(&self) -> &str;
    fn name(&self) -> &str;
    fn url(&self) -> &str;
    fn category(&self) -> &str;
}

impl SourceAdapter for SourceConfig {
    fn id(&self) -> &str {
        &self.id
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn url(&self) -> &str {
        &self.url
    }
    fn category(&self) -> &str {
        &self.category
    }
}

#[allow(clippy::too_many_arguments)]
fn src_cfg(
    id: &str,
    name: &str,
    url: &str,
    category: &str,
    priority: i32,
    interval_secs: u64,
    enabled: bool,
    is_cs2: bool,
    filter_cs2_only: bool,
) -> SourceConfig {
    SourceConfig {
        id: id.to_string(),
        name: name.to_string(),
        url: url.to_string(),
        category: category.to_string(),
        enabled,
        priority,
        refresh_interval_secs: interval_secs,
        interest_weight: 1.0,
        is_cs2,
        filter_cs2_only,
        etag: None,
        last_modified: None,
        last_fetched_at: None,
        last_success_at: None,
        last_error: None,
        consecutive_failures: 0,
    }
}

fn src(
    id: &str,
    name: &str,
    url: &str,
    category: &str,
    priority: i32,
    interval_secs: u64,
    enabled: bool,
) -> SourceConfig {
    src_cfg(
        id, name, url, category, priority, interval_secs, enabled, false, false,
    )
}

/// Built-in curated sources.
///
/// Only feeds verified to return real RSS/Atom XML with fresh dates are enabled by default.
/// Disabled sources are offered in Settings so users can opt-in or remove them.
pub fn default_sources() -> Vec<SourceConfig> {
    vec![
        // ===== CS2（核心默认来源，置于最前，优先错峰抓取）=====
        src_cfg(
            "cs2-steam-cn",
            "CS2 官方公告（中文）",
            "https://store.steampowered.com/feeds/news/app/730/?l=schinese",
            category::CS2,
            100,
            300,
            true,
            true,
            false,
        ),
        src_cfg(
            "cs2-hltv",
            "HLTV.org（CS2 新闻）",
            "https://www.hltv.org/rss/news",
            category::CS2,
            98,
            600,
            true,
            true,
            false,
        ),
        src_cfg(
            "cs2-dust2",
            "Dust2.us（CS2 电竞）",
            "https://www.dust2.us/rss",
            category::CS2,
            96,
            300,
            true,
            true,
            false,
        ),
        src_cfg(
            "cs2-dust2-in",
            "Dust2.in（CS2 全球赛事）",
            "https://www.dust2.in/rss",
            category::CS2,
            92,
            300,
            true,
            true,
            false,
        ),
        src_cfg(
            "cs2-skinsmonkey",
            "SkinsMonkey（CS2 饰品攻略）",
            "https://skinsmonkey.com/blog/feed",
            category::CS2,
            84,
            600,
            true,
            true,
            false,
        ),
        src_cfg(
            "cs2-tradeit",
            "TradeIt（CS2 饰品/机制）",
            "https://tradeit.gg/blog/feed/",
            category::CS2,
            80,
            600,
            true,
            true,
            true,
        ),
        src(
            "esports-insider",
            "Esports Insider（电竞/CS2）",
            "https://esportsinsider.com/feed",
            category::ESPORTS,
            88,
            600,
            true,
        ),
        src_cfg(
            "esports-prosettings",
            "ProSettings（CS2 外设/参数）",
            "https://prosettings.net/blog/feed/",
            category::ESPORTS,
            76,
            900,
            false,
            false,
            true,
        ),

        // ===== 其它行业资讯（次要内容）=====
        // 要闻 (Top news)
        src(
            "chinanews-scroll",
            "中新网即时",
            "https://www.chinanews.com.cn/rss/scroll-news.xml",
            category::TOP,
            95,
            300,
            true,
        ),
        src(
            "huxiu",
            "虎嗅",
            "https://rss.huxiu.com/",
            category::BUSINESS,
            82,
            600,
            true,
        ),
        src(
            "36kr-newsflash",
            "36氪快讯",
            "https://www.36kr.com/feed-newsflash",
            category::BUSINESS,
            85,
            300,
            true,
        ),
        // 科技 (Technology)
        src(
            "ithome",
            "IT之家",
            "https://www.ithome.com/rss/",
            category::TECH,
            90,
            600,
            true,
        ),
        src(
            "sspai",
            "少数派",
            "https://sspai.com/feed",
            category::TECH,
            80,
            900,
            true,
        ),
        src(
            "solidot",
            "Solidot",
            "https://www.solidot.org/index.rss",
            category::TECH,
            65,
            900,
            false,
        ),
        src(
            "oschina",
            "开源中国",
            "https://www.oschina.net/news/rss",
            category::TECH,
            70,
            900,
            false,
        ),
        src(
            "qbitai",
            "量子位",
            "https://www.qbitai.com/feed",
            category::TECH,
            80,
            900,
            false,
        ),
        src(
            "infoq-cn",
            "InfoQ 中文",
            "https://www.infoq.cn/feed",
            category::TECH,
            72,
            900,
            false,
        ),
        src(
            "ifanr",
            "爱范儿",
            "https://www.ifanr.com/feed",
            category::TECH,
            75,
            900,
            false,
        ),
        src(
            "tmtpost",
            "钛媒体",
            "https://www.tmtpost.com/rss.xml",
            category::TECH,
            75,
            900,
            false,
        ),
        src(
            "techcrunch",
            "TechCrunch",
            "https://techcrunch.com/feed/",
            category::TECH,
            65,
            900,
            false,
        ),
        // 财经 (Finance)
        src(
            "chinanews-finance",
            "中新网财经",
            "https://www.chinanews.com.cn/rss/finance.xml",
            category::FINANCE,
            90,
            600,
            true,
        ),
        src(
            "wallstreetcn",
            "华尔街见闻",
            "https://dedicated.wallstreetcn.com/rss.xml",
            category::FINANCE,
            88,
            600,
            true,
        ),
        src(
            "cnbc",
            "CNBC Top News",
            "https://www.cnbc.com/id/100003114/device/rss/rss.html",
            category::FINANCE,
            70,
            900,
            false,
        ),
        src(
            "marketwatch",
            "MarketWatch",
            "https://feeds.content.dowjones.io/public/rss/mw_topstories",
            category::FINANCE,
            70,
            900,
            false,
        ),
        // 体育 (Sports)
        src(
            "chinanews-sports",
            "中新网体育",
            "https://www.chinanews.com.cn/rss/sports.xml",
            category::SPORTS,
            90,
            600,
            true,
        ),
        src(
            "huanqiu-sports",
            "环球网体育",
            "https://sports.huanqiu.com/rss",
            category::SPORTS,
            82,
            600,
            true,
        ),
        src(
            "sky-sports",
            "Sky Sports",
            "https://www.skysports.com/rss/12040",
            category::SPORTS,
            65,
            900,
            false,
        ),
        // 娱乐 (Entertainment)
        src(
            "variety",
            "Variety",
            "https://variety.com/feed/",
            category::ENTERTAINMENT,
            88,
            900,
            true,
        ),
        src(
            "thr",
            "Hollywood Reporter",
            "https://www.hollywoodreporter.com/feed/",
            category::ENTERTAINMENT,
            82,
            900,
            true,
        ),
        src(
            "ylzbl",
            "娱乐资本论",
            "https://www.ylzbl.com/rss",
            category::ENTERTAINMENT,
            75,
            900,
            true,
        ),
        // 汽车 (Automotive)
        src(
            "motor1",
            "Motor1",
            "https://www.motor1.com/rss/news/all/",
            category::AUTO,
            88,
            900,
            true,
        ),
        src(
            "electrek",
            "Electrek",
            "https://electrek.co/feed/",
            category::AUTO,
            85,
            900,
            true,
        ),
        src(
            "insideevs",
            "InsideEVs",
            "https://insideevs.com/rss/news/all/",
            category::AUTO,
            78,
            900,
            true,
        ),
        // 健康 (Health)
        src(
            "chinanews-health",
            "中新网健康",
            "https://www.chinanews.com.cn/rss/health.xml",
            category::HEALTH,
            90,
            600,
            true,
        ),
        src(
            "statnews",
            "STAT Health News",
            "https://www.statnews.com/feed/",
            category::HEALTH,
            70,
            900,
            false,
        ),
        // 教育 (Education)
        src(
            "chinanews-edu",
            "中新网教育",
            "https://www.chinanews.com.cn/rss/edu.xml",
            category::EDUCATION,
            90,
            900,
            true,
        ),
        src(
            "jiemodui",
            "芥末堆看教育",
            "https://www.jiemodui.com/rss",
            category::EDUCATION,
            80,
            900,
            true,
        ),
    ]
}

/// Words/phrases that indicate Counter-Strike 2 (CS2 / 反恐精英 2 / CSGO) content.
const CS2_KEYWORDS: &[&str] = &[
    "cs2",
    "cs 2",
    "counter-strike 2",
    "counter-strike2",
    "counter-strike",
    "counter strike",
    "cs:go",
    "csgo",
    "cs_go",
    "反恐精英",
    "hltv",
    "dust2",
    "pick'em",
    "炼狱小镇",
    "荒漠迷城",
    "核子危机",
    "炙热沙城",
    "古堡激战",
    "死城之谜",
    "列车停放站",
    "殒命大厦",
    "阿努比斯",
    "远古遗迹",
];

/// Keywords for non-CS2 esports (used to route general esports items into 电竞).
const ESPORTS_KEYWORDS: &[&str] = &[
    "电竞", "电子竞技", "esports", "esport", "lol", "英雄联盟", "lck", "lpl",
    "valorant", "无畏契约", "vct", "dota2", "dota", "刀塔", "王者荣耀", "kpl", "守望先锋",
    "overwatch", "pubg", "绝地求生", "apex legends", "fortnite", "堡垒之夜",
    "prosettings", "fnatic", "faze", "100 thieves", "team liquid",
];

/// Substring match for CJK/long phrases, token-boundary match for short ASCII keywords
/// (prevents e.g. `lol` matching inside English words, `cs2` inside `cs200`, `vct` inside URLs).
fn keyword_matches(text_lower: &str, kw: &str) -> bool {
    if !kw.is_ascii() {
        return text_lower.contains(kw);
    }
    let mut search_from = 0;
    while let Some(pos) = text_lower[search_from..].find(kw).map(|p| p + search_from) {
        let before_ok = pos == 0 || !is_keyword_word_char(text_lower.as_bytes()[pos - 1]);
        let end = pos + kw.len();
        let after_ok = end >= text_lower.len()
            || !is_keyword_word_char(text_lower.as_bytes()[end]);
        if before_ok && after_ok {
            return true;
        }
        search_from = pos + 1;
    }
    false
}

fn is_keyword_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

pub fn is_cs2_related(title: &str, summary: &str) -> bool {
    let text = format!("{title} {summary}").to_lowercase();
    CS2_KEYWORDS.iter().any(|kw| keyword_matches(&text, kw))
}

/// Keyword rules used to classify cross-cutting articles.
/// CS2 / CSGO keywords take highest precedence, followed by general esports (电竞),
/// then the original industry categories.
pub fn classify_keywords(title: &str, summary: &str, default_category: &str) -> String {
    if default_category == category::CS2 {
        return category::CS2.to_string();
    }
    if is_cs2_related(title, summary) {
        return category::CS2.to_string();
    }

    let text = format!("{} {}", title, summary).to_lowercase();
    let rules: [(&str, &[&str]); 9] = [
        (
            category::ESPORTS,
            ESPORTS_KEYWORDS,
        ),
        (
            category::AUTO,
            &[
                "汽车",
                "车企",
                "新能源",
                "电动车",
                "自动驾驶",
                "tesla",
                "特斯拉",
                "比亚迪",
                "bmw",
                "toyota",
                "ev ",
            ],
        ),
        (
            category::TECH,
            &[
                "ai",
                "大模型",
                "芯片",
                "半导体",
                "开源",
                "软件",
                "操作系统",
                "iphone",
                "苹果",
                "华为",
                "小米",
                "gpt",
                "claude",
                "编程",
                "算法",
                "算力",
                "gpu",
            ],
        ),
        (
            category::HEALTH,
            &[
                "健康", "医疗", "疫苗", "医院", "药", "疾病", "临床", "养生", "病毒", "医保",
                "睡眠",
            ],
        ),
        (
            category::EDUCATION,
            &[
                "教育",
                "高考",
                "考研",
                "招生",
                "学校",
                "大学",
                "中小学",
                "课程",
                "老师",
                "留学",
            ],
        ),
        (
            category::SPORTS,
            &[
                "足球",
                "篮球",
                "nba",
                "世界杯",
                "中超",
                "英超",
                "欧冠",
                "网球",
                "奥运",
                "比赛",
                "球队",
                "联赛",
            ],
        ),
        (
            category::ENTERTAINMENT,
            &[
                "电影",
                "票房",
                "演员",
                "导演",
                "演唱会",
                "电视剧",
                "综艺",
                "音乐",
                "明星",
                "影院",
                "剧集",
            ],
        ),
        (
            category::FINANCE,
            &[
                "股价",
                "央行",
                "利率",
                "美联储",
                "股票",
                "基金",
                "上市",
                "融资",
                "财报",
                "营收",
                "汇率",
                "黄金",
                "股市",
            ],
        ),
        (
            category::BUSINESS,
            &[
                "商业",
                "市场",
                "公司",
                "品牌",
                "零售",
                "消费",
                "电商",
                "并购",
                "战略",
                "营收",
                "管理层",
            ],
        ),
    ];

    for (cat, keywords) in rules {
        // Business and Finance are adjacent; don't override an explicit finance feed
        // into business just because of the word "市场" (market).
        if cat == category::BUSINESS && default_category == category::FINANCE {
            continue;
        }
        let matched = if cat == category::ESPORTS {
            keywords.iter().any(|kw| keyword_matches(&text, kw))
        } else {
            keywords.iter().any(|kw| text.contains(kw))
        };
        if matched {
            return cat.to_string();
        }
    }
    default_category.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DEFAULT_CATEGORIES;

    #[test]
    fn default_sources_have_unique_ids_and_valid_urls() {
        let sources = default_sources();
        let mut ids = std::collections::HashSet::new();
        for s in &sources {
            assert!(ids.insert(s.id.clone()), "duplicate source id {}", s.id);
            assert!(s.url.starts_with("https://") || s.url.starts_with("http://"));
            assert!(!s.name.is_empty());
            assert!(DEFAULT_CATEGORIES.contains(&s.category.as_str()));
        }
        // CS2 sources come first and at least 5 CS2 sources are enabled by default.
        assert_eq!(sources[0].category, category::CS2);
        assert!(sources[0].enabled && sources[0].is_cs2);
        let enabled_cs2 = sources
            .iter()
            .filter(|s| s.enabled && s.category == category::CS2)
            .count();
        assert!(enabled_cs2 >= 5, "expected >=5 enabled CS2 sources, got {enabled_cs2}");
        assert!(sources.iter().any(|s| s.category == category::ESPORTS && s.enabled));
        // Every one of the 11 default categories (including CS2 and 电竞) has an enabled source.
        for cat in DEFAULT_CATEGORIES {
            assert!(
                sources.iter().any(|s| s.category == cat && s.enabled),
                "category {} has no enabled default source",
                cat
            );
        }
    }

    #[test]
    fn keyword_classification_prefers_specific_category() {
        assert_eq!(
            classify_keywords("特斯拉发布新款电动车", "", category::BUSINESS),
            category::AUTO
        );
        assert_eq!(
            classify_keywords("美联储宣布维持利率不变", "", category::BUSINESS),
            category::FINANCE
        );
        assert_eq!(
            classify_keywords("某地普通新闻", "", category::TOP),
            category::TOP
        );
    }

    #[test]
    fn cs2_keywords_classify_first_and_esports_is_separate() {
        assert_eq!(
            classify_keywords("CS2 冬季大更新上线新地图", "", category::TOP),
            category::CS2
        );
        assert_eq!(
            classify_keywords("Spirit drop zont1x again, CS2 core changes", "", category::ESPORTS),
            category::CS2
        );
        assert_eq!(
            classify_keywords("LCK 春季赛开赛，英雄联盟战队名单公布", "", category::TOP),
            category::ESPORTS
        );
        assert_eq!(
            classify_keywords("VALORANT 新特工技能详解", "", category::TOP),
            category::ESPORTS
        );
        // Dedicated CS2 feed items without literal "CS2" text are still CS2 when source.category is CS2.
        assert_eq!(
            classify_keywords("FURIA，新加坡冠军", "", category::CS2),
            category::CS2
        );
        assert!(!is_cs2_related("苹果公司发布新款芯片", ""));
        assert!(is_cs2_related("Counter-Strike 2 Update", ""));
    }

    #[test]
    fn ascii_keywords_respect_word_boundaries() {
        assert!(keyword_matches("cs2 update notes", "cs2"));
        assert!(keyword_matches("cs2, major!", "cs2"));
        assert!(keyword_matches("(csgo)", "csgo"));
        assert!(!keyword_matches("cs2000 specs", "cs2"));
        assert!(!keyword_matches("vctransport", "vct"));
        // Mixed CJK + ASCII still works without spaces
        assert!(is_cs2_related("Counter-Strike2更新公告", ""));
        assert_eq!(
            classify_keywords("HLTV 发布 2026 年度 Top20 选手榜单", "", category::TOP),
            category::CS2
        );
    }
}
