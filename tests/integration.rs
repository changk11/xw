//! Integration tests: real HTTP over localhost against a scripted test server, and
//! end-to-end engine tests (fetch -> parse -> dedup -> SQLite -> query / flags / sources).

use xw::config::AppSettings;
use xw::fetcher::{FetchOutcome, Fetcher};
use xw::model::{ArticleQuery, FeedFilter, SourceConfig};
use xw::parser::parse_feed;
use xw::scheduler::{
    AppCommand, AppEvent, EngineChannels, FlagKind, QueryTarget, spawn_engine,
};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

struct TestServer {
    base_url: String,
    version: Arc<Mutex<String>>,
    flaky_attempts: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let version = Arc::new(Mutex::new("v1".to_string()));
        let flaky_attempts = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));

        let ver_c = Arc::clone(&version);
        let flaky_c = Arc::clone(&flaky_attempts);
        let stop_c = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !stop_c.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let vc = Arc::clone(&ver_c);
                        let fc = Arc::clone(&flaky_c);
                        thread::spawn(move || handle_conn(stream, vc, fc));
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            base_url,
            version,
            flaky_attempts,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn bump_version(&self, v: &str) {
        *self.version.lock().unwrap() = v.to_string();
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn rss_body(tag: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>本地测试源 {tag}</title><link>http://localhost</link>
<item><guid>{tag}-1</guid><title>科技突破：人工智能芯片 {tag}</title><link>http://127.0.0.1/news/{tag}-1?utm_source=rss</link><description><![CDATA[<p>这是 {tag} 的摘要 <script>evil()</script>正文</p>]]></description><pubDate>Sun, 27 Dec 2026 08:00:00 GMT</pubDate></item>
<item><guid>{tag}-2</guid><title>新能源汽车销量增长 {tag}</title><link>http://127.0.0.1/news/{tag}-2</link><description>电动车与汽车销量数据</description><pubDate>Sun, 27 Dec 2026 07:00:00 GMT</pubDate></item>
</channel></rss>"#
    )
}

fn send_response(stream: &mut TcpStream, status: &str, extra_headers: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn handle_conn(mut stream: TcpStream, version: Arc<Mutex<String>>, flaky: Arc<AtomicUsize>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut first_line = String::new();
    if reader.read_line(&mut first_line).unwrap_or(0) == 0 {
        return;
    }
    let path = first_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .to_string();
    let mut inm = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some(rest) = line.to_ascii_lowercase().strip_prefix("if-none-match:") {
            inm = rest.trim().to_string();
        }
    }

    match path.as_str() {
        "/feed" | "/custom-feed" => {
            let v = version.lock().unwrap().clone();
            let etag = format!("\"{v}\"");
            if inm == etag {
                send_response(
                    &mut stream,
                    "304 Not Modified",
                    &format!("ETag: {etag}\r\n"),
                    b"",
                );
            } else {
                send_response(
                    &mut stream,
                    "200 OK",
                    &format!(
                        "Content-Type: application/rss+xml; charset=utf-8\r\nETag: {etag}\r\nCache-Control: no-cache\r\n"
                    ),
                    rss_body(&v).as_bytes(),
                );
            }
        }
        "/flaky" => {
            let n = flaky.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                send_response(
                    &mut stream,
                    "500 Internal Server Error",
                    "Content-Type: text/plain\r\n",
                    b"boom",
                );
            } else {
                send_response(
                    &mut stream,
                    "200 OK",
                    "Content-Type: application/rss+xml\r\n",
                    rss_body("flaky").as_bytes(),
                );
            }
        }
        "/always-500" => {
            send_response(
                &mut stream,
                "500 Internal Server Error",
                "Content-Type: text/plain\r\n",
                b"permanent",
            );
        }
        "/html" => {
            send_response(
                &mut stream,
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                b"<!DOCTYPE html><html><body>Verify you are human</body></html>",
            );
        }
        "/huge" => {
            let big = vec![b'a'; 1024 * 1024];
            send_response(
                &mut stream,
                "200 OK",
                "Content-Type: application/xml\r\n",
                &big,
            );
        }
        "/timeout" => {
            thread::sleep(Duration::from_secs(6));
            send_response(
                &mut stream,
                "200 OK",
                "Content-Type: application/xml\r\n",
                rss_body("slow").as_bytes(),
            );
        }
        "/ratelimit" => {
            send_response(
                &mut stream,
                "429 Too Many Requests",
                "Retry-After: 1\r\n",
                b"rate limited",
            );
        }
        _ => {
            send_response(
                &mut stream,
                "404 Not Found",
                "Content-Type: text/plain\r\n",
                b"not found",
            );
        }
    }
}

fn make_source(id: &str, url: String) -> SourceConfig {
    SourceConfig {
        id: id.into(),
        name: format!("测试源 {id}"),
        url,
        category: "科技".into(),
        enabled: true,
        priority: 60,
        refresh_interval_secs: 600,
        interest_weight: 1.0,
        is_cs2: false,
        filter_cs2_only: false,
        etag: None,
        last_modified: None,
        last_fetched_at: None,
        last_success_at: None,
        last_error: None,
        consecutive_failures: 0,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetcher_handles_etag_304_and_xml_labeled_html() {
    let srv = TestServer::start();
    let fetcher = Fetcher::new(5, 5 * 1024 * 1024, "").unwrap();

    let out1 = fetcher
        .fetch_feed(&srv.url("/feed"), None, None)
        .await
        .unwrap();
    let etag = match out1 {
        FetchOutcome::Success {
            ref body, ref etag, ..
        } => {
            assert_eq!(etag.as_deref(), Some("\"v1\""));
            let src = make_source("s1", srv.url("/feed"));
            let items = parse_feed(&src, body, Some("application/rss+xml")).unwrap();
            assert_eq!(items.len(), 2);
            assert!(!items[0].summary.contains("evil"));
            etag.clone()
        }
        _ => panic!("expected 200"),
    };

    // Second request with ETag -> 304 NotModified
    let out2 = fetcher
        .fetch_feed(&srv.url("/feed"), etag.as_deref(), None)
        .await
        .unwrap();
    assert!(matches!(out2, FetchOutcome::NotModified { .. }));

    // Bump server version -> 200 with new ETag
    srv.bump_version("v2");
    let out3 = fetcher
        .fetch_feed(&srv.url("/feed"), etag.as_deref(), None)
        .await
        .unwrap();
    assert!(matches!(out3, FetchOutcome::Success { .. }));

    // HTML challenge page must be rejected at fetch time
    let err = fetcher
        .fetch_feed(&srv.url("/html"), None, None)
        .await
        .unwrap_err();
    assert!(
        err.message.contains("网页") || err.message.contains("RSS"),
        "unexpected msg: {}",
        err.message
    );
    assert!(!err.retryable);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetcher_retries_5xx_and_rejects_oversized_or_timeouts() {
    let srv = TestServer::start();
    // Fast retry by using max_retries=1 on a 500 then 200 endpoint
    let fetcher = Fetcher::new(2, 5 * 1024 * 1024, "").unwrap();
    let out = fetcher
        .fetch_feed(&srv.url("/flaky"), None, None)
        .await
        .unwrap();
    assert!(
        matches!(out, FetchOutcome::Success { .. }),
        "flaky feed should succeed after retry"
    );
    assert!(srv.flaky_attempts.load(Ordering::SeqCst) >= 2);

    // Oversized body
    let small_fetcher = Fetcher::new(5, 256 * 1024, "").unwrap();
    let err = small_fetcher
        .fetch_feed(&srv.url("/huge"), None, None)
        .await
        .unwrap_err();
    assert!(
        !err.retryable,
        "oversized body should not be retried: {err:?}"
    );

    // Timeout (timeout=1s, server sleeps 4s)
    let short_fetcher = Fetcher::new(5, 5 * 1024 * 1024, "")
        .unwrap()
        .with_max_retries(0);
    let t0 = Instant::now();
    let err = short_fetcher
        .fetch_feed(&srv.url("/timeout"), None, None)
        .await
        .unwrap_err();
    assert!(err.retryable, "timeout should be retryable: {err:?}");
    assert!(
        t0.elapsed() < Duration::from_secs(15),
        "timeout retry took too long"
    );
}

/// A source whose fetch always fails must record error status in SourcesUpdated while cached articles remain queryable.
#[test]
fn engine_end_to_end_local_sources_flags_persistence_and_error_state() {
    let srv = TestServer::start();
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("news.db");
    let settings_path = dir.path().join("settings.toml");

    let mut settings = xw::config::AppSettings::default();
    settings.sources = vec![
        make_source("src-good", srv.url("/feed")),
        make_source("src-bad", srv.url("/always-500")),
    ];
    settings.show_ticker = true;
    settings.retention_days = 14;

    let engine = spawn_engine(settings, settings_path.clone(), db_path.clone()).unwrap();
    let events = collect_events(&engine, Duration::from_secs(10), |evs| {
        let has_good = evs.iter().any(|e| matches!(e, AppEvent::ListUpdated { target: QueryTarget::TickerPool, items } if items.len() >= 2));
        let has_bad_err = evs.iter().any(|e| matches!(e, AppEvent::RefreshFinished { source_id, ok: false, .. } if source_id == "src-bad"));
        has_good && has_bad_err
    });
    assert!(events.iter().any(|e| matches!(e, AppEvent::ListUpdated { target: QueryTarget::TickerPool, items } if items.len() == 2)),
        "expected 2 ticker pool items, got events: {}", summarize(&events));

    // Toggle favorite + read on first ticker item
    let first_id = events
        .iter()
        .find_map(|e| match e {
            AppEvent::ListUpdated {
                target: QueryTarget::TickerPool,
                items,
            } if !items.is_empty() => Some(items[0].id.clone()),
            _ => None,
        })
        .unwrap();

    engine.handle.send(AppCommand::ToggleFlag {
        id: first_id.clone(),
        flag: FlagKind::Favorite,
    });
    engine.handle.send(AppCommand::ToggleFlag {
        id: first_id.clone(),
        flag: FlagKind::Read,
    });
    engine.handle.send(AppCommand::Query {
        query: ArticleQuery {
            filter: FeedFilter::Favorites,
            search: String::new(),
            limit: 50,
            offset: 0,
        },
        target: QueryTarget::MainList,
    });

    let evs = collect_events(&engine, Duration::from_secs(5), |evs| {
        evs.iter().any(|e| matches!(e, AppEvent::ListUpdated { target: QueryTarget::MainList, items } if items.len() == 1 && items[0].is_favorite && items[0].is_read))
    });
    assert!(evs.iter().any(|e| matches!(e, AppEvent::ListUpdated { target: QueryTarget::MainList, items } if items.len() == 1 && items[0].is_favorite)),
        "favorite query failed: {}", summarize(&evs));

    // Add custom RSS source -> validated by live fetch, then persisted
    engine.handle.send(AppCommand::AddSource {
        name: "自定义源".into(),
        url: srv.url("/custom-feed"),
        category: "财经".into(),
    });
    let evs = collect_events(&engine, Duration::from_secs(10), |evs| {
        evs.iter()
            .any(|e| matches!(e, AppEvent::ImportExportResult { ok: true, .. }))
    });
    assert!(
        evs.iter()
            .any(|e| matches!(e, AppEvent::ImportExportResult { ok: true, .. })),
        "add source failed: {}",
        summarize(&evs)
    );

    // Add invalid RSS source (HTML page) -> must fail and NOT persist
    engine.handle.send(AppCommand::AddSource {
        name: "假源".into(),
        url: srv.url("/html"),
        category: "科技".into(),
    });
    let evs = collect_events(&engine, Duration::from_secs(10), |evs| {
        evs.iter().any(|e| matches!(e, AppEvent::ImportExportResult { ok: false, message } if message.contains("失败") || message.contains("RSS") || message.contains("网页")))
    });
    assert!(
        evs.iter()
            .any(|e| matches!(e, AppEvent::ImportExportResult { ok: false, .. })),
        "HTML source add should fail"
    );

    // Disable source and verify persisted in settings.toml
    engine
        .handle
        .send(AppCommand::ToggleSource("src-bad".into(), false));
    let evs = collect_events(&engine, Duration::from_secs(5), |evs| {
        evs.iter().any(|e| matches!(e, AppEvent::SourcesUpdated { sources, settings } if sources.iter().any(|s| s.source_id == "src-bad" && !s.enabled) && settings.sources.iter().any(|s| s.id == "src-bad" && !s.enabled)))
    });
    assert!(evs.iter().any(|e| matches!(e, AppEvent::SourcesUpdated { sources, .. } if sources.iter().any(|s| s.source_id == "src-bad" && !s.enabled))));

    // Shutdown engine and verify SQLite file retains favorites, settings.toml retains toggle
    engine.handle.send(AppCommand::Shutdown);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !engine.thread.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        engine.thread.is_finished(),
        "engine thread did not exit on Shutdown"
    );
    engine.thread.join().unwrap();

    let saved = xw::config::AppSettings::load(&settings_path).unwrap();
    assert!(
        saved
            .sources
            .iter()
            .any(|s| s.id == "src-bad" && !s.enabled)
    );
    assert!(saved.sources.iter().any(|s| s.name == "自定义源"));
    assert!(!saved.sources.iter().any(|s| s.name == "假源"));

    let reopened = xw::storage::Storage::open(&db_path).unwrap();
    let favs = reopened
        .query_articles(
            &ArticleQuery {
                filter: FeedFilter::Favorites,
                ..Default::default()
            },
            &HashMap::new(),
        )
        .unwrap();
    assert_eq!(favs.len(), 1);
    assert!(favs[0].is_favorite && favs[0].is_read);
}

fn collect_events(
    engine: &EngineChannels,
    timeout: Duration,
    done: impl Fn(&[AppEvent]) -> bool,
) -> Vec<AppEvent> {
    let mut all = Vec::new();
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        match engine.event_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(ev) => all.push(ev),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if done(&all) {
            break;
        }
    }
    all
}

fn summarize(evs: &[AppEvent]) -> String {
    evs.iter()
        .map(|e| match e {
            AppEvent::ListUpdated { target, items } => format!("List({target:?}, {})", items.len()),
            AppEvent::RefreshFinished { source_id, ok, .. } => {
                format!("Refresh({source_id}, ok={ok})")
            }
            AppEvent::StatusMessage { text, .. } => format!("Status({text})"),
            AppEvent::ImportExportResult { ok, message } => {
                format!("ImportExport({ok}, {message})")
            }
            AppEvent::SourcesUpdated { sources, .. } => format!("Sources({})", sources.len()),
            _ => "Other".into(),
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Minimal HTTP forward-proxy simulator:
/// - Good proxy: answers absolute-URI GET requests immediately with a valid RSS body.
/// - Stalling proxy: accepts connections and holds them open for `stall` before closing (simulating a dead/unreachable proxy).
struct ProxyStub {
    addr: String,
    stop: Arc<AtomicBool>,
}

impl ProxyStub {
    fn start_good(rss_body: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = Arc::clone(&stop);
        thread::spawn(move || {
            while !stop_c.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        thread::spawn(move || {
                            let mut s = stream;
                            let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
                            let mut reader = BufReader::new(s.try_clone().unwrap());
                            let mut line = String::new();
                            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                                return;
                            }
                            loop {
                                let mut h = String::new();
                                if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty()
                                {
                                    break;
                                }
                            }
                            let body = rss_body.as_bytes();
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/rss+xml; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = s.write_all(hdr.as_bytes());
                            let _ = s.write_all(body);
                            let _ = s.flush();
                        });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self { addr, stop }
    }

    fn start_stalling(stall: Duration) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = Arc::clone(&stop);
        thread::spawn(move || {
            while !stop_c.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        thread::spawn(move || {
                            thread::sleep(stall);
                            drop(stream);
                        });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self { addr, stop }
    }
}

impl Drop for ProxyStub {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[test]
fn engine_switches_proxy_and_ignores_stale_inflight_failures() {
    const RSS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>ProxyFeed</title><link>https://example.com</link><description>t</description>
<item><title>代理恢复测试标题一号</title><link>https://example.com/a1</link><guid>a1</guid><pubDate>Sun, 27 Dec 2026 08:00:00 GMT</pubDate><description>摘要一</description></item>
<item><title>代理恢复测试标题二号</title><link>https://example.com/a2</link><guid>a2</guid><pubDate>Sun, 27 Dec 2026 08:05:00 GMT</pubDate><description>摘要二</description></item>
</channel></rss>"#;

    let good_proxy = ProxyStub::start_good(RSS);
    let bad_proxy = ProxyStub::start_stalling(Duration::from_secs(8));
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("news.db");
    let cfg = dir.path().join("settings.toml");

    let mut s1 = make_source("p1", "http://example.invalid/one.xml".into());
    let mut s2 = make_source("p2", "http://example.invalid/two.xml".into());
    let mut s3 = make_source("p3", "http://example.invalid/three.xml".into());
    s1.refresh_interval_secs = 300;
    s2.refresh_interval_secs = 300;
    s3.refresh_interval_secs = 300;

    let mut settings = AppSettings::default();
    settings.sources = vec![s1, s2, s3];
    settings.proxy_url = format!("http://{}", bad_proxy.addr);
    settings.http_timeout_secs = 20;

    let engine = spawn_engine(settings.clone(), cfg, db).unwrap();
    // Let initial fetches start against the stalling proxy and still be in flight.
    thread::sleep(Duration::from_millis(600));

    // User fixes proxy and immediately triggers RefreshAll (tray "立即刷新" equivalent).
    let mut good_settings = settings.clone();
    good_settings.proxy_url = format!("http://{}", good_proxy.addr);
    engine
        .handle
        .send(AppCommand::ReloadSettings(good_settings));
    engine.handle.send(AppCommand::RefreshAll);

    let evs = collect_events(&engine, Duration::from_secs(20), |evs| {
        // Done once we have observed >=3 ok=true RefreshFinished events for our 3 sources.
        evs.iter()
            .filter(|e| matches!(e, AppEvent::RefreshFinished { source_id, ok: true, .. } if matches!(source_id.as_str(), "p1" | "p2" | "p3")))
            .count() >= 3
    });

    let ok_sources: std::collections::HashSet<&str> = evs
        .iter()
        .filter_map(|e| match e {
            AppEvent::RefreshFinished {
                source_id,
                ok: true,
                ..
            } if matches!(source_id.as_str(), "p1" | "p2" | "p3") => Some(source_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        ok_sources.len(),
        3,
        "expected all 3 sources to succeed via good proxy, events: {}",
        summarize(&evs)
    );

    // Verify final SourcesUpdated shows no default-source error states caused by stale bad-proxy tasks.
    let last_sources_err = evs.iter().rev().find_map(|e| match e {
        AppEvent::SourcesUpdated { sources, .. } => Some(
            sources
                .iter()
                .filter(|s| !s.last_error.is_empty() && !s.fetching)
                .count(),
        ),
        _ => None,
    });
    assert_eq!(
        last_sources_err,
        Some(0),
        "no sources should remain in error after proxy recovery: {}",
        summarize(&evs)
    );

    engine.handle.send(AppCommand::Shutdown);
    let start = Instant::now();
    while !engine.thread.is_finished() && start.elapsed() < Duration::from_secs(10) {
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        engine.thread.is_finished(),
        "engine thread should exit cleanly"
    );
    engine.thread.join().unwrap();
}

#[test]
#[ignore = "opens a browser tab via the OS default handler"]
fn open_in_browser_launches_default_browser() {
    // Serve a tiny page on localhost so browser launch works even offline.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = Arc::clone(&stop);
    thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        while !stop_c.load(Ordering::Relaxed) {
            if let Ok((mut s, _)) = listener.accept() {
                let body = b"<html><meta charset='utf-8'><body><h1>xw browser-open check OK</h1></body></html>";
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(hdr.as_bytes());
                let _ = s.write_all(body);
            } else {
                thread::sleep(Duration::from_millis(20));
            }
        }
    });
    let url = format!("http://{addr}/verify");
    let res = xw::platform::open_in_browser(&url);
    thread::sleep(Duration::from_secs(2));
    stop.store(true, Ordering::Relaxed);
    assert!(res.is_ok(), "open_in_browser failed: {res:?}");
}
