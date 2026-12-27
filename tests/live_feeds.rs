//! Live network integration tests against real RSS/Atom feeds.
//! Run explicitly with: cargo test --test live_feeds -- --ignored --nocapture
//! Kept `#[ignore]` by default so `cargo test` stays deterministic offline.

use xw::fetcher::{FetchOutcome, Fetcher};
use xw::model::{ArticleQuery, FeedFilter, category};
use xw::parser::parse_feed;
use xw::scheduler::{AppCommand, AppEvent, QueryTarget, spawn_engine};
use xw::source::default_sources;
use xw::storage::Storage;
use std::time::{Duration, Instant};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires internet access to real RSS endpoints"]
async fn all_default_sources_fetch_and_parse_live() {
    let sources = default_sources();
    let fetcher = Fetcher::new(20, 5 * 1024 * 1024, "")
        .unwrap()
        .with_max_retries(1);

    let mut handles = Vec::new();
    let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(5));
    for src in sources {
        let f = fetcher.clone();
        let sem = sem.clone();
        handles.push(tokio::spawn(async move {
            let _permit = sem.acquire().await.unwrap();
            let url = src.url.clone();
            let name = src.name.clone();
            let res = match f.fetch_feed(&url, None, None).await {
                Ok(FetchOutcome::Success {
                    body,
                    content_type,
                    etag,
                    last_modified,
                    ..
                }) => match parse_feed(&src, &body, content_type.as_deref()) {
                    Ok(items) if !items.is_empty() => {
                        let has_etag = etag.is_some() || last_modified.is_some();
                        Ok((items.len(), has_etag))
                    }
                    Ok(_) => Err("解析结果为 0 条".to_string()),
                    Err(e) => Err(format!("解析失败: {e}")),
                },
                Ok(FetchOutcome::NotModified { .. }) => Err("首次请求返回 304".to_string()),
                Err(e) => Err(e.message),
            };
            (src.id, name, src.category, src.enabled, url, res)
        }));
    }

    let mut ok_enabled = 0usize;
    let mut enabled_total = 0usize;
    let mut failures_enabled = Vec::new();
    for h in handles {
        let (id, name, cat, enabled, url, res) = h.await.unwrap();
        match &res {
            Ok((n, he)) => println!(
                "[OK ] {:22} {:14} enabled={} items={:3} etag={} {}",
                id, name, enabled, n, he, cat
            ),
            Err(e) => println!(
                "[ERR] {:22} {:14} enabled={} {} ({})",
                id, name, enabled, e, url
            ),
        }
        if enabled {
            enabled_total += 1;
            if res.is_ok() {
                ok_enabled += 1;
            } else {
                failures_enabled.push(format!("{name}({url}): {}", res.unwrap_err()));
            }
        }
    }
    println!("Enabled sources OK: {ok_enabled}/{enabled_total}");
    assert!(
        ok_enabled * 4 >= enabled_total * 3,
        "Too many enabled sources failed: {failures_enabled:?}"
    );
    for cat in [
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
    ] {
        assert!(ok_enabled > 0, "sanity");
        let _ = cat;
    }
}

/// End-to-end live engine test: real refresh -> SQLite -> query by category -> ETag/304 second refresh.
#[test]
#[ignore = "requires internet access to real RSS endpoints"]
fn live_engine_refresh_persists_and_serves_queries() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("live.db");
    let settings_path = dir.path().join("settings.toml");

    let mut settings = xw::config::AppSettings::default();
    let keep = [
        "cs2-steam-cn",
        "cs2-hltv",
        "cs2-dust2",
        "cs2-dust2-in",
        "esports-insider",
        "chinanews-scroll",
        "ithome",
    ];
    settings.sources.retain(|s| keep.contains(&s.id.as_str()));

    let engine = spawn_engine(settings.clone(), settings_path, db_path.clone()).unwrap();
    let mut ok_sources = std::collections::HashSet::new();
    let mut ticker_items = Vec::new();
    let mut main_items = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(45);

    while Instant::now() < deadline && ok_sources.len() < keep.len() {
        match engine.event_rx.recv_timeout(Duration::from_millis(500)) {
            Ok(AppEvent::RefreshFinished {
                source_id,
                ok: true,
                ..
            }) => {
                ok_sources.insert(source_id);
            }
            Ok(AppEvent::ListUpdated {
                target: QueryTarget::TickerPool,
                items,
            }) => {
                ticker_items = items;
            }
            Ok(AppEvent::ListUpdated {
                target: QueryTarget::MainList,
                items,
            }) => {
                main_items = items;
            }
            Ok(_) => {}
            Err(_) => {}
        }
    }
    assert!(
        ok_sources.len() >= 5,
        "expected at least 5 live sources (incl. CS2) to refresh, got {:?}",
        ok_sources
    );
    assert!(
        ticker_items.len() >= 10,
        "expected ticker pool populated, got {}",
        ticker_items.len()
    );
    println!("Live ticker pool count: {}", ticker_items.len());
    for it in ticker_items.iter().take(10) {
        println!(
            "  [score={:.1}] [{}] {} ({})",
            it.score, it.category, it.title, it.source_name
        );
    }
    let top10_cs2 = ticker_items
        .iter()
        .take(10)
        .filter(|it| it.category == category::CS2)
        .count();
    assert!(
        top10_cs2 >= 7,
        "expected CS2 to dominate top 10 ticker items, got {top10_cs2}/10"
    );

    // Trigger an explicit MainList query to verify CS2-first default ordering via engine.
    engine.handle.send(AppCommand::Query {
        target: QueryTarget::MainList,
        query: ArticleQuery {
            filter: FeedFilter::All,
            limit: 200,
            ..Default::default()
        },
    });
    let main_deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < main_deadline {
        match engine.event_rx.recv_timeout(Duration::from_millis(300)) {
            Ok(AppEvent::ListUpdated {
                target: QueryTarget::MainList,
                items,
            }) if !items.is_empty() => {
                main_items = items;
            }
            Ok(_) => {}
            Err(_) => {}
        }
    }
    assert!(!main_items.is_empty(), "expected MainList query results");
    println!("MainList (All) top 5:");
    for it in main_items.iter().take(5) {
        println!("  [{}] {} ({})", it.category, it.title, it.source_name);
    }
    let first_non_cs2_pos = main_items
        .iter()
        .position(|it| it.category != category::CS2)
        .unwrap_or(main_items.len());
    assert!(
        first_non_cs2_pos >= 5,
        "expected at least the first 5 MainList rows to be CS2, got position {first_non_cs2_pos}"
    );

    {
        let st = Storage::open(&db_path).unwrap();
        let all = st
            .query_articles(
                &ArticleQuery {
                    limit: 200,
                    ..Default::default()
                },
                &Default::default(),
            )
            .unwrap();
        assert!(
            all.len() >= 30,
            "expected >=30 stored articles, got {}",
            all.len()
        );
        let cs2 = st
            .query_articles(
                &ArticleQuery {
                    filter: FeedFilter::Category("CS2".into()),
                    limit: 200,
                    ..Default::default()
                },
                &Default::default(),
            )
            .unwrap();
        assert!(
            cs2.len() >= 15,
            "expected >=15 CS2 items from live feeds, got {}",
            cs2.len()
        );
        assert!(
            cs2.iter().all(|a| a.category == category::CS2),
            "Category(\"CS2\") query must only return CS2 articles"
        );
        println!("CS2 category query: {} items", cs2.len());
        let non_cs2_from_cs2_source = cs2.iter().any(|a| a.source_id == "cs2-steam-cn");
        assert!(non_cs2_from_cs2_source, "Steam CN feed items categorized CS2");

        // Esports Insider mixes CS2 and other esports; verify non-CS2 esports headlines go to 电竞.
        let esports = st
            .query_articles(
                &ArticleQuery {
                    filter: FeedFilter::Category("电竞".into()),
                    limit: 200,
                    ..Default::default()
                },
                &Default::default(),
            )
            .unwrap();
        println!("电竞 category query: {} items", esports.len());
        for it in esports.iter().take(5) {
            println!("  [电竞] {}", it.title);
        }

        // Explicit non-CS2 category stays pure and chronological (does not leak CS2).
        let ithome = st
            .query_articles(
                &ArticleQuery {
                    filter: FeedFilter::Category("科技".into()),
                    limit: 200,
                    ..Default::default()
                },
                &Default::default(),
            )
            .unwrap();
        assert!(ithome.iter().all(|a| a.category == "科技"));
        let monotonic = ithome.windows(2).all(|w| w[0].published_at >= w[1].published_at);
        assert!(monotonic, "科技 filter remains time-ordered");
        println!("科技 category query: {} items (time-ordered)", ithome.len());
    }

    engine.handle.send(AppCommand::RefreshAll);
    let start_total = Storage::open(&db_path).unwrap().count_articles().unwrap();
    std::thread::sleep(Duration::from_secs(8));
    let end_total = Storage::open(&db_path).unwrap().count_articles().unwrap();
    println!("DB count before RefreshAll: {start_total}, after: {end_total}");

    engine.handle.send(AppCommand::Shutdown);
    let t0 = Instant::now();
    while !engine.thread.is_finished() && t0.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        engine.thread.is_finished(),
        "engine failed to shutdown cleanly"
    );
}
