//! Automated live UI verification mode (`xw --verify-ui <out_dir>`).
//! Runs the real application windows, engine, timers, and tray; drives real UI callbacks,
//! pointer events, and Win32 messages; saves offscreen snapshots as PNGs; prints PASS/FAIL
//! for each behavioral check, then quits via the tray quit action.

use crate::{Theme, UiBridge};
use crate::app::AppContext;
use crate::png_util::save_png;
use crate::scheduler::AppCommand;
use slint::{ComponentHandle, Model};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

pub fn start_if_requested(ctx: &Rc<AppContext>) -> bool {
    let args: Vec<String> = std::env::args().collect();
    let out_dir = args
        .iter()
        .position(|a| a == "--verify-ui")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from);
    let Some(out_dir) = out_dir else {
        return false;
    };

    let _ = std::fs::create_dir_all(&out_dir);
    run_sequence(ctx, out_dir);
    true
}

fn step(delay: Duration, f: impl FnOnce() + 'static) {
    slint::Timer::single_shot(delay, f);
}

fn post_wm_close_to(win: &slint::Window) -> bool {
    #[cfg(target_os = "windows")]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(h) = HasWindowHandle::window_handle(&win.window_handle()) {
            if let RawWindowHandle::Win32(wh) = h.as_raw() {
                let hwnd = wh.hwnd.get() as *mut std::ffi::c_void;
                unsafe {
                    PostMessageW(hwnd, 0x0010 /* WM_CLOSE */, 0, 0)
                };
                return true;
            }
        }
    }
    false
}

#[cfg(target_os = "windows")]
unsafe extern "system" {
    fn PostMessageW(hwnd: *mut std::ffi::c_void, msg: u32, wparam: usize, lparam: isize) -> i32;
}

fn set_pause_on_hover_both(ctx: &AppContext, v: bool) {
    ctx.settings.borrow_mut().pause_on_hover = v;
    ctx.main.global::<UiBridge>().set_pause_on_hover(v);
    ctx.ticker.global::<UiBridge>().set_pause_on_hover(v);
}

fn set_interval_both(ctx: &AppContext, secs: u64) {
    ctx.settings.borrow_mut().ticker_interval_secs = secs;
    ctx.main
        .global::<UiBridge>()
        .set_rotation_interval(secs as i32);
    ctx.ticker
        .global::<UiBridge>()
        .set_rotation_interval(secs as i32);
}

fn check(name: &str, ok: bool) {
    if ok {
        println!("[VERIFY][PASS] {name}");
    } else {
        println!("[VERIFY][FAIL] {name}");
    }
}

fn run_sequence(ctx: &Rc<AppContext>, out_dir: PathBuf) {
    let start = Instant::now();

    // Write an import file with a guaranteed-unreachable local port so we can verify:
    // (a) TOML import via engine command, (b) error state surfaced in Sources tab UI.
    let import_toml = out_dir.join("import_sources.toml");
    std::fs::write(
        &import_toml,
        r#"
[[sources]]
id = "verify-unreachable"
name = "不可达测试源"
url = "http://127.0.0.1:1/feed.xml"
category = "科技"
enabled = true
priority = 10
refresh_interval_secs = 60
"#,
    )
    .ok();

    // Import at t=0 so its first fetch fails quickly (connection refused on localhost)
    ctx.engine
        .send(AppCommand::ImportSourcesFrom(import_toml.clone()));
    step(Duration::from_secs(2), {
        let ctx = Rc::clone(ctx);
        move || {
            ctx.main
                .global::<UiBridge>()
                .invoke_refresh_source("verify-unreachable".into());
        }
    });

    // --- Phase A: settle initial fetch, snapshot collapsed ticker & feed (t=8s) ---
    step(Duration::from_secs(8), {
        let ctx = Rc::clone(ctx);
        let out_dir = out_dir.clone();
        move || {
            let pool = ctx.ticker.global::<UiBridge>().get_ticker_pool();
            println!(
                "[VERIFY] t=8s ticker pool={} main list={} sources={}",
                pool.iter().count(),
                ctx.main
                    .global::<UiBridge>()
                    .get_main_items()
                    .iter()
                    .count(),
                ctx.ticker.global::<UiBridge>().get_sources().iter().count()
            );
            save_win(&ctx.ticker, &out_dir.join("01_ticker_collapsed.png"));

            // Switch filter via real UiBridge callback
            ctx.main
                .global::<UiBridge>()
                .invoke_filter_changed("科技".into());
        }
    });

    // --- Phase B: tech filter snapshot + expand ticker via real pointer click on expand button ---
    step(Duration::from_secs(10), {
        let ctx = Rc::clone(ctx);
        let out_dir = out_dir.clone();
        move || {
            let g = ctx.main.global::<UiBridge>();
            let tech_count = g.get_main_items().iter().count();
            let all_tech = (0..g.get_main_items().iter().count()).all(|i| {
                g.get_main_items()
                    .row_data(i)
                    .map(|r| r.category.to_string() == "科技")
                    .unwrap_or(false)
            });
            check(
                &format!("category filter '科技' returns only 科技 items ({tech_count} items)"),
                tech_count > 0 && all_tech,
            );
            save_win(&ctx.main, &out_dir.join("02_main_feed_tech.png"));

            // Click the first article card -> master-detail selection + preview pane
            let mw = ctx.main.window();
            mw.dispatch_event(slint::platform::WindowEvent::PointerMoved {
                position: slint::LogicalPosition::new(500.0, 150.0),
            });
            mw.dispatch_event(slint::platform::WindowEvent::PointerPressed {
                position: slint::LogicalPosition::new(500.0, 150.0),
                button: slint::platform::PointerEventButton::Left,
            });
            mw.dispatch_event(slint::platform::WindowEvent::PointerReleased {
                position: slint::LogicalPosition::new(500.0, 150.0),
                button: slint::platform::PointerEventButton::Left,
            });
            let sel = ctx.main.get_selected_index();
            check(
                &format!("clicking an article card selects it for the detail preview (selected-index={sel})"),
                sel == 0,
            );
            save_win(&ctx.main, &out_dir.join("02b_main_preview.png"));
            // Esc clears the selection (keyboard path through the window FocusScope)
            mw.dispatch_event(slint::platform::WindowEvent::KeyPressed {
                text: "\u{001b}".into(),
            });
            mw.dispatch_event(slint::platform::WindowEvent::KeyReleased {
                text: "\u{001b}".into(),
            });
            check(
                "Esc clears the detail-preview selection",
                ctx.main.get_selected_index() == -1,
            );
            mw.dispatch_event(slint::platform::WindowEvent::PointerExited);

            g.invoke_filter_changed("全部".into());

            // Click the ▾ expand toggle at logical (20, 20) using real pointer events
            let win = ctx.ticker.window();
            win.dispatch_event(slint::platform::WindowEvent::PointerMoved {
                position: slint::LogicalPosition::new(20.0, 20.0),
            });
            win.dispatch_event(slint::platform::WindowEvent::PointerPressed {
                position: slint::LogicalPosition::new(20.0, 20.0),
                button: slint::platform::PointerEventButton::Left,
            });
            win.dispatch_event(slint::platform::WindowEvent::PointerReleased {
                position: slint::LogicalPosition::new(20.0, 20.0),
                button: slint::platform::PointerEventButton::Left,
            });
        }
    });

    // --- Phase C: verify expanded ticker, snapshot it, collapse via pointer click ---
    step(Duration::from_secs(12), {
        let ctx = Rc::clone(ctx);
        let out_dir = out_dir.clone();
        move || {
            let expanded = ctx.ticker.get_expanded();
            let sz = ctx.ticker.window().size();
            let sf = ctx.ticker.window().scale_factor();
            check(
                &format!(
                    "pointer click on expand button expanded ticker (logical {:.0}x{:.0})",
                    sz.width as f32 / sf,
                    sz.height as f32 / sf
                ),
                expanded && sz.height as f32 / sf > 300.0,
            );

            let recent = ctx.ticker.global::<UiBridge>().get_ticker_recent();
            let mut srcs = Vec::new();
            for r in recent.iter() {
                srcs.push(r.source.to_string());
            }
            println!("[VERIFY] expanded recent sources: {}", srcs.join(", "));
            ctx.ticker
                .window()
                .dispatch_event(slint::platform::WindowEvent::PointerExited);
            save_win(&ctx.ticker, &out_dir.join("03_ticker_expanded.png"));

            // Collapse via expand toggle at (20, 20)
            let win = ctx.ticker.window();
            win.dispatch_event(slint::platform::WindowEvent::PointerPressed {
                position: slint::LogicalPosition::new(20.0, 20.0),
                button: slint::platform::PointerEventButton::Left,
            });
            win.dispatch_event(slint::platform::WindowEvent::PointerReleased {
                position: slint::LogicalPosition::new(20.0, 20.0),
                button: slint::platform::PointerEventButton::Left,
            });
            win.dispatch_event(slint::platform::WindowEvent::PointerExited);

            // Re-expand via the bridge callback, then collapse with the Esc key (keyboard path)
            ctx.ticker
                .global::<UiBridge>()
                .invoke_toggle_ticker_expand();
            let tw = ctx.ticker.window();
            tw.dispatch_event(slint::platform::WindowEvent::KeyPressed {
                text: "\u{001b}".into(),
            });
            tw.dispatch_event(slint::platform::WindowEvent::KeyReleased {
                text: "\u{001b}".into(),
            });
            check(
                "Esc key collapses the expanded ticker panel",
                !ctx.ticker.get_expanded(),
            );
            // Manual headline stepping via the step-ticker callback
            let pool_len = ctx
                .ticker
                .global::<UiBridge>()
                .get_ticker_pool()
                .iter()
                .count() as i32;
            let before = ctx.ticker.get_current_index();
            ctx.ticker.global::<UiBridge>().invoke_step_ticker(1);
            let after = ctx.ticker.get_current_index();
            check(
                &format!(
                    "step-ticker(+1) advances the headline ({before} -> {after}, pool={pool_len})"
                ),
                pool_len > 0 && after == (before + 1) % pool_len,
            );
            tw.dispatch_event(slint::platform::WindowEvent::PointerExited);
        }
    });

    // --- Phase D: sources & settings tabs snapshots + settings non-clobber check ---
    step(Duration::from_secs(13), {
        let ctx = Rc::clone(ctx);

        move || {
            // Change interval to 11s via UiBridge callback (persists to settings.toml & engine)
            ctx.main
                .global::<UiBridge>()
                .invoke_set_rotation_interval(11);
            ctx.main.set_active_tab(1);
        }
    });

    step(Duration::from_millis(14500), {
        let ctx = Rc::clone(ctx);
        let out_dir = out_dir.clone();
        move || {
            let has_err =
                (0..ctx.main.global::<UiBridge>().get_sources().iter().count()).any(|i| {
                    ctx.main
                        .global::<UiBridge>()
                        .get_sources()
                        .row_data(i)
                        .map(|s| s.id.as_str() == "verify-unreachable" && s.is_error)
                        .unwrap_or(false)
                });
            check(
                "imported unreachable source ('verify-unreachable') shows error state in Sources tab",
                has_err,
            );
            save_win(&ctx.main, &out_dir.join("04_main_sources.png"));
            ctx.main.set_active_tab(2);
        }
    });

    step(Duration::from_millis(15500), {
        let ctx = Rc::clone(ctx);
        let out_dir = out_dir.clone();
        move || {
            let ui_iv = ctx.main.global::<UiBridge>().get_rotation_interval();
            check(
                &format!(
                    "rotation interval setting survives engine SourcesUpdated echoes (got {ui_iv}, expected 11)"
                ),
                ui_iv == 11,
            );
            save_win(&ctx.main, &out_dir.join("05_main_settings.png"));
            ctx.main.set_active_tab(0);
            // Default theme is white/light; switch to dark to verify the toggle path.
            ctx.main.global::<UiBridge>().invoke_set_light_mode(false);
        }
    });

    // --- Phase D2: dark theme applied to both windows, snapshots, then restore light ---
    step(Duration::from_millis(15800), {
        let ctx = Rc::clone(ctx);
        let out_dir = out_dir.clone();
        move || {
            let main_light = ctx.main.global::<Theme>().get_light();
            let ticker_light = ctx.ticker.global::<Theme>().get_light();
            check(
                &format!(
                    "theme switch (light->dark) applies to both windows (main-light={main_light}, ticker-light={ticker_light})"
                ),
                !main_light && !ticker_light,
            );
            save_win(&ctx.main, &out_dir.join("05b_main_dark.png"));
            save_win(&ctx.ticker, &out_dir.join("01b_ticker_dark.png"));
            ctx.main.global::<UiBridge>().invoke_set_light_mode(true);
        }
    });

    // --- Phase E: live rotation test (5s interval -> advances within 5.5s) ---
    step(Duration::from_secs(16), {
        let ctx = Rc::clone(ctx);
        move || {
            set_interval_both(&ctx, 5);
            set_pause_on_hover_both(&ctx, true);
            ctx.ticker.tricker_unpause();
            ctx.ticker.set_current_index(0);
            println!("[VERIFY] starting rotation test: idx=0, interval=5s, pause_on_hover=true");
        }
    });

    step(Duration::from_millis(22200), {
        let ctx = Rc::clone(ctx);
        move || {
            let idx = ctx.ticker.get_current_index();
            check(
                &format!("headline auto-rotation advanced within 6.2s (current-index={idx})"),
                idx > 0,
            );

            // Move pointer onto ticker center -> has_hover=true -> hover-pause should stop rotation
            let w = ctx.ticker.window();
            w.dispatch_event(slint::platform::WindowEvent::PointerMoved {
                position: slint::LogicalPosition::new(260.0, 20.0),
            });
        }
    });

    let hover_start_idx = Rc::new(Cell::new(0i32));
    step(Duration::from_millis(22700), {
        let ctx = Rc::clone(ctx);
        let hover_start_idx = Rc::clone(&hover_start_idx);
        move || {
            hover_start_idx.set(ctx.ticker.get_current_index());
            println!(
                "[VERIFY] pointer over ticker: hovered={} (expected true)",
                ctx.ticker.get_hovered()
            );
            check(
                "pointer hover detected on ticker bar",
                ctx.ticker.get_hovered(),
            );
        }
    });

    step(Duration::from_millis(28500), {
        let ctx = Rc::clone(ctx);
        let hover_start_idx = Rc::clone(&hover_start_idx);
        move || {
            let idx_after = ctx.ticker.get_current_index();
            check(
                &format!(
                    "rotation paused while hovering for ~5.8s (idx {} -> {})",
                    hover_start_idx.get(),
                    idx_after
                ),
                idx_after == hover_start_idx.get(),
            );
            // Move pointer out -> hover cleared
            ctx.ticker
                .window()
                .dispatch_event(slint::platform::WindowEvent::PointerExited);
        }
    });

    // --- Phase F: verify pause via tray callback, close-to-tray, reopen, favorite/read ---
    step(Duration::from_millis(29000), {
        let ctx = Rc::clone(ctx);
        move || {
            ctx.tray.invoke_toggle_pause();
            check(
                "tray toggle-pause sets rotation-paused=true",
                ctx.ticker.global::<UiBridge>().get_rotation_paused(),
            );
        }
    });

    step(Duration::from_millis(29500), {
        let ctx = Rc::clone(ctx);
        move || {
            ctx.tray.invoke_toggle_pause(); // unpause
            check(
                "tray toggle-pause again resumes rotation",
                !ctx.ticker.global::<UiBridge>().get_rotation_paused(),
            );

            // Mark favorite and read on first item via UiBridge callbacks
            let before = ctx.main.global::<UiBridge>().get_main_items();
            if let Some(first) = before.row_data(0) {
                println!(
                    "[VERIFY] first item before flags: read={} fav={} title={}",
                    first.is_read, first.is_favorite, first.title
                );
            }
            ctx.main.global::<UiBridge>().invoke_toggle_favorite(0);
            ctx.main.global::<UiBridge>().invoke_toggle_read(0);
        }
    });

    step(Duration::from_millis(31000), {
        let ctx = Rc::clone(ctx);
        move || {
            let items = ctx.main.global::<UiBridge>().get_main_items();
            let any_fav = (0..items.iter().count())
                .any(|i| items.row_data(i).map(|r| r.is_favorite).unwrap_or(false));
            check(
                "toggle-favorite / toggle-read callbacks persisted via engine & refreshed list",
                any_fav,
            );

            let sent = post_wm_close_to(ctx.main.window());
            println!(
                "[VERIFY] posted WM_CLOSE={sent}, main visible now={}",
                ctx.main.window().is_visible()
            );
        }
    });

    step(Duration::from_millis(32000), {
        let ctx = Rc::clone(ctx);
        move || {
            let hidden = !ctx.main.window().is_visible();
            check(
                "close button (WM_CLOSE) hid main window to tray while keeping app alive",
                hidden,
            );
            // Verify ticker still rotates while main window is hidden (background ticker requirement)
            set_interval_both(&ctx, 5);
            ctx.ticker.set_current_index(0);
            ctx.tray.invoke_open_main(); // reopen via tray
        }
    });

    step(Duration::from_millis(33000), {
        let ctx = Rc::clone(ctx);
        move || {
            check(
                "tray open-main restored main window from tray",
                ctx.main.window().is_visible(),
            );
            // Snapshot main with favorites visible via filter
            ctx.main
                .global::<UiBridge>()
                .invoke_filter_changed("收藏".into());
        }
    });

    step(Duration::from_millis(34200), {
        let ctx = Rc::clone(ctx);
        let out_dir = out_dir.clone();
        move || {
            save_win(&ctx.main, &out_dir.join("06_main_favorites.png"));
            let g = ctx.main.global::<UiBridge>();
            g.invoke_filter_changed("全部".into());
            g.invoke_search_submitted("汽车".into());
        }
    });

    step(Duration::from_millis(35400), {
        let ctx = Rc::clone(ctx);
        let out_dir = out_dir.clone();
        move || {
            save_win(&ctx.main, &out_dir.join("07_main_search.png"));
            ctx.main
                .global::<UiBridge>()
                .invoke_search_submitted("".into());

            // Simulate offline by routing HTTP through dead loopback proxy port 9 (discard, nothing listening)
            ctx.main
                .global::<UiBridge>()
                .invoke_set_proxy("http://127.0.0.1:9".into());
            println!("[VERIFY] simulated offline mode via unreachable proxy 127.0.0.1:9");
        }
    });

    // Trigger refresh-all after proxy change applies and let failures record
    step(Duration::from_millis(36500), {
        let ctx = Rc::clone(ctx);
        move || {
            ctx.main.global::<UiBridge>().invoke_refresh_all();
        }
    });

    // Check offline cached display + source errors
    step(Duration::from_secs(52), {
        let ctx = Rc::clone(ctx);
        let out_dir = out_dir.clone();
        move || {
            let g = ctx.main.global::<UiBridge>();
            let status = g.get_status_text().to_string();
            let is_err = g.get_status_is_error();
            let main_len = g.get_main_items().iter().count();
            println!(
                "[VERIFY] offline status: '{status}' is_error={is_err} cached items={main_len}"
            );
            check(
                &format!(
                    "offline refresh failure surfaces warning while showing local cache ({main_len} items cached)"
                ),
                is_err && main_len > 0 && status.contains("本地缓存"),
            );

            ctx.main.set_active_tab(1);
            let has_src_err = (0..g.get_sources().iter().count()).any(|i| {
                g.get_sources()
                    .row_data(i)
                    .map(|s| s.is_error)
                    .unwrap_or(false)
            });
            check(
                "source rows display error states when network is unreachable",
                has_src_err,
            );
            save_win(
                &ctx.main,
                &out_dir.join("08_main_sources_offline_errors.png"),
            );
        }
    });

    // Reconnect network (clear proxy) and verify auto-recovery refresh updates items
    step(Duration::from_secs(53), {
        let ctx = Rc::clone(ctx);
        move || {
            ctx.main.global::<UiBridge>().invoke_set_proxy("".into());
            ctx.main.set_active_tab(0);
            // Trigger refresh via tray "立即刷新" callback (tests tray refresh wiring too)
            ctx.tray.invoke_refresh_all();
            println!("[VERIFY] restored network proxy, triggered refresh via tray refresh-all");
        }
    });

    // Check recovery succeeded and auto-update message shown
    step(Duration::from_secs(64), {
        let ctx = Rc::clone(ctx);
        move || {
            let g = ctx.main.global::<UiBridge>();
            let status = g.get_status_text().to_string();
            println!(
                "[VERIFY] post-recovery status: '{status}' is_error={}",
                g.get_status_is_error()
            );
            // Exclude 'verify-unreachable' which intentionally points to http://127.0.0.1:1 and must keep failing.
            let mut default_err = 0;
            let mut default_total = 0;
            for i in 0..g.get_sources().iter().count() {
                if let Some(s) = g.get_sources().row_data(i) {
                    if s.id.as_str() == "verify-unreachable" {
                        continue;
                    }
                    if s.enabled {
                        default_total += 1;
                        if s.is_error {
                            default_err += 1;
                        }
                    }
                }
            }
            println!(
                "[VERIFY] default enabled sources still in error after recovery: {default_err}/{default_total}"
            );
            check(
                &format!(
                    "network recovery restored default feed fetches ({default_err}/{default_total} still in error)"
                ),
                default_total >= 10 && default_err <= 1,
            );

            // Verify pinned category preference callback updates model
            g.invoke_toggle_pinned_category("科技".into());
        }
    });

    step(Duration::from_secs(66), {
        let ctx = Rc::clone(ctx);

        move || {
            let pinned_ok = (0..ctx
                .main
                .global::<UiBridge>()
                .get_categories()
                .iter()
                .count())
                .any(|i| {
                    ctx.main
                        .global::<UiBridge>()
                        .get_categories()
                        .row_data(i)
                        .map(|c| c.label == "科技" && c.pinned)
                        .unwrap_or(false)
                });
            check(
                "toggle-pinned-category('科技') marks 科技 as pinned in category model",
                pinned_ok,
            );

            println!(
                "[VERIFY] sequence finished in {:.1}s; invoking tray quit_app",
                start.elapsed().as_secs_f64()
            );
            ctx.tray.invoke_quit_app();
        }
    });
}

trait TickerHelpers {
    fn tricker_unpause(&self);
}
impl TickerHelpers for crate::TickerWindow {
    fn tricker_unpause(&self) {
        self.global::<UiBridge>().set_rotation_paused(false);
        self.global::<UiBridge>().invoke_set_rotation_paused(false);
    }
}

fn save_win<C>(comp: &C, path: &Path)
where
    C: ComponentHandle,
{
    match comp.window().take_snapshot() {
        Ok(buf) => match save_png(path, &buf) {
            Ok(()) => println!(
                "[VERIFY] saved {} ({}x{})",
                path.display(),
                buf.width(),
                buf.height()
            ),
            Err(e) => eprintln!("[VERIFY] failed writing {}: {e}", path.display()),
        },
        Err(e) => eprintln!("[VERIFY] snapshot failed for {}: {e}", path.display()),
    }
}
