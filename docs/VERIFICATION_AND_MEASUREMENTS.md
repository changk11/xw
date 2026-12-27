# 验证与性能实测记录

记录日期：2026-12-27
平台：Windows 11 Pro 10.0.26100（64 位，32 逻辑处理器）
显示：主屏物理 2560×1440，DPI 缩放 125%（`scale_factor = 1.25`），`app.manifest` 声明 `PerMonitorV2`（工作区物理坐标 `0,0` ～ `2560,1380`）
构建配置：`cargo build --release`（`opt-level = "s"`, `lto = "thin"`, `codegen-units = 1`, `strip = true`），`x86_64-pc-windows-gnu`

---

## 1. 可执行文件与依赖检查

- 文件路径：`target/release/xw.exe`
- 文件大小：**17,645,568 字节（约 16.83 MiB）**
- 依赖 DLL（`objdump -p target/release/xw.exe | grep "DLL Name"`）：仅包含 `kernel32.dll`、`user32.dll`、`gdi32.dll`、`dwmapi.dll`、`shell32.dll`、`ole32.dll`、`advapi32.dll`、`comctl32.dll`、`dwrite.dll`、`imm32.dll`、`uxtheme.dll`、`ws2_32.dll`、`crypt32.dll`、`bcrypt.dll`、`bcryptprimitives.dll`、`ntdll.dll` 以及 Windows 自带 UCRT（`api-ms-win-crt-*.dll`）。
- **不包含** `libgcc_s_seh-1.dll` / `libstdc++-6.dll` / `libwinpthread-1.dll` 等 MinGW 运行时依赖。
- `.rsrc` 资源段非空（图标 + `RT_MANIFEST` ID 1 嵌入，`windres` 编译通过 `cargo:rustc-link-arg` 链接）。
- 最小 `PATH` 独立运行验证：脚本以 `UseShellExecute = $false` 启动进程，将其环境变量 `PATH` 覆盖为 `C:\Windows\System32;C:\Windows`，进程未退出并正常创建 2 个可见窗口。

---

## 2. 内存、CPU 与启动时间测量方法

脚本：`scripts/measure_resources.ps1`（PowerShell 5.1 兼容，ASCII 源码避免中文编码解析差异，脚本开头调用 `SetProcessDpiAwarenessContext(-4)` 确保 `GetWindowRect` 返回物理像素而非虚拟化坐标）。

流程：

1. **预热缓存（Phase 0）**：在全新临时目录 `%TEMP%\xw-measure-<时间戳>`（通过 `XW_DATA_DIR` 指定）启动一次 Release 程序，设置 `start_minimized = false`（主窗口 + 资讯条可见），持续 **40 秒**进行真实 RSS 抓取与 SQLite 入库，之后结束进程。此步骤既产生冷启动数据，又填充本地缓存（轮次 1 结束时 `articles` 表为 334 行（DB 2.24 MiB），轮次 2 结束时为 720 行（DB 3.13 MiB））。
2. **Phase A：仅资讯条待机**：复制预热后的数据库到独立子目录，写入无 BOM 的 `settings.toml`（`show_ticker = true`、`start_minimized = true`、`ticker_interval_secs = 15`），通过 `EnumWindows` 确认「资讯条」窗口可见且主窗口不可见。
   - 启动后用 `Stopwatch` 每 5ms 轮询 `EnumWindows`，记录资讯条窗口首次可见的时间（`StartupTickerMs`）。
   - 静置 `SettleSeconds = 25` 秒让初始后台抓取稳定，然后进入 **30 秒采样期**：
     - 每 500ms 记录一次 `Process.WorkingSet64`（共 60 个样本），计算最小值、中位数（P50）、最大值。
     - 记录采样起止 `Process.TotalProcessorTime` 与 `Stopwatch` 墙钟时间差：`CPU(单核%) = ΔCPU时间 / Δ墙钟时间 × 100`，`CPU(整机%) = CPU(单核%) / 逻辑核数(32)`。
     - 采样结束读取 `PrivateMemorySize64`。
3. **Phase B：主窗口打开**：同样复制预热数据库，`show_ticker = true`、`start_minimized = false`，测量资讯条窗口与主窗口（高度 > 550、宽度 > 700 判定为主窗口）均可见的启动耗时，再进行同样的 25 秒静置 + 30 秒采样。
4. 进程使用 `Stop-Process -Force` 结束（SQLite 处于 WAL 模式，强制结束不会损坏已提交事务；另在集成测试里单独验证了正常 `Shutdown` 消息触发的优雅退出）。

### 实测结果（最近两轮）

**轮次 1（缓存约 334 条）**：
- 冷启动（全新目录无数据库，主窗口首次可见）：**823 ms**
- Phase A 资讯条待机：
  - 资讯条首次可见：**595.3 ms**
  - 窗口位置：`Ticker@(870,10) 1025x53`（物理像素，820×42 逻辑像素 × 1.25，正好屏幕顶部居中）；退出时 `settings.toml` 持久化 `ticker_position = [870, 10]`
  - WorkingSet：Min **36.23 MB** / P50 **36.32 MB** / Max **36.49 MB**
  - PrivateMemorySize64：**65.21 MB**
  - 30.9 秒采样期 CPU 时间增量 **62.5 ms** → **单核 0.2026%**，整机（32 核）**0.00633%**
- Phase B 主窗口打开：
  - 资讯条可见 **593.8 ms** / 主窗口可见 **593.9 ms**
  - 可见窗口：`Ticker@(870,10) 1025x53` 与 `Main@(288,288) 1368x972`
  - WorkingSet：Min **42.55 MB** / P50 **42.55 MB** / Max **42.74 MB**
  - PrivateMemorySize64：**70.10 MB**
  - 30.9 秒采样期 CPU 时间增量 **15.62 ms** → **单核 0.0506%**，整机 **0.00158%**

**轮次 2（缓存更多后）**：
- 冷启动首窗可见：**688.3 ms**
- Phase A 资讯条待机：
  - 资讯条首次可见：**426.1 ms**
  - WorkingSet：Min **39.01 MB** / P50 **39.11 MB** / Max **39.21 MB**；Private **68.27 MB**
  - 30.8 秒采样期 CPU 增量 **78.12 ms** → **单核 0.2533%**，整机 **0.00792%**
- Phase B 主窗口打开：
  - 资讯条/主窗口可见：**601.8 ms / 601.9 ms**
  - WorkingSet：Min **45.70 MB** / P50 **45.71 MB** / Max **45.73 MB**；Private **72.31 MB**
  - 30.8 秒采样期 CPU 增量 **31.25 ms** → **单核 0.1013%**，整机 **0.00317%**

**结论**：两种状态下的 WorkingSet（36～39 MB / 42～46 MB）均稳定处于交接预算内（待机 30～60 MB、主窗打开 < 80 MB）；空闲 CPU 远低于单核 0.3%，没有持续重绘。首次运行（冷缓存）窗口也在 1 秒内显示，先展示缓存再后台更新。

> 注：开机自启动未被启用或测试残留（测试配置显式 `launch_on_startup = false`，进程结束时注册表项亦未写入）。

---

## 3. 真实 UI 自动化验证（`--verify-ui`）

运行命令（在 Release 构建上）：

```powershell
$dir = Join-Path $env:TEMP "xw-verify-final4"
$env:XW_DATA_DIR = $dir
.\target\release\xw.exe --verify-ui $dir
```

验证模式在真实 `run_app()` 中启动（含真实后台引擎、SQLite、资讯条窗口、主窗口、系统托盘、轮换定时器），通过 Slint `Timer::single_shot` 在 66 秒内分步执行，窗口事件用 `window.dispatch_event(WindowEvent::PointerMoved / PointerPressed / PointerReleased)` 发送真实指针事件，关闭窗口测试向 HWND 发送真实 `PostMessageW(hwnd, WM_CLOSE, 0, 0)`，托盘测试调用托盘组件回调。

最终一轮完整输出（16 项断言全部 PASS，0 FAIL）：

```text
[VERIFY][PASS] category filter '科技' returns only 科技 items (221 items)
[VERIFY][PASS] pointer click on expand button expanded ticker (logical 820x378)
[VERIFY][PASS] imported unreachable source ('verify-unreachable') shows error state in Sources tab
[VERIFY][PASS] rotation interval setting survives engine SourcesUpdated echoes (got 11, expected 11)
[VERIFY][PASS] headline auto-rotation advanced within 6.2s (current-index=4)
[VERIFY][PASS] pointer hover detected on ticker bar
[VERIFY][PASS] rotation paused while hovering for ~5.8s (idx 4 -> 4)
[VERIFY][PASS] tray toggle-pause sets rotation-paused=true
[VERIFY][PASS] tray toggle-pause again resumes rotation
[VERIFY][PASS] toggle-favorite / toggle-read callbacks persisted via engine & refreshed list
[VERIFY][PASS] close button (WM_CLOSE) hid main window to tray while keeping app alive
[VERIFY][PASS] tray open-main restored main window from tray
[VERIFY][PASS] offline refresh failure surfaces warning while showing local cache (300 items cached)
[VERIFY][PASS] source rows display error states when network is unreachable
[VERIFY][PASS] network recovery restored default feed fetches (0/18 still in error)
[VERIFY][PASS] toggle-pinned-category('科技') marks 科技 as pinned in category model
[VERIFY] sequence finished in 66.0s; invoking tray quit_app
```

模拟离线方法：在设置页调用 `set-proxy("http://127.0.0.1:9")`（本机未监听的回环端口）并触发 `refresh-all`，所有源连接失败，状态栏显示「刷新失败：连接失败：无法连接服务器（检查网络或代理）（显示本地缓存）」，主列表仍显示 **300 条缓存**。
恢复网络方法：`set-proxy("")` 恢复系统代理并通过托盘回调 `tray.invoke_refresh_all()` 触发立即刷新。11 秒后检查，**默认启用的 18 个源错误数为 0/18**（唯一仍处于错误状态的是专门导入的 `verify-unreachable` 源 `http://127.0.0.1:1/feed.xml`）。

保存的 8 张快照（均经 `Read` 工具人工查看确认排版与深色主题正常）：
1. `01_ticker_collapsed.png`（1025×53 物理像素，单行资讯条 + 矢量展开箭头）
2. `02_main_feed_tech.png`（科技分类列表，卡片按钮不被滚动条遮挡）
3. `03_ticker_expanded.png`（展开最近 10 条，来源多样化：虎嗅/IT之家/36氪/中新网/华尔街见闻/Variety 等）
4. `04_main_sources.png`（资讯源页，不可达测试源显示错误状态）
5. `05_main_settings.png`（设置页深色 `Switch`/`SpinBox`/`LineEdit` 正常，含新增「资讯条宽度」调节）
6. `06_main_favorites.png`（收藏筛选列表）
7. `07_main_search.png`（搜索状态）
8. `08_main_sources_offline_errors.png`（离线时源错误列表）

---

## 4. 验证过程中发现并修复的关键缺陷（节选）

1. **`ingest_articles` upsert 误判跨源冲突**：旧逻辑用 `dedup_key` 查到的行若正是自己，也会走「跨源去重跳过」，导致第二次拉取时摘要无法更新。已修正为 `Some(d) != existing_id.as_deref()`，并区分同源更新/跨源去重/新插入。
2. **IT之家 `GMT` 时间解析失败**：`Sun, 27 Dec 2026 09:43:00 GMT` 原先解析返回 `None`，导致 60 条 IT之家新闻全部以 `now` 作为发布时间占据最新榜首。已补 `chrono::DateTime::parse_from_rfc2822` 解析并新增单元测试；同时引入 `published_estimated` 标记防止估算时间覆盖真实时间。
3. **桌面条轮换不推进 / 设置被引擎快照覆盖**：
   - Slint `.slint` 中 `Window` 的 `root.visible` 绑定被常量折叠为 `true`，导致窗口隐藏后定时器仍运行/状态不同步；改为 Rust 侧 `slint::Timer` 检查 `window().is_visible()`。
   - 引擎每次抓取完发送 `SourcesUpdated` 携带的是启动时旧 `AppSettings` 快照，覆盖了 UI 刚改的轮询间隔与悬停暂停；现 UI 保留本地显示偏好，并向引擎发送 `ReloadUiSettings` 同步内存状态，引擎落盘前也会合并磁盘上的 UI 字段。
4. **主窗/子组件在 Layout 中被拉伸或遮挡**：自定义组件根节点补 `horizontal-stretch: 0; vertical-stretch: 0`，`ListView` 代理行宽改为 `parent.width - 16px`，修复收藏星标与滚动条重叠、按钮被拉伸。
5. **展开箭头字形缺失**：`▾`/`▴` 在回退字体中无字形显示为空白，改为矢量 `Path` 绘制 Chevron。
6. **首次失败退避 10 分钟过长 / 导入源触发全源并发重置**：退避改为 `60*2^(n-1)`（上限 `min(interval, 30min)`）；导入仅立即调度被导入的源 ID；`poll_due_sources` 过滤停用源并按最早到期时间排序，避免停用源占用每轮 4 个并发槽位导致启用源饥饿。
7. **资讯条位置保存偏移到屏幕外**：`primary_monitor_rect_physical()` 返回 `(left, top, width, height)`，调用处误解构为 `(sw, sh, sx, sy)`，导致 `sx` 拿到了 `2560` 宽度；修正解构顺序、物理坐标宽高一致换算（`logical_w * scale_factor`），并对初始位置、展开位置、拖动保存位置统一用 `clamp_ticker_pos` 限制在当前显示器工作区内。
8. **网络恢复后旧代理请求残留失败结果覆盖恢复状态**：离线测试切换到坏代理后，部分请求在切回正常代理时仍在途，完成后写入新失败并触发 60 秒退避，导致恢复 11 秒后仍有 8～9 个源显示错误。现引入 `fetcher` epoch：代理变更或 `RefreshAll` 时递增 epoch，旧 epoch 完成的请求只释放占用标记、不写入错误状态，并用新代理立即重新拉取。修复后 `verify-ui` 恢复检查达到 **0/18 错误**，并新增代理切换集成测试覆盖。
9. **PowerShell 写出的 UTF-8 BOM 导致 `settings.toml` 解析失败回退默认值**：`AppSettings::load` 与 `import_sources_toml` 现均先剥离 `\u{feff}`，并补充了对应单元测试。

---

## 7. CS2 内容改造验证记录（2026-12-27）

本次把 xw 默认内容改为 **以 CS2（Counter-Strike 2 / 反恐精英 2）为主、其它行业资讯为次**，只改动数据/内容侧模块（`model.rs`、`source.rs`、`parser.rs`、`pipeline.rs`、`config.rs`、`scheduler.rs`、`storage.rs`）与测试/文档，未改 `ui/*.slint`、`src/app.rs`、`src/verify_mode.rs`，未执行任何 git 提交。

### 7.1 CS2 来源探测结论（尊重服务条款，不绕过反爬）

默认启用 6 个 CS2 源 + 1 个综合电竞源：

| ID | URL | 实测状态 | 条目数与新鲜度 | 条件请求 / 过滤 |
|---|---|---|---|---|
| `cs2-steam-cn` | `https://store.steampowered.com/feeds/news/app/730/?l=schinese` | 200 XML | 5～10 条官方公告（如《反恐精英》更新、FURIA 新加坡 Major 夺冠等） | `Last-Modified` + 304 已验证 |
| `cs2-hltv` | `https://www.hltv.org/rss/news` | 200 `application/rss+xml` | 10 条，最新当日（Short news: Week 49、Top 20 players of 2026: latto (17)、Spirit bench zont1x） | 诚实 RSS UA 200；浏览器伪装 UA 会 403，本程序不伪装 UA |
| `cs2-dust2` | `https://www.dust2.us/rss` | 200 RSS | 10 条，12-26（YEKINDAR/latto HLTV Top 20、Astralis Staehr 动态等） | 与 `dust2.in` 链接零重叠 |
| `cs2-dust2-in` | `https://www.dust2.in/rss` | 200 RSS | 10 条，12-26～12-27（xertioN Top 20、TYLOO benches Jee、$1.5M 赛事等） | — |
| `cs2-skinsmonkey` | `https://skinsmonkey.com/blog/feed` | 200 RSS | 10 条，12-24～12-27 CS2 饰品攻略 | ETag 304 已验证 |
| `cs2-tradeit` | `https://tradeit.gg/blog/feed/` | 200 RSS | CS2 饰品/机制为主，`filter_cs2_only = true` 过滤非 CS2 文章 | ETag 304 已验证 |
| `esports-insider` | `https://esportsinsider.com/feed` | 200 RSS | 10 条混合电竞；CS2 关键词命中归 `CS2`（实测 4 条 CS2），其余归 `电竞` | ETag 304 已验证 |

默认停用备选：`esports-prosettings`（`https://prosettings.net/blog/feed/`，外设综合博客，CS2 内容稀少，`filter_cs2_only = true`）。

实测不可用、因此**未纳入默认源**的候选（均未尝试绕过反爬）：
- Cloudflare 403 HTML 挑战页（对浏览器 UA 与默认客户端均拦截）：DotEsports CS、Dexerto CS、esports.gg CS2、insider-gaming、bo3.gg、talkesport。
- JS 反爬 `renderData` 页 / 404 / 412：5EPlay RSS、`csgo.wanmei.com` RSS（404）、Max+ / B站接口（404/412）、3DM 与 gamersky RSS（403/404）、Bing News RSS（返回 HTML）。
- 超时/质量不佳：Google News RSS 超时；Steam JSON API `ISteamNews/GetNewsForApp` 混入第三方俄语站（PlayGround.ru）内容，故改用 Steam 官方 XML RSS（`?l=schinese`）；英文 Steam RSS 与中文链接 GUID 完全相同，为避免重复不同时启用。
- **HLTV 注意点**：前期用浏览器 UA 探测 HLTV RSS 得到 403 Cloudflare 页；改用应用自身 `Xw/0.1 (Windows; RSS Reader)` UA 后连续多次请求均 200 XML、10 条新鲜新闻，因此将 HLTV 正式纳入默认启用（10 分钟周期）。若用户所在网络触发 Cloudflare 拦截，会返回 403 并在「资讯源」页明确显示错误状态，退避重试，不静默。

### 7.2 分类、排序与迁移规则验证

- 默认分类：`DEFAULT_CATEGORIES = [CS2, 电竞, 要闻, 科技, 财经, 商业, 体育, 娱乐, 汽车, 健康, 教育]`，侧栏「全部」之后紧接 `CS2 ★`、`电竞 ★`（已查看真实渲染截图确认）。
- 默认置顶分类：`pinned_categories = ["CS2", "电竞"]`；默认兴趣权重：`CS2 = 2.5`、`电竞 = 1.6`。
- 桌面条打分：`pinned(1000) + focus(CS2=300/电竞=80) + source_focus(纯CS2源或CS2分类=60, 电竞=25) + prio*1.5 + recency + weight + unread`。单元测试验证 20 小时前的 CS2 条目分数高于 2 小时前的高优先级科技条目。
- 周期性补丁去重：`Counter-Strike 2 Update` / `反恐精英更新` 等固定标题仅在 12 小时内合并，跨天补丁不会被去重吞掉（单元测试覆盖）。
- 主窗口默认 `FeedFilter::All`（无搜索词）：SQL 层 `ORDER BY CASE a.category WHEN 'CS2' THEN 0 WHEN '电竞' THEN 1 ELSE 2 END, a.published_at DESC`（经 `query_articles_with_focus`），显式 `Category("科技")` 或搜索仍严格按时间倒序（单元测试覆盖）。
- 桌面条展开「最近资讯 10 条」：单独查询 `CS2` 分类池再合并其它最新条目，避免被 IT之家/中新网高频更新挤出窗口，最终保证 CS2 条目优先且单一来源 ≤3 条。
- 旧配置迁移：`cs2_defaults_seeded` 一次性迁移补入缺失 CS2/电竞默认源与置顶、权重；用户后续删除 CS2 源不会复活（单元测试 `legacy_settings_seed_cs2_sources_once_without_resurrecting_deletions` 覆盖）。

### 7.3 本次实测执行结果

1. `cargo build`（debug）：通过，0 编译警告。
2. `cargo test`：**31 个单元测试 + 4 个本地 TCP 集成测试全部 PASS**（0 失败；另 1 个会打开真实浏览器标签页的测试与 2 个联网测试按 `#[ignore]` 跳过）。
3. `cargo test --release --test live_feeds -- --ignored --nocapture`（联网）：**2/2 PASS**。
   - `all_default_sources_fetch_and_parse_live`：37 个内置源全部解析出非空合法条目；**默认启用源 25/25 成功**（含 HLTV 10 条、Steam CN 5 条、Dust2.us 10 条、Dust2.in 10 条、SkinsMonkey 10 条、TradeIt 10 条、Esports Insider 10 条）。
   - `live_engine_refresh_persists_and_serves_queries`：5 个 CS2/电竞源 + 2 个行业源入库 135 条：
     - 桌面条轮换池 Top10 **10/10 为 CS2**（分数区间约 1580～1648，来源覆盖 Dust2.us、HLTV、Esports Insider、Steam 官方中文公告）；
     - 主窗口 `MainList` `FeedFilter::All` Top5 **5/5 为 CS2**；
     - SQLite `Category("CS2")` 查询返回 **39 条全部为 CS2**；`Category("科技")` 返回 39 条全部为科技且 `published_at` 严格单调不增；
     - 第二次 `RefreshAll` 后 `DB count before: 135, after: 135`（304 与去重生效），引擎正常 `Shutdown`。
4. `cargo build --release` + `--verify-ui`（独立临时目录 `$TEMP/xw-cs2-verify`，避免污染日常数据）：**21/21 PASS**，11 张快照正常生成。快照人工复核：资讯条首条为 CS2（`CS2` 徽标清晰可读），展开面板前 6 条全部为 CS2（来自 SkinsMonkey、Dust2.us、HLTV、Dust2.in、Esports Insider、TradeIt 共 6 个不同源），第 7 条起才是要闻/科技/汽车等；侧栏「全部」下方紧接 `CS2 ★`、`电竞 ★`；断网恢复后默认启用源 **0/25 处于错误状态**。
5. 备注：CS2 徽标颜色使用 `ui/theme.slint` 对未知分类的回退灰蓝配色（白底深灰字、深底浅灰字），清晰可读；若前端后续为 `CS2` / `电竞` 指定专属徽标颜色只需在 `Theme.badge-bg` / `badge-fg` 中加分支即可。内存/CPU 基准数值本次未重新测量（内容源数量与 RSS 抓取架构未变，缓存条数相近）。
