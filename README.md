# xw（Rust + Slint）

轻量级 Windows 桌面资讯应用 xw：桌面单行重点资讯条（自动轮换、悬停暂停、点击展开最近 10 条）+ 分类主窗口 + 系统托盘后台刷新。全部使用 Rust 编写，UI 使用 **Slint** 原生软件渲染（不使用 Electron，也不内嵌 WebView）。

> 状态：已完成可运行原型与 MVP 功能，并在 Windows 11（2560×1440 @125% DPI）上完成离线测试、真实 RSS 联网测试、真实 UI 自动化验证与内存/CPU/启动实测。实测数据与未验证项见下文及 [`docs/VERIFICATION_AND_MEASUREMENTS.md`](docs/VERIFICATION_AND_MEASUREMENTS.md)。

---

## 1. 启动与运行

### 直接运行已构建的 Release 可执行文件

```powershell
.\target\release\xw.exe
```

- 单文件即可运行（Release 已开启 LTO + strip，内嵌图标与 DPI 清单 `PerMonitorV2`）。
- 已验证**仅依赖 Windows 系统 DLL**（Kernel32/User32/DWM/GDI/SQLite 内嵌编译/系统 C 运行时 UCRT 等），不依赖 MinGW `libgcc`/`libstdc++` DLL；脚本已在 `PATH` 只含 `C:\Windows\System32;C:\Windows` 的环境实测启动成功。
- Release 为 GUI 子系统（不弹黑色控制台窗口）。调试日志写入数据目录下的 `app.log`（`RUST_LOG` 环境变量可调整日志级别）。

### 数据文件位置

默认数据目录（由 `directories` 解析）：

```text
%LOCALAPPDATA%\Xw\Xw\data\
├── news.db                  # SQLite 数据库（WAL 模式，含 FTS5 全文索引）
├── settings.toml            # 设置与订阅源列表（UTF-8，兼容带/不带 BOM）
├── app.log                  # 运行日志
└── sources-export.toml      # 在主窗口点击“导出”时生成
```

如需使用自定义数据目录（例如便携模式或多实例测试），设置环境变量后再启动：

```powershell
$env:XW_DATA_DIR = "D:\MyNewsData"
.\target\release\xw.exe
```

首次运行会自动创建数据库、写入默认的 **37 个订阅源**（默认启用 **25 个**，其中 CS2 源 6 个 + 综合电竞源 1 个），先展示本地缓存再后台抓取更新。默认**不会**开启开机自启动。

> 旧版升级：已存在的 `settings.toml` 首次加载时会执行一次性无损迁移（`cs2_defaults_seeded` 标记）——自动补入缺失的默认 CS2/电竞源、将 `CS2` 与 `电竞` 加入置顶分类并赋予默认兴趣权重。用户之后手动删除某源或取消置顶不会再被覆盖。

---

## 2. 源码构建

### 本机工具链（Windows 11，无管理员权限 / GNU 工具链）

本工作区已配置并验证的环境：

- Rust `stable-x86_64-pc-windows-gnu`（rustup，仓库内 `rust-toolchain.toml` 指定）
- MinGW-w64 UCRT64 GCC（提供 `gcc`、`ld`、`ar`、`windres`），位于 `C:\Users\changk\tools\mingw-root\ucrt64\bin`
- Cargo 镜像：`C:\Users\changk\.cargo\config.toml` 配置为 `rsproxy.cn`

每次新开 Git Bash 构建前设置环境变量（Shell 状态跨命令不保留）：

```bash
cd "C:/Users/changk/orca/projects/Home"
export PATH="/c/Users/changk/.cargo/bin:/c/Users/changk/tools/mingw-root/ucrt64/bin:$PATH"
export RUSTUP_HOME="C:\\Users\\changk\\.rustup"
export CARGO_HOME="C:\\Users\\changk\\.cargo"

cargo build --release      # 生成 target/release/xw.exe
cargo run --release        # 构建并运行
```

`build.rs` 会自动完成两件事：
1. 通过 `slint-build` 编译 `ui/main.slint`。
2. 在 Windows 上用 `windres` 将 `assets/app.ico` 与 `assets/app.manifest`（声明 `PerMonitorV2` DPI 感知、`asInvoker` 无需管理员）嵌入可执行文件。

> 在标准 MSVC 环境（已安装 Visual Studio C++ 生成工具与 Windows SDK）下，改用 MSVC target 也可构建；代码中涉及 Win32 的部分通过 `raw-window-handle` + `user32`/`dwmapi` 直接调用，无额外 C++ 依赖。SQLite 使用 `rusqlite` 的 `bundled` 特性静态编译，不需要单独安装 SQLite。

### 制作安装包（可选，Inno Setup）

安装包脚本位于 `installer/xw.iss`，需要先执行 `cargo build --release`，并安装 Inno Setup 7（提供 `ISCC.exe`）：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\build_installer.ps1
# 如 ISCC.exe 不在默认路径，可指定：-Iscc "D:\InnoSetup\ISCC.exe"
```

产物为 `dist/xw-v0.1.0-windows-x64-setup.exe`：按用户安装（无需管理员权限），默认目录 `%LOCALAPPDATA%\Programs\xw`，创建开始菜单快捷方式，可选桌面快捷方式，卸载时询问是否删除个人数据。开机自启动仍由应用「设置」页的开关管理（写入 `HKCU\...\Run\Xw`），安装器不写入启动项。

---

## 3. 已实现功能（对应交接说明）

### 桌面重点资讯条（`ui/ticker.slint`）
- 无边框、半透明圆角、默认置顶窄条：显示分类标签、标题、来源、相对时间。
- 自动轮换：默认 15 秒（设置可调 5～300 秒，建议 10～20 秒），由 Rust `slint::Timer` 驱动（可正确感知窗口隐藏状态）。
- **悬停暂停**（可在设置开关）、**托盘暂停轮换**、展开面板时暂停轮换。
- 点击左侧箭头或标题栏控件**展开最近 10 条**（**CS2 优先**：先保证 CS2 条目并限制单一来源最多 3 条，剩余名额再按来源多样化补齐其它资讯；组内按发布时间倒序）。
- **点击标题/最近资讯调用系统默认浏览器打开原文**（仅允许 `http/https`），打开成功后自动标记已读。
- 展开面板可点击「打开主窗口」「立即刷新」；支持「主窗」快捷按钮与关闭资讯条按钮。
- **拖动位置记忆**（5 秒周期保存 + 退出保存）、自动限制在显示器工作区内（不会越界到屏幕外）、设置中可调**宽度**（420～1920 逻辑像素）、**透明度**（40%～100%）、**置顶**、**显示/隐藏**。

### 主窗口（`ui/main_window.slint`）
- 默认分类：**CS2、电竞**（新增并默认 ★ 置顶，排在「全部」之后的最前两位），其后为 **要闻、科技、财经、商业、体育、娱乐、汽车、健康、教育** 共 11 个默认分类，外加「全部」。
- **主窗口默认列表（「全部资讯」/「全部」分类、无搜索词时）优先展示 CS2**，其次「电竞」，其余分类按发布时间倒序；点选具体分类（如「科技」「CS2」）、搜索或收藏/稍后读筛选时仍严格按该分类/条件 + 发布时间倒序返回。
- 列表展示分类标签、标题、摘要（HTML 清洗并截断 280 字符，不加载图片）、来源、相对时间、已读/未读状态。
- 支持：
  - 分类浏览、搜索（标题/摘要/来源，≥3 字符使用 SQLite FTS5 `MATCH`，1～2 个中文字使用 `LIKE` 兜底）。
  - 快速筛选：**全部资讯、未读、收藏、稍后阅读**。
  - 单条操作：**标读/已读切换、收藏切换、稍后读切换、原文打开**；工具栏「全部标为已读」。
  - 资讯源管理：启停开关（立即生效并持久化）、单源立即刷新、删除源、添加自定义 RSS/Atom URL（后台异步验证是否为真实 XML Feed，拒绝 HTML 网页/假源）、源错误状态与上次成功时间展示（出错源排在最前）、一键全部刷新。
  - **配置导入导出**：导出 `[[sources]]` TOML 到数据目录 `sources-export.toml`；输入路径导入 TOML（自动去重、按 URL 校验 http/https、仅立即调度导入的源）。
- 侧栏 ☆ 或设置中的分类置顶可切换桌面条「置顶分类」；置顶主要作用于桌面条打分，主窗口默认「全部」视图固定优先 CS2 → 电竞 → 其它时间序。
- 列表使用 `ListView` 虚拟化渲染。

### 托盘与后台（`src/app.rs`、`src/scheduler.rs`）
- **关闭主窗口隐藏到系统托盘**，应用继续运行；通过托盘图标点击或菜单「显示主窗口」恢复；关闭资讯条同理只隐藏窗口。
- 托盘菜单：**打开主窗口、显示/隐藏资讯条、暂停/继续轮换、立即刷新、退出**；显示当前启用源数量。
- 托盘「退出」或关闭事件循环时：保存配置与窗口位置、向后台引擎发送 `Shutdown`、清理托盘图标并退出事件循环；引擎线程处理完退出后落盘并结束（集成测试已验证线程退出与 SQLite 重开数据完整）。

### 更新策略与存储
- 启动先查 SQLite 展示缓存，再后台错峰刷新（首次按 400ms 间隔错开）。
- 各源独立刷新周期（默认 5/10/15 分钟），`ETag` / `If-None-Match`、`Last-Modified` / `If-Modified-Since`，支持 **HTTP 304 增量跳过**。
- 连接复用（每个引擎共享 `reqwest::Client` 连接池）、请求超时（默认 15 秒）、指数退避重试（429/5xx/超时/连接失败，带抖动）。
- 失败退避：`60 * 2^(n-1)` 秒，上限 `min(刷新周期, 30 分钟)`；非重试型错误（HTML 反爬页、404、解析失败）按正常刷新周期重试。
- **断网处理**：≥3 个启用源出现连接失败/超时时进入网络异常保护（暂停主动轮询 60 秒），界面展示本地缓存并提示「网络连接异常，当前展示本地缓存；恢复后自动更新」，60 秒后自动探测恢复；代理变更或用户点击「立即刷新」会立即打断退避并重新拉取，且通过 epoch 机制**丢弃旧代理发出的在途请求结果**，避免旧失败污染恢复状态（有专门集成测试覆盖）。
- 代理解析：默认 `system-proxy`（读取系统代理）；也可在设置中填写自定义 HTTP/SOCKS5 代理地址，保存后立即重建 Fetcher 生效。
- 编码兼容：支持 XML 声明编码、`Content-Type` charset、UTF-8/UTF-16 BOM、GBK/GB18030（`encoding_rs`）。时间解析兼容 RFC 2822（含 `GMT`）、RFC 3339/ISO 8601、常见中文时间格式与 Unix 时间戳；源缺失时间戳或时间异常时填充当前时间并打 `published_estimated` 标记，后续拿到真实时间再修正，且估算时间不会覆盖已有真实时间。
- 去重与保留：优先 `(source_id, guid)` 更新（保留用户已读/收藏/稍后读状态），跨源 `dedup_key`（规范化 URL 去跟踪参数，或标题哈希）去重；默认保留 14 天（设置可调 1～90 天），每小时清理过期数据，**收藏与稍后读永不自动删除**。
- 数据上限：单源响应体大小限制（默认 5 MB，下载前检查 `Content-Length`），拒绝 `text/html` 假 Feed 与 HTML 反爬挑战页，标题截断 300 字符、摘要截断 280 字符，不执行订阅源中的任何脚本。

### 重点排序（可解释规则，无本地 AI 模型；CS2 优先）
`src/pipeline.rs` 的 `compute_ticker_score`（第 7 个参数 `is_cs2_source` 表示来源是否为纯 CS2 源）：
```
分数 = 置顶加分(置顶分类 1000，默认 CS2、电竞均置顶)
     + 分类聚焦加分(CS2: 300，电竞: 80，其它: 0)
     + 来源聚焦加分(纯 CS2 源或 CS2 分类: 60；电竞分类: 25)
     + 来源优先级(clamp 0..100) * 1.5
     + 新鲜度(max(0, 120 - 小时龄 * 3))
     + (兴趣分类权重 - 1) * 40   （默认权重：CS2=2.5 → +60，电竞=1.6 → +24，其它默认 1.0 → 0）
     + 未读加分(10)
```
在「置顶分类 > 来源优先级 > 发布时间 > 兴趣权重」的既有框架上，CS2 分类与 CS2 来源获得额外聚焦加分，即使一条科技/财经新闻比 CS2 新闻更新，桌面条仍优先展示 CS2。

其它相关规则：
- **桌面条轮换池**：按上述分数降序取前 60 条，并对高度相似标题去重。官方周期性补丁标题（`Counter-Strike 2 Update`、`反恐精英更新` 等）仅在 **12 小时内**视为同一次公告去重，相隔数天的独立补丁不会被折叠。
- **分类与来源关键词规则**：纯 CS2 源（`category == "CS2"` 或非过滤型 `is_cs2` 源）条目直接归入 `CS2`；`filter_cs2_only = true` 的源（如 TradeIt、ProSettings）只保留标题/摘要命中 CS2 关键词的条目；混合源（如 Esports Insider）中 CS2 关键词命中归 `CS2`，其它电竞关键词归 `电竞`。英文短关键词（`cs2`、`csgo`、`lol`、`vct` 等）按单词边界匹配，避免子串误伤（如 `cs200`、英文单词内的 `lol`）。
- **主窗口默认列表**：`FeedFilter::All` 且无搜索词时按 `CS2` → `电竞` → 其它分类、组内 `published_at DESC` 排序；显式分类筛选保持纯时间倒序。

---

## 4. 默认内置资讯源（共 37 个，默认启用 25 个；CS2 源置顶在前）

全部 37 个源在 2026-12-27 经联网测试**全部真实可达并返回合法 RSS/Atom XML**（见 `tests/live_feeds.rs`，实测 `Enabled sources OK: 25/25`，37/37 含默认停用备选源全部成功）。CS2 与电竞源放在订阅源列表最前、优先错峰抓取；其余行业源作为次要内容保留，可在设置中增删、启停或导入自定义 RSS。

### CS2 / 电竞核心来源（默认启用 7 个，另有 1 个默认停用备选）

| 默认启用 | ID | 名称 | 归类 | 周期 | 说明 |
|---|---|---|---|---|---|
| ✅ | cs2-steam-cn | CS2 官方公告（中文） | CS2 | 5 分钟 | Steam App 730 官方中文公告（版本更新、地图调整、Major 官方消息），支持 Last-Modified/304 |
| ✅ | cs2-hltv | HLTV.org（CS2 新闻） | CS2 | 10 分钟 | CS2 权威电竞媒体官方 RSS（转会、赛事、Top20），实测 `200 application/rss+xml` 10 条 |
| ✅ | cs2-dust2 | Dust2.us（CS2 电竞） | CS2 | 5 分钟 | CS2 专业电竞媒体英文站（战队动态、HLTV Top20、赛事） |
| ✅ | cs2-dust2-in | Dust2.in（CS2 全球赛事） | CS2 | 5 分钟 | Dust2 国际/印度站（与 dust2.us 互补，覆盖 TYLOO、亚洲赛事与欧洲转会） |
| ✅ | cs2-skinsmonkey | SkinsMonkey（CS2 饰品攻略） | CS2 | 10 分钟 | CS2 饰品/武器箱/市场攻略博客，支持 ETag/304 |
| ✅ | cs2-tradeit | TradeIt（CS2 饰品/机制） | CS2 | 10 分钟 | CS2 饰品与机制博客，`filter_cs2_only = true` 过滤偶发的非 CS2 内容 |
| ✅ | esports-insider | Esports Insider（电竞/CS2） | 电竞（CS2 归 CS2） | 10 分钟 | 综合电竞媒体，关键词自动分流至 `CS2` / `电竞` |
| ⬜ | esports-prosettings | ProSettings（CS2 外设/参数） | 电竞（仅筛 CS2） | 15 分钟 | 默认停用备选，开启后仅收录标题/摘要含 CS2 关键词的条目 |

> **HLTV 抓取说明**：HLTV 的 Cloudflare 对浏览器伪装的 User-Agent 会返回 403 挑战页，但对本程序诚实声明的 RSS 阅读器 UA（`Xw/0.1 (Windows; RSS Reader)`）返回 200 正常 XML。本程序**不伪造浏览器 UA、不绕过反爬**，按 10 分钟周期礼貌抓取；若用户所在网络被 Cloudflare 拦截，源列表会明确显示错误状态并按退避策略重试，不会静默失败。Steam 英文源与中文源链接 GUID 相同，为避免跨源去重互顶仅默认启用中文官方源。

### 其它行业资讯来源（次要内容，29 个，默认启用 18 个）

| 默认启用 | ID | 名称 | 归类 | 周期 |
|---|---|---|---|---|
| ✅ | chinanews-scroll | 中新网即时 | 要闻 | 5 分钟 |
| ✅ | huxiu | 虎嗅 | 商业 | 10 分钟 |
| ✅ | 36kr-newsflash | 36氪快讯 | 商业 | 5 分钟 |
| ✅ | ithome | IT之家 | 科技 | 10 分钟 |
| ✅ | sspai | 少数派 | 科技 | 15 分钟 |
| ⬜ | solidot / oschina / qbitai / infoq-cn / ifanr / tmtpost / techcrunch | Solidot、开源中国、量子位、InfoQ 中文、爱范儿、钛媒体、TechCrunch | 科技（备选） | 15 分钟 |
| ✅ | chinanews-finance / wallstreetcn | 中新网财经 / 华尔街见闻 | 财经 | 10 分钟 |
| ⬜ | cnbc / marketwatch | CNBC Top News / MarketWatch | 财经（备选英文） | 15 分钟 |
| ✅ | chinanews-sports / huanqiu-sports | 中新网体育 / 环球网体育 | 体育 | 10 分钟 |
| ⬜ | sky-sports | Sky Sports | 体育（备选英文） | 15 分钟 |
| ✅ | variety / thr / ylzbl | Variety / Hollywood Reporter / 娱乐资本论 | 娱乐 | 15 分钟 |
| ✅ | motor1 / electrek / insideevs | Motor1 / Electrek / InsideEVs | 汽车（英文源） | 15 分钟 |
| ✅ | chinanews-health | 中新网健康 | 健康 | 10 分钟 |
| ⬜ | statnews | STAT Health News | 健康（备选英文） | 15 分钟 |
| ✅ | chinanews-edu / jiemodui | 中新网教育 / 芥末堆看教育 | 教育 | 15 分钟 |

> **关于分类与语言**：关键词规则（`classify_keywords`）会在源默认分类基础上按标题/摘要关键词微调单条归类（CS2 关键词优先级最高，其次电竞，再其次汽车/科技/健康等）。所以非电竞源里出现 CS2 相关新闻也会自动归入「CS2」，而「科技」里偶尔仍可能混入跨界标题。汽车与部分娱乐默认源为英文国际 RSS（原因见「已知限制」）。

---

## 5. 架构与代码结构

严格遵循「UI 不直接访问网络、不直接写 SQL」：

```text
RSS / Atom
   │ (reqwest + 超时/ETag/304/重试/代理)
   ▼
fetcher.rs ──► parser.rs (feed-rs + quick-xml 提取 GUID + 编码/HTML清洗/关键词分类)
   │
   ▼
scheduler.rs (独立后台线程 + Tokio runtime + 错峰调度/退避/断网保护)
   │                                   │
   ▼                                   ▼
storage.rs (SQLite WAL + FTS5)    AppEvent (std::sync::mpsc)
   │                                   │
   ▼                                   ▼
pipeline.rs (可解释规则打分) ◄── 查询服务 ──► app.rs (Slint 事件泵 150ms 刷新 UI 模型)
                                                ├─ TickerWindow (资讯条)
                                                ├─ MainWindow   (主窗口)
                                                └─ AppTray      (系统托盘)
```

```text
src/
  main.rs          入口（Release 为 windows 子系统）
  lib.rs           模块导出（Slint 组件生成）
  model.rs         SourceConfig（含 is_cs2/filter_cs2_only）、分类常量（CS2/电竞）、ArticleView
  source.rs        37 个默认源（CS2/电竞置顶）、SourceAdapter trait、CS2 关键词过滤与分类
  fetcher.rs       reqwest 封装：ETag/304、超时、大小限制、重试退避、代理
  parser.rs        RSS/Atom 解析、编码检测、HTML 清洗、时间解析、去重键
  pipeline.rs      桌面条打分（CS2 加权）、周期标题去重、CS2 优先最近 10 条选取
  storage.rs       SQLite 初始化、upsert、FTS5/LIKE 搜索、标记位、清理、统计
  scheduler.rs     后台引擎线程、命令/事件协议、调度/退避/断网/代理热切换、导入导出
  app.rs           AppContext、窗口/托盘/定时器绑定、设置持久化协调
  platform.rs      浏览器打开(ShellExecuteW)、HKCU 开机启动(winreg)、相对时间格式化
  verify_mode.rs   `--verify-ui` 自动化验证脚本与快照生成（正式功能无关时不会启动）
  png_util.rs      无依赖 PNG 编码（供验证模式保存窗口快照）
ui/
  theme.slint      Theme 调色板、UiBridge 共享接口、数据结构
  components.slint 按钮/标签/分类徽标组件
  ticker.slint     资讯条窗口
  main_window.slint 主窗口（浏览/资讯源/设置三个标签页）
  main.slint       导出与系统托盘 AppTray 定义
scripts/
  measure_resources.ps1  Windows 实测内存/CPU/启动/单文件运行脚本
tests/
  integration.rs   本地 TCP 测试服务器 + 端到端引擎集成测试（无需外网）
  live_feeds.rs    真实互联网 RSS 测试（标记 #[ignore]）
```

---

## 6. 测试与验证命令

所有命令均需先设置第 2 节中的 PATH / RUSTUP_HOME / CARGO_HOME 环境变量。

### (1) 离线单元测试 + 集成测试（不访问外网，不弹窗）

```bash
cargo test
```

- **31 个单元测试**：URL 规范化与去重、HTML 清洗、GB2312 解码、GMT/RFC2822 时间解析、同源 upsert 保留已读收藏与跨源去重、FTS5 与 2 字中文搜索、CS2/电竞关键词分类与单词边界匹配、`filter_cs2_only` 过滤、CS2 打分压过更新非 CS2 新闻、周期性补丁标题不误折叠、CS2 优先最近列表、主列表聚焦分类 SQL 排序与显式分类/搜索隔离、旧配置一次性迁移且不复活已删源、TOML 配置往返与 UTF-8 BOM 兼容、导入导出校验、HKCU 开机启动项开关并恢复原状态（不留自启）、拒绝非 http(s) 链接等。
- **4 个集成测试**（全部在本机 `127.0.0.1` 随机端口启动真实 TCP 服务进行真实 HTTP 请求）：
  1. `fetcher_handles_etag_304_and_xml_labeled_html`：200+ETag、解析、`If-None-Match` 返回 304、版本更新后重新 200、HTML 伪装 XML 被拒绝且不重试。
  2. `fetcher_retries_5xx_and_rejects_oversized_or_timeouts`：500 后自动重试成功、超大响应拒绝、超时返回可重试错误。
  3. `engine_end_to_end_local_sources_flags_persistence_and_error_state`：真实引擎抓取→解析→入库→桌面条池→收藏/标读→收藏筛选→异步添加自定义源成功/假 HTML 源失败不入库→停用源持久化→Shutdown 后引擎线程退出→重开 SQLite/TOML 验证收藏与已读持久化。
  4. `engine_switches_proxy_and_ignores_stale_inflight_failures`：源先走一个挂起的坏代理（请求仍在途），切换到好代理并 `RefreshAll` 后，旧坏代理结果不污染错误状态，3 个源全部恢复成功。

最近一次结果：**31 + 4 全部通过（0 失败）**（另 1 个真实浏览器打开测试标记 `#[ignore]` 保留手动运行）。

### (2) 真实 RSS 联网测试（访问外网，无界面）

```bash
cargo test --release --test live_feeds -- --ignored --nocapture
```

最近一次结果（2026-12-27）：**2/2 通过**。
- 37 个内置源（25 个默认启用）**37/37 抓取并解析成功，默认启用源 25/25 成功**（含 HLTV、Steam 官方中文公告、Dust2.us、Dust2.in 等 CS2 源全部 200 且返回新鲜条目）。
- 引擎对 7 个源（5 个 CS2/电竞 + 中新网 + IT之家）真实抓取入库：库内 `CS2` 分类 39 条，`Category("CS2")` 查询全部只返回 CS2；桌面条轮换池 Top10 **全部为 CS2**（10/10），主窗口默认 `All` 列表 Top 5 **全部为 CS2**；`科技` 分类查询仍严格为科技且按时间倒序；再次 `RefreshAll` 后数据库计数不变（304 与去重生效），引擎正常退出。

### (3) 默认浏览器打开测试（会真实打开一个 localhost 页面标签页）

```bash
cargo test --test integration open_in_browser_launches_default_browser -- --ignored --nocapture
```

最近一次结果：通过（`ShellExecuteW` 返回成功并调起系统默认浏览器）。

### (4) 真实 UI 行为与快照验证（约 66 秒，会真实显示窗口与托盘）

```bash
# 使用独立临时数据目录，避免影响日常使用数据
XW_DATA_DIR="$TEMP/xw-verify" ./target/release/xw.exe --verify-ui "$TEMP/xw-verify"
```

它会驱动真实引擎、窗口和托盘，执行 21 项行为断言（含前端新增的详情预览、Esc、手动切换、主题切换断言；控制台输出 `[VERIFY][PASS]` / `[VERIFY][FAIL]`），并在输出目录保存 11 张 PNG 窗口快照。最近一次在合并 CS2 内容改造后的 Release 构建上的结果：**21/21 全部 PASS**，断网恢复后默认启用源 0/25 处于错误状态。

### (5) 资源占用与启动实测脚本

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/measure_resources.ps1
```

自动执行：40 秒真实抓取预热缓存 → 冷启动测首窗时间 → 分别测量「仅资讯条待机」与「主窗口打开」稳定后的内存（30 秒采样）与空闲 CPU → 用最小 `PATH` 验证可执行文件独立运行。

---

## 7. 实测资源占用（Windows 11 专业版 26100，Release 构建）

测试机器：Windows 11（10.0.26100）、32 逻辑核、物理分辨率 2560×1440（125% DPI，`PerMonitorV2`）。测量数据目录含 **334～720 条**真实缓存资讯，SQLite 文件约 2.2～3.1 MiB。测试方法见 `docs/VERIFICATION_AND_MEASUREMENTS.md` 与 `scripts/measure_resources.ps1`。

| 指标 | 交接目标 | 实测值 | 是否达标 |
|---|---|---|---|
| 资讯条待机（主窗口隐藏）工作集内存 WorkingSet | 尽量 30～60 MB | **约 36.3～39.2 MB**（两次实测：36.32 MB / 39.11 MB 中位数） | ✅ 达标 |
| 主窗口打开工作集内存 WorkingSet | 尽量 < 80 MB | **约 42.6～45.7 MB**（两次实测中位数 42.55 MB / 45.71 MB） | ✅ 达标 |
| 私有内存 Private Bytes | — | 待机约 65～68 MB，主窗打开约 70～72 MB | （参考值） |
| 空闲 CPU（30 秒采样，无抓取任务期间） | 接近 0 | 待机 **0.05%～0.25% 单核**（折合整机 0.0016%～0.0079%）；主窗打开 **0%～0.10% 单核** | ✅ 接近 0 |
| 启动到窗口可见（有缓存热启动） | — | 资讯条与主窗口均约 **0.33～0.60 秒** | — |
| 冷启动（全新目录、无数据库）首窗可见 | — | **约 0.46～0.82 秒**（窗口先显示缓存占位并立即触发后台拉取） | — |
| Release 可执行文件体积 | — | **16.83 MB** | — |
| 脱离 MinGW 环境运行（`PATH` 仅 System32） | — | **正常启动并显示窗口**（无缺失 DLL） | ✅ |

> 注：Windows 的 WorkingSet 会受系统内存回收策略影响；上表为启动后静置 25 秒稳定期内的实测范围，未人为调用内存压缩 API 美化数值。私有内存（Private Bytes）比工作集略高，若用任务管理器默认「内存（专用工作集）」查看，数值介于两者之间。

---

## 8. 已知限制与未实现 / 未验证项（如实说明）

### 功能与内容上的限制
1. **汽车、娱乐部分默认源为英文源**：国内汽车门户（汽车之家、懂车帝等）与娱乐门户公开 RSS 大多已停止维护、返回旧快照（2016/2025 年数据）或 HTML 反爬页（36氪主站 `/feed`、财新、澎湃等），因此默认汽车源选用已实测新鲜的英文 RSS（Motor1、Electrek、InsideEVs），娱乐源为 Variety、Hollywood Reporter（英文）加娱乐资本论（中文）。虎嗅/36氪/IT之家中的汽车与娱乐新闻会经关键词归类补充中文内容。
2. **关键词自动分类不是 100% 准确**：例如标题含「AI」或「小米」的非科技类文章可能被归入科技；电竞外设/显示器评测正文若提到「电竞」也可能被归入「电竞」；CS2 英文战队名（如未写 CS2 的 Spirit/FURIA 转会标题在混合源里）若标题和摘要都不含 CS2 关键词会落入默认分类，但在纯 CS2 源（HLTV/Dust2/Steam 官方）中仍会正确归为 `CS2`。
2b. **部分 CS2 网站公开 RSS 受反爬或已下线**：DotEsports CS、Dexerto CS、esports.gg CS2、5EPlay、完美世界 CS（csgo.wanmei.com）、Max+ 等经实测返回 Cloudflare 403 HTML、JS 挑战页或 404，未纳入默认源（不绕过反爬）。
3. **原文阅读在默认浏览器打开**：按交接要求第一版不做内置全文阅读器，没有离线全文快照；部分源（如虎嗅）摘要本身较短。
4. **资讯条宽度与拖动**：宽度、透明度、轮询间隔、置顶分类等均在设置页调整；拖动窗口依赖 Windows 原生窗口移动（`WindowMoveArea`）。
5. **历史数据时间戳**：修复 GMT 时间解析前写入旧库的个别文章若曾被填入估算时间，需要下次该源内容更新时才会被真实时间修正（新数据库无此问题）。

### 未做或仅部分实现的第三阶段项（交接第三阶段）
6. **多显示器**：位置记忆与边界钳制使用显示器工作区 API（`MonitorFromPoint` / `GetMonitorInfoW`）并支持 `PerMonitorV2` DPI 感知，但**未在多物理显示器机器上实测**，目前默认初始位置固定在主显示器顶部居中。
7. **数据备份**：SQLite 支持 WAL 下直接复制备份，但没有提供应用内「一键备份/还原数据库」按钮（有订阅源 TOML 导入导出，数据库文件位于数据目录可自行复制）。
8. **Windows 安装包/打包分发**：已提供 Inno Setup 安装包脚本（`installer/xw.iss`，按用户安装、无需管理员权限）和单文件便携 Release `.exe`；**未做代码签名**，也未在干净的 Windows 10 机器（无开发环境）上做最终分发安装测试。

### 自动化测试覆盖之外、未人工实测确认的交互
9. **真实鼠标右键点击系统托盘弹出菜单**：托盘图标与菜单项通过 Slint `system-tray`（底层 `Shell_NotifyIconW`）注册，所有托盘回调（显示主窗、显示/隐藏资讯条、暂停轮换、立即刷新、退出）均已通过 `invoke_*` 触发验证，但**未用真实鼠标在 Windows 通知区域右键弹出原生菜单截图验证**。
10. **悬停暂停与点击展开**：通过 Slint 窗口 `dispatch_event` 派发真实的 `PointerMoved` / `PointerPressed` / `PointerReleased` 事件验证通过（非直接调用业务回调），但未用物理鼠标移动脚本测试过跨越子控件的悬停边界情况；窗口拖动未用 OS 级鼠标拖拽测试。
11. **开机自启动**：注册表读写逻辑已通过自动化测试（写入 `HKCU\...\Run\Xw` 后删除并恢复原状态，且默认关闭）；但**未执行 Windows 重启/重新登录来验证登录后确实自启**。开启自启动后在设置页切换开关会立即生效。
12. **代理类型**：`http://` 代理（含不可达代理离线模拟与代理恢复）已实测；`socks5://` 代理配置代码路径使用 `reqwest` 的 `socks` 特性实现，但未用真实 SOCKS5 服务器联调。

### 外观与开发环境
13. **圆角透明窗口边缘**：软件渲染 + DWM BlurBehind 下，在部分壁纸背景下圆角外边缘可能有极轻微锯齿/直角底色痕迹（纯外观问题，不影响交互）。
14. **Clippy 未运行**：本机 rustup `minimal` 工具链未安装 `clippy` 组件（`cargo build` / `cargo test` 均无编译警告）。
15. **第三方许可证说明**：UI 使用 Slint 1.19.1。Slint 提供 GPL-3.0 / 商业授权 / 免费桌面应用许可（Slint Royalty-free License）等选项，本应用为非商业桌面应用方向并在「设置」页保留了 `AboutSlint` 标识组件（符合 Slint Royalty-free License 对展示 Slint 徽标的要求）。若未来闭源商业分发，请按 Slint 官方许可条款确认授权方式。

---

## 9. 下一步建议

1. 增加应用内「备份数据库 / 恢复数据库」与更丰富的国产 RSS 源目录（用户可在源页自定义 RSS 地址先行添加）。
2. 多显示器实机测试（副屏位置记忆、DPI 缩放切换）、系统托盘真实右键菜单人工验收、重启后开机自启验收。
3. 在干净的 Windows 10 机器（无开发环境）做安装包/便携版的最终分发测试，并按需进行代码签名。
4. 若需要更精细的兴趣推荐，可在现有规则层扩展「来源内分类权重」或「关键词屏蔽词」（仍为纯规则，无需本地模型）。
