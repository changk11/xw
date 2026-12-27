//! Ranking, deduplication helpers, and ticker rotation selection.

use crate::config::AppSettings;
use crate::model::ArticleView;
use crate::parser::normalize_title;
use std::collections::HashSet;

/// Explainable scoring for desktop headline ticker ("重点" rules CS2 edition):
/// 1. Pinned categories (default: CS2, 电竞): +1000 per rule (CS2 additionally gets a +300 core-focus bonus)
/// 2. Source priority: source priority (0..100) * 1.5, plus a CS2 source bonus (+60 for CS2, +25 for 电竞)
/// 3. Recency: decays by age (freshest scores highest, max 120, 3 points per hour)
/// 4. Interest category weight: (weight - 1.0) * 40 (default weights set higher for CS2/电竞 in AppSettings)
/// 5. Small bonus for unread items (+10)
pub fn compute_ticker_score(
    published_at: i64,
    source_priority: i32,
    category: &str,
    is_read: bool,
    settings: &AppSettings,
    now_ts: i64,
    is_cs2_source: bool,
) -> f64 {
    use crate::model::category;
    let pinned_bonus = if settings.is_pinned_category(category) {
        1000.0
    } else {
        0.0
    };
    // CS2 is the primary content focus; 电竞 is secondary focus.
    let focus_bonus = match category {
        category::CS2 => 300.0,
        category::ESPORTS => 80.0,
        _ => 0.0,
    };
    let source_focus_bonus = if is_cs2_source || category == category::CS2 {
        60.0
    } else if category == category::ESPORTS {
        25.0
    } else {
        0.0
    };
    let priority_score = (source_priority.clamp(0, 100)) as f64 * 1.5;
    let age_hours = ((now_ts - published_at).max(0) as f64) / 3600.0;
    // Recency: fresher items score higher within the 40h decay window (120 - hours*3, floored at 0).
    let recency_score = (120.0 - age_hours * 3.0).max(0.0);
    let weight_score = (settings.category_weight(category) - 1.0) * 40.0;
    let unread_bonus = if !is_read { 10.0 } else { 0.0 };
    pinned_bonus + focus_bonus + priority_score + source_focus_bonus + recency_score + weight_score + unread_bonus
}

/// Score and rank a candidate pool for the ticker, filtering out near-identical headlines
/// so the rotation shows diverse topics.
pub fn rank_for_ticker(
    mut items: Vec<ArticleView>,
    _settings: &AppSettings,
    _now_ts: i64,
    pool_size: usize,
) -> Vec<ArticleView> {
    items.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.published_at.cmp(&a.published_at))
    });

    let mut selected: Vec<ArticleView> = Vec::with_capacity(pool_size);
    let mut seen_titles: Vec<(String, i64)> = Vec::new();
    let mut used_ids: HashSet<String> = HashSet::new();

    // First pass: deduplicated diverse headlines
    for item in items {
        if selected.len() >= pool_size {
            break;
        }
        let norm = normalize_title(&item.title);
        if norm.is_empty() || used_ids.contains(&item.id) {
            continue;
        }
        let too_similar = seen_titles
            .iter()
            .any(|(seen, seen_ts)| titles_similar(&norm, seen, item.published_at, *seen_ts));
        if too_similar {
            continue;
        }
        seen_titles.push((norm, item.published_at));
        used_ids.insert(item.id.clone());
        selected.push(item);
    }
    selected
}

fn titles_similar(a: &str, b: &str, pub_a: i64, pub_b: i64) -> bool {
    // Recurring official CS2 update titles ("Counter-Strike 2 Update", "《反恐精英》更新") repeat verbatim
    // across separate patches. Only collapse them when they are within 12h of each other (same announcement).
    let is_recurring_patch_title = |t: &str| {
        t == "counterstrike2update" || t == "反恐精英更新" || t == "cs2更新"
    };
    if a == b {
        if is_recurring_patch_title(a) {
            return (pub_a - pub_b).abs() < 12 * 3600;
        }
        return true;
    }
    if a.len() >= 12 && b.len() >= 12 {
        let common = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
        if common >= 18 {
            return true;
        }
    }
    false
}

/// Pick the most recent items for the expanded ticker list with source diversity:
/// round-robin across sources (at most `per_source_cap` per source) so one high-frequency
/// feed cannot monopolize all 10 rows.
pub fn pick_diverse_recent(
    mut items: Vec<ArticleView>,
    n: usize,
    per_source_cap: usize,
) -> Vec<ArticleView> {
    items.sort_by(|a, b| b.published_at.cmp(&a.published_at));
    let mut picked: Vec<ArticleView> = Vec::with_capacity(n);
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut used: HashSet<String> = HashSet::new();

    for round_cap in 1..=per_source_cap.max(1) {
        for it in &items {
            if picked.len() >= n {
                picked.sort_by(|a, b| b.published_at.cmp(&a.published_at));
                return picked;
            }
            if used.contains(&it.id) {
                continue;
            }
            let c = counts.get(&it.source_id).copied().unwrap_or(0);
            if c < round_cap {
                counts.insert(it.source_id.clone(), c + 1);
                used.insert(it.id.clone());
                picked.push(it.clone());
            }
        }
    }
    // Chronological display order while preserving the per-source diversity cap.
    picked.sort_by(|a, b| b.published_at.cmp(&a.published_at));
    picked
}


/// Pick items for the expanded ticker list: CS2 first (chronological within group), then other
/// categories, with source diversity so no single feed fills the entire list.
pub fn pick_cs2_first_recent(
    items: Vec<ArticleView>,
    n: usize,
    per_source_cap: usize,
    cs2_quota: usize,
) -> Vec<ArticleView> {
    use crate::model::category;
    let (mut cs2, mut other): (Vec<_>, Vec<_>) = items
        .into_iter()
        .partition(|it| it.category == category::CS2);
    cs2.sort_by(|a, b| b.published_at.cmp(&a.published_at));
    other.sort_by(|a, b| b.published_at.cmp(&a.published_at));

    fn filled_diverse(pool: &[ArticleView], target: usize, per_source_cap: usize) -> Vec<ArticleView> {
        let target = target.min(pool.len());
        let mut chosen = pick_diverse_recent(pool.to_vec(), target, per_source_cap);
        if chosen.len() < target {
            let mut used: HashSet<String> = chosen.iter().map(|c| c.id.clone()).collect();
            for it in pool {
                if chosen.len() >= target {
                    break;
                }
                if used.insert(it.id.clone()) {
                    chosen.push(it.clone());
                }
            }
            chosen.sort_by(|a, b| b.published_at.cmp(&a.published_at));
        }
        chosen
    }

    let cs2_chosen = filled_diverse(&cs2, cs2_quota.min(n), per_source_cap);
    let other_chosen = filled_diverse(&other, n.saturating_sub(cs2_chosen.len()), per_source_cap);
    let mut out = cs2_chosen;
    out.extend(other_chosen);
    out.truncate(n);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ArticleView;

    fn make_view(id: &str, title: &str, category: &str, pub_at: i64, score: f64) -> ArticleView {
        ArticleView {
            id: id.into(),
            title: title.into(),
            summary: String::new(),
            url: format!("https://example.com/{id}"),
            source_id: "s1".into(),
            source_name: "源".into(),
            category: category.into(),
            published_at: pub_at,
            is_read: false,
            is_favorite: false,
            is_read_later: false,
            score,
        }
    }

    #[test]
    fn pinned_category_and_weight_boost_score() {
        let mut s = AppSettings::default();
        s.pinned_categories = vec!["汽车".to_string()];
        s.category_weights.insert("科技".to_string(), 2.0);
        let now = 1_800_000_000;
        let base = compute_ticker_score(now, 50, "财经", false, &s, now, false);
        let pinned = compute_ticker_score(now, 50, "汽车", false, &s, now, false);
        let weighted = compute_ticker_score(now, 50, "科技", false, &s, now, false);
        assert!(pinned > base + 500.0);
        assert!(weighted > base + 30.0);
    }

    #[test]
    fn ticker_rank_deduplicates_similar_titles() {
        let s = AppSettings::default();
        let now = 1_800_000_000;
        let items = vec![
            make_view("1", "某公司发布全新人工智能大模型产品", "科技", now, 200.0),
            make_view(
                "2",
                "某公司发布全新人工智能大模型产品",
                "科技",
                now - 60,
                190.0,
            ),
            make_view("3", "国际原油价格上涨两个百分点", "财经", now - 120, 180.0),
        ];
        let ranked = rank_for_ticker(items, &s, now, 10);
        assert_eq!(ranked.len(), 2);
        assert_eq!(ranked[0].id, "1");
    }

    #[test]
    fn diverse_recent_limits_monopolizing_source() {
        let now = 1_800_000_000;
        let mut items = Vec::new();
        for i in 0..12 {
            items.push(make_view(
                &format!("a{i}"),
                &format!("甲新闻{i}"),
                "科技",
                now - i,
                0.0,
            ));
        }
        // Patch source_id for first 10 items to "ithome"
        for it in items.iter_mut().take(10) {
            it.source_id = "ithome".into();
        }
        for i in 0..4 {
            let mut v = make_view(
                &format!("b{i}"),
                &format!("乙新闻{i}"),
                "财经",
                now - 10 - i,
                0.0,
            );
            v.source_id = "other".into();
            items.push(v);
        }
        let picked = pick_diverse_recent(items, 10, 4);
        assert_eq!(picked.len(), 10);
        assert_eq!(picked.iter().filter(|x| x.source_id == "other").count(), 4);
    }

    #[test]
    fn cs2_sources_and_category_outrank_other_industry_news() {
        let s = AppSettings::default();
        let now = 1_800_000_000;
        // Other news published 2h ago vs CS2 item published 20h ago (recency favors other news).
        let other_fresh = compute_ticker_score(now - 7200, 90, "科技", false, &s, now, false);
        let cs2_older = compute_ticker_score(now - 20 * 3600, 80, "CS2", false, &s, now, true);
        assert!(cs2_older > other_fresh, "CS2 older ({cs2_older}) should beat non-CS2 fresh ({other_fresh})");
        assert!(s.is_pinned_category("CS2"));
        assert!(s.is_pinned_category("电竞"));
        assert!(s.category_weight("CS2") > s.category_weight("科技"));
    }

    #[test]
    fn recurring_cs2_update_titles_not_collapsed_across_days() {
        let s = AppSettings::default();
        let now = 1_800_000_000;
        let day = 86_400;
        let items = vec![
            make_view("u2", "Counter-Strike 2 Update", "CS2", now - 2 * day, 2000.0),
            make_view("u1", "Counter-Strike 2 Update", "CS2", now - 10 * day, 1900.0),
            make_view("u1dup", "Counter-Strike 2 Update", "CS2", now - 10 * day - 60, 1800.0),
        ];
        let ranked = rank_for_ticker(items, &s, now, 10);
        assert_eq!(ranked.len(), 2, "distinct patches separated by days must not be collapsed");
    }

    #[test]
    fn cs2_first_recent_prioritizes_cs2_over_newer_non_cs2() {
        use crate::model::category;
        let now = 1_800_000_000;
        let mut items = Vec::new();
        for i in 0..12 {
            items.push(make_view(&format!("n{i}"), &format!("行业新闻{i}"), "科技", now - i * 60, 0.0));
        }
        for i in 0..4 {
            items.push(make_view(&format!("c{i}"), &format!("CS2 更新 {i}"), category::CS2, now - 7200 - i * 3600, 0.0));
        }
        let out = pick_cs2_first_recent(items, 10, 3, 5);
        assert_eq!(out.len(), 10);
        assert_eq!(out.iter().filter(|i| i.category == category::CS2).count(), 4, "all available CS2 items included");
        assert!(out.iter().take(4).all(|i| i.category == category::CS2), "CS2 items appear at top");
    }
}
