# Agent Hub 质量、性能（10×）与 UI/UX 全面升级技术实施方案书

> **定位**：本文档把 2026-12-26 三人评测工作室发现的全部问题，转化为**可直接通过 Agent Hub 自身协同闭环推进（狗食 Dogfooding）**的技术实施方案、可锁定**蓝图**全文与 5 包 **WBS DAG** 派发规格。
>
> - **审阅席（Architect）**：Antigravity
> - **交付席（Lead）**：DSH Desktop（`dsh-hub-bridge` + 原生桌面会话 + 独立 `git worktree`）
> - **需求单编码**：`REQ-UPGRADE-01`
> - **权威评测来源**：
>   - QA 规则核验：`report-qa.md`（Live 44 项 `40/2/2` · MCP `11/11` · DSH 桥接 `26/26`）
>   - 性能压测基准：`report-perf.md`（B1–B6 全量基准 + 27 条 `EXPLAIN QUERY PLAN`）
>   - UI/UX 审计：`report-uiux.md`（三端视觉割裂矩阵 + WCAG 对比度 + API 实测快照）
> - **执行状态**：**阶段 0（待主人确认蓝图与 3 项前置决策，尚未创建需求单或锁定蓝图）**

---

## 一、问题总表（Consolidated Audit Issues）

### A. 规则闭环与核心正确性缺陷（9 项）

| 编号 | 级别 | 精确位置 | 实测现象 / 风险 | 目标验收指标 |
|---|---|---|---|---|
| **A-01** | **P0/P1** | `src/hub/decisions.rs:529-531`、`src/hub/delivery.rs:175` | 门禁 3 连败触发 `REWORK_BREAKER` 时 `blocked_from = GATE_CHECKING`；主人选择 `ACCEPT_ADVICE` 或 `DIRECTIVE` 后原样恢复为 `GATE_CHECKING`，此后 `submit`/`review`/`heartbeat` 全部返回 `409`，工作包永久卡死。 | 两个动作遇 `GATE_CHECKING` 时自动映射回 `IN_DEV` 并刷新心跳；集成测试验证可继续 `submit` 并通过。 |
| **A-02** | **P0** | `src/git_ops/local.rs:495-498` | Windows 下 `Command::new("cmd").args(["/D", "/S", "/C", verify_cmd])` 被 MSVCRT 转义双引号为 `\"`，导致 `node -e "..."` 或带引号路径直接报 `MODULE_NOT_FOUND`。 | 改用 `CommandExt::raw_arg` 传入原始命令串；带双引号 `verify_cmd` 实跑退出码 `0`。 |
| **A-03** | **P1** | `src/hub/decisions.rs:387` | `stall_timeout_minutes`（25m）看门狗 `Hub::detect_stall` 在 `serve`/`desktop`/`cli`/bridge 中 **0 调用者**，静默失联会话永不熔断。 | `serve` 与内嵌桌面端启动周期性后台巡检任务，超时自动转 `BLOCKED_ON_HUMAN` + `EXECUTION_ANOMALY`。 |
| **A-04** | **P1** | `src/server/state.rs:109` | 硬编码 `HubConfig::default()`，除单需求单创建时的 `max_concurrency` 及桥接侧 `handoff_*` 外，其余阈值运行期不可配置。 | 支持通过配置文件 / 环境变量 / CLI 覆盖全部 8 项阈值并在启动时校验 `!= 0`。 |
| **A-05** | **P2** | `src/config.rs:19,32,49` | `architect_rotate_hint_rounds`（10 轮）仅定义校验，无任何计数或 API 提醒字段。 | 维护审阅席累计裁定轮数，在 `review` 响应与 `/api/status` 返回 `architect_review_count` 与 `architect_rotate_hint`。 |
| **A-06** | **P2** | `src/git_ops/local.rs:534-575` | 机械门禁采用两点 diff（`<integration>..HEAD`），并行兄弟包合入后，`diff_stat`/`diff_preview` 混入反向删除噪音行。 | 改为三点 diff（`<integration>...HEAD`），并行分支仅展示本工作包真实增量变更。 |
| **A-07** | **P2** | `src/server/harness.rs:131` | `GET /api/harness/status` 调用 `probe_all` 时，任一执行端配置文件不可读（如 `os error 5`）直接返回顶层 HTTP `500`，连坐全部 4 张卡片。 | 逐端隔离 probe 错误到对应条目（`error` 字段），单端异常不影响其余 3 端返回 `200`。 |
| **A-08** | **P2** | `src/db.rs:28`、`skills/hub-architect/SKILL.md` | `work_packages.code` 为全局 `UNIQUE`，但 `SKILL.md` 仍建议 `WP-001` 且未说明跨需求冲突 `409`；`lock-blueprint` 后仍允许 `POST /work-packages` 直接调度。 | `SKILL.md` 与报错文案明确全局唯一约定（并推荐带需求前缀如 `WP-UPG-01`）；`SPEC.md` 明确锁蓝图后追加工作包策略。 |
| **A-09** | **P2** | `dsh-hub-bridge/lib/tools.js:171`、`src/hub/decisions.rs:536`、`src/hub/initiatives.rs:13` | `hub_escalate` 描述误写 `"from the architect seat"`；`RESET_RETRIES_AND_CONTINUE` 同时清零全部 3 个计数器；`create_initiative` 未预检 `repo_path` 存在性。 | 修正文案；按触发红线精准重置计数（并保留明细事件）；建单时预检 `repo_path` 为合法 Git 目录。 |

### B. 性能与扩展性瓶颈（7 项，基准 `10` 需求 / `150` WP / `3,000` 事件 / `50` 裁决）

| 编号 | 级别 | 精确位置 | 实测基线数据 | 10× 优化目标 |
|---|---|---|---|---|
| **B-01** | **P0** | `src/server/state.rs:90,115,133`、`src/server/operations.rs:58,127,204` | 全局 `git_permit: Mutex<()>` 跨需求串行且在 `verify_cmd` 期间持有；并发 `claim` 被 2s 门禁阻塞 **`+2,303.9 ms`（3.51×）**。 | 按 canonical `repo_path` 分桶 `tokio::sync::Mutex`；**执行 `verify_cmd` 前释放锁并异步化**，跨包/跨仓阻塞 **`0 ms`**。 |
| **B-02** | **P0** | `src/git_ops/local.rs:344-910` | 单 WP 启动 **29–34 个子进程**（`approve` 18–21 `git.exe`，4–5× `worktree list`），纯生命周期开销 **`~3,970 ms`**（`approve` `2,385 ms`）。 | 阶段内缓存 `worktree list` + `git merge-tree --write-tree` 快速合入（回退常驻 `.integration`），纯开销 **`≤ 400 ms`（~10×）**。 |
| **B-03** | **P0** | `src/server/handlers.rs:182-194`、`src/hub/mod.rs:265-304`、`src/hub/decisions.rs:104-127` | `GET /api/work-packages` 触发 **331 查询 N+1 墙**（仅 **`232 RPS` / P99 `157 ms`**，比 heartbeat 慢 `31.4×`）；`GET /api/decisions` **51 查询**且 Rust 侧过滤（**13.9×** 浪费）。 | 2 查询批量加载 + SQL `WHERE` 下推 + `prepare_cached` + 1 写 / 4–8 读 WAL 连接池，目标 **`≥ 3,500 RPS`（15×+）**。 |
| **B-04** | **P1** | `web/assets/app.js:457-575`、`web/assets/panel.js:447-631`、`dsh-hub-bridge/lib/bridge.js:234-298` | 10 次突发事件：`app.js` 发 **40–70 REST**、`panel.js`（30 running）发 **340 REST** + 全量 `innerHTML`（含隐藏 Tab）；`bridge.js` 单次 reconcile 串行 **33 REST**。 | SSE 增量 patch + 250ms 防抖 + keyed DOM 更新 + 跳过隐藏 Tab + `bridge.js` 复用 `pkg` + `GET /api/sessions?status=ACTIVE`，REST 降 **10–35×**。 |
| **B-05** | **P1** | `src/server/events.rs:165-177`、`src/hub/sessions.rs:335-380`、`src/hub/initiatives.rs:94` | 无游标 `GET /api/events` 倾倒 **3,100 条 = `1.35 MB`**；`GET /api/initiatives` `blueprint_markdown` 占 **`87.7%`**；`submission_received` 占时间轴字节 **`63.2%`**。 | 无游标默认限 50 条（**>130×** 更小）；`EventBus` 预序列化 `Arc<str>` 扇出；列表默认省略 `blueprint_markdown`；时间轴分页 + `RawValue`。 |
| **B-06** | **P2** | `src/server/web.rs:60-94`、`Cargo.toml` | `326.1 KB` 静态资源无 `gzip`/`br`（浪费 `4.47×`/`4.90×`）、`no-cache`、无 `ETag`、每请求 `into_owned()` 拷贝。 | 启动预压缩 `br`/`gzip` + SHA-256 `ETag` + `304` + `Bytes::from_static` + `CompressionLayer` + thin-LTO/strip。 |
| **B-07** | **P2** | `src/db.rs:169-181`、`src/hub/mod.rs:402`、`src/desktop/app.rs:371-434,576-590`、`src/desktop/runtime.rs:181-355` | 缺 `cache_size`/`mmap_size`/`temp_store`/`journal_size_limit` 与 3 个 `status` 索引；`next_code_number` 全索引扫描；桌面端 `--start-hidden` 仍预建 2 个 WebView2、blur 每次开 OS 线程。 | 补 PRAGMAs/索引/`code_sequences`；懒加载 WebView2（省 **150–300 MB RAM**）+ 异步 blur 定时器 + 事件过滤 + `worker_threads(2)`。 |

### C. UI/UX 风格割裂与认知摩擦（11 项）

| 编号 | 级别 | 精确位置 | 实测现象 / 风险 | 目标验收指标 |
|---|---|---|---|---|
| **C-01** | **P0** | `web/assets/app.css:789-831`、`web/assets/panel.js:37-49` | **8 个活跃状态中 6 个在 `/` 与 `/panel` 配色冲突**（`BLOCKED_ON_HUMAN` 红↔黄、`PAUSED` 琥珀↔红、`GATE_CHECKING` 紫↔蓝、`IN_DEV` 蓝↔翠绿）。 | 单一 `tokens.css` 统一全部 11 状态 + 5 类红线语义色，零跨窗冲突。 |
| **C-02** | **P0** | `app.css:446,945,1185,1270,1554` | `1280×840` 默认窗口下，顶栏+KPI+需求单+2 条裁决卡占 **`~828px`**，整张 5 列 WBS 看板掉出首屏；`.board` 硬编码 `min-width: 1200px`。 | `52px` 顶栏 + 可折叠 `44px` KPI Strip + `42px` 待裁决横幅，看板首屏露出 **`≥ 540px`**。 |
| **C-03** | **P0** | `web/assets/app.js:796` | 无条件在 `RESET_RETRIES_AND_CONTINUE` 上硬编码「推荐」徽标，无视 `architect_advice`。 | 后端返回 `recommended_action: Option<...>`，前端仅在该字段命中时渲染「推荐」。 |
| **C-04** | **P1** | `web/assets/app.css`、`web/assets/panel.css`、`docs/agent-hub-使用指南.html` | 三套割裂视觉语言（合计 `104.9 KB` 零共享令牌；使用指南用 GitHub 暗蓝 + 蓝方块 logo + `Master/Slave` 术语）。 | 三端共享翠绿+琥珀金「折纸蜂巢」品牌与 `tokens.css`，统一 `审阅席/交付席` 术语。 |
| **C-05** | **P1** | `web/assets/app.js:1304` | Token 水位仅 `≥ 400,000`（100%）变黄，`385K / 400K`（96.25%）仍为正常翠绿。 | 三段式语义预警：`0–74%` 翠绿、`75–94%` 琥珀、`≥ 95%` 橙红。 |
| **C-06** | **P1** | `src/hub/delivery.rs`、`src/hub/decisions.rs` | `REWORK_BREAKER` 自动生成的背景/选项/建议全英文，嵌入中文 UI 造成双语撕裂。 | 默认文案全面中文化（保留原始技术码在折叠详情中）。 |
| **C-07** | **P1** | `web/assets/app.js:648-856`、`web/assets/panel.js:926-1221` | 空态零引导（全 `0` KPI + 空列，不引导装配或建单）。 | `initiatives.total === 0` 时渲染居中「3 步启用引导卡」+ 可复制开场 Prompt。 |
| **C-08** | **P1** | `src/server/mod.rs` | 缺失单需求单急停/恢复 API（`POST /api/initiatives/:id/pause` 实测 `404`）。 | 新增 `POST /api/initiatives/:id/pause` 与 `/resume` 并在需求单工具栏接入。 |
| **C-09** | **P1** | `app.css`、`panel.css` | 亮色 `--faint`（`#7b8c84`）对比度 `3.54:1` / `3.34:1`（FAIL WCAG AA）；字号 18/11/17 种（小窗低至 **`8px`**）；圆角 22/12/8 种。 | 亮色 `--fg-faint` 提深至 `#5f7069`（`≥ 4.78:1`）；收敛为 8 级字号（最小 `11px`）、5 档圆角。 |
| **C-10** | **P1** | `web/assets/app.js:972-1340` | 详情抽屉 5 大区块纵向平铺无导航；无快捷键与术语速查。 | 抽屉改 5 Tab（概况/蓝图/时间轴/会话链/接力单）；加 `?` 速查与 `J/K/Enter/Esc`。 |
| **C-11** | **P2** | `web/index.html:21,53`、`web/panel.html:1-12`、`web/assets/panel.js:1616` | `index.html` SVG `id="ah-origami-bg"` 重复；`panel.html` 缺 `favicon`、不同步主题、无深链、`SSE 在线订阅` 占概览主卡。 | 去重 ID、补 `favicon`、共享 `localStorage['agent-hub-theme']`、支持 `/?wp=id&tab=` 与 `/?decision=id` 深链、小窗概览改「需要关注」。 |

---

## 二、分层技术实施方案（Architecture Design）

### Track A：规则闭环与核心正确性（`WP-UPG-01`）

1. **状态机卡死修复**（`src/hub/decisions.rs`）
   - 在 `resolve_decision` 的 `AcceptAdvice | Directive` 分支：
     ```rust
     let (new_status, refresh_heartbeat) = match action {
         ResolutionAction::AcceptAdvice | ResolutionAction::Directive => {
             let target = if blocked_from == WorkPackageStatus::GateChecking {
                 WorkPackageStatus::InDev
             } else {
                 blocked_from
             };
             (target, target == WorkPackageStatus::InDev)
         }
         ...
     ```
   - 新增可选字段 `recommended_action: Option<ResolutionActionKind>`（DB `MIGRATION_3` 在 `decisions` 表追加 `recommended_action TEXT`，并兼容老数据 `NULL`）；`REWORK_BREAKER` / `MERGE_CONFLICT` / `EXECUTION_ANOMALY` 的默认背景、备选方案、建议文案统一中文化。
   - `ResetRetriesAndContinue`：根据 `decision.kind` 与 `blocked_from` 精准清零对应计数器（`GateChecking → gate_failures=0`、`InReview/InDev → review_round=0`、`Merging/MergeConflict → conflict_retries=0`），并在事件 payload 中记录 `reset_counters` 数组。
2. **Windows `verify_cmd` 引号修复 & 三点 diff**（`src/git_ops/local.rs`）
   - `#[cfg(windows)]` 下使用 `std::os::windows::process::CommandExt::raw_arg` 传入 `"/D /S /C \"" + verify_cmd + "\""`（避免 Rust MSVCRT 把内嵌 `"` 转义为 `\"`）。
   - `run_gate` 中 `diff_stat` 与 `diff_preview` 改为三点 range：`format!("{integration_branch}...HEAD")`，消除并行兄弟包合入后的反向噪音；`rev-list --count` 仍保持 `format!("{integration_branch}..HEAD")` 或使用 `merge-base` 核验新 commit。
   - `tail_text` 改为按 UTF-8 字节边界（`floor_char_boundary` 或安全 char 步进）截断，避免两次全量 `chars()` 遍历。
3. **Harness 逐端容错 & 需求单级急停 & `repo_path` 预检**
   - `src/server/harness.rs`：`probe_all` 改返回 `Vec<HarnessProbeResult>`，单个配置路径遇 IO/权限错误时仅填充该端 `status: "error", message: ...`，HTTP 保持 `200`。
   - `src/hub/control.rs` + `src/server/mod.rs` + `src/server/handlers.rs`：新增 `pause_initiative` / `resume_initiative` 与路由 `POST /api/initiatives/:id/pause`、`/resume`，只冻结/恢复该需求单下非终态工作包（精准还原 `paused_from`）。
   - `src/hub/initiatives.rs`：`create_initiative` 校验 `Path::new(&repo_path).is_dir()`（且支持测试场景下明确报错，避免直到第一次 `claim` 才失败）。
4. **25 分钟失联看门狗落地**（`src/server/state.rs`、`src/server/mod.rs`、`src/desktop/runtime.rs`）
   - 在 `serve` 与内嵌桌面端启动周期任务（如每 `60s` 检查一次），扫描 `IN_DEV` 工作包调用既有 `Hub::detect_stall`，命中超时立即生成 `EXECUTION_ANOMALY` 裁决单并广播 SSE 事件。

### Track B：10× 性能工程架构（`WP-UPG-02` + `WP-UPG-04`）

1. **SQLite 引擎与 N+1 清零**（`src/db.rs`、`src/hub/*.rs`）
   - `configure()` 新增 PRAGMAs：`cache_size = -65536`（64 MB）、`mmap_size = 268435456`（256 MB）、`temp_store = MEMORY`、`journal_size_limit = 67108864`（64 MB）、`wal_autocheckpoint = 1000`。
   - `MIGRATION_3`（幂等升级）新增：
     - `idx_decisions_status ON decisions(status, id)`
     - `idx_initiatives_status ON initiatives(status, id)`
     - `idx_work_packages_status ON work_packages(status, id)`
     - `code_sequences(name TEXT PRIMARY KEY, next_value INTEGER NOT NULL)`（替换 `next_code_number` 全索引扫描，事务内原子自增，遇手工插入自动回退同步）。
   - **2 查询批量加载**：`list_all_work_packages` 与 `load_work_packages_for_initiative` 先查 `work_packages`，再一次 `SELECT edge.work_package_id, dep.code FROM work_package_deps edge JOIN work_packages dep ON dep.id = edge.depends_on_id` 建 `HashMap`。
   - `list_decisions(work_package_id, status)` 将条件全部下推到 SQL `WHERE` 子句（1 查询完成）。
   - `count_delivery_slots` 改单条 `SELECT COUNT(*)`；`record_heartbeat` 精简为单条 `UPDATE ... WHERE id=?1 AND status='IN_DEV'`；热点 SQL 改 `conn.prepare_cached`。
   - **读写分离连接池**：1 个写 `Mutex<Connection>` + 4–8 个 `SQLITE_OPEN_READ_ONLY` WAL 连接池，让高频只读并发不再阻塞在单一 `Mutex<Hub>`。
2. **锁解耦与异步 Git/门禁**（`src/server/state.rs`、`src/server/operations.rs`、`src/git_ops/local.rs`）
   - 用按 canonical `repo_path` 分桶的 `HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>`（或轻量 `Mutex<HashMap<...>>` 获取 `Arc`）替换全局 `git_permit: Mutex<()>`。
   - **核心解耦**：`submit` 仅在短 git 检查步骤持有仓库锁；**执行 `verify_cmd` 前释放仓库锁**，并改用 `tokio::process::Command` 异步等待（支持可配置超时，不占 blocking 线程池）。
   - **减少 `git.exe` 子进程**：合并单次阶段内的 `worktree list --porcelain` 缓存；合并/复用 diff 采集；`merge_to_integration` 优先尝试 `git merge-tree --write-tree` + `git commit-tree` + `git update-ref` 无盘合入（检测到冲突或 Git < 2.38 自动回退现有 `.integration` helper worktree 路径）。
3. **传输压缩、缓存与载荷瘦身**（`src/server/web.rs`、`src/server/handlers.rs`、`src/server/mod.rs`、`Cargo.toml`）
   - 静态资源使用 `LazyLock` 预生成 raw / gzip / brotli 与 SHA-256 `ETag`，实现 `Accept-Encoding` 协商、`If-None-Match → 304`、`Bytes::from_static` 零拷贝。
   - API 层接入 `tower-http` `CompressionLayer`（启用 `gzip`/`br`）。
   - `GET /api/initiatives` 默认省略 `blueprint_markdown`（支持 `?include=blueprint`；单条 `GET /api/initiatives/:id` 始终返回全文）。
   - `GET /api/work-packages/:id/timeline` 与 `/initiatives/:id/timeline` 支持 `?limit=&before_id=` 分页；payload 读取使用 `serde_json::value::RawValue` 免除二次解析序列化。
   - `Cargo.toml` 增加 `[profile.release]`：`lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`。
4. **SSE 扇出、桥接与桌面端优化**（`src/server/events.rs`、`dsh-hub-bridge/lib/bridge.js`、`src/desktop/*.rs`）
   - 无 `after_id`/`Last-Event-ID` 的新 `GET /api/events` 连接默认最多回放最近 `50` 条（防止 1.35 MB 倾倒）。
   - `EventBus` 在发送时预序列化一次 JSON 存为 `Arc<str>`，避免 N 订阅者重复序列化。
   - 新增 `GET /api/sessions?status=ACTIVE`；`dsh-hub-bridge/lib/bridge.js` 在 `reconcile` 中直接复用已拉取的 `pkg`，避免 `3×N` 二次 GET。
   - `src/desktop/app.rs` & `runtime.rs`：`--start-hidden` 模式下懒加载双 WebView2（保留 `--smoke` 预建）；blur 防抖改 `runtime.spawn`；事件监控过滤关键事件并 `250 ms` 合并；Tokio `.worker_threads(2)`。

### Track C：UI/UX 统一设计系统与前端去风暴（`WP-UPG-03`）

1. **单一共享 `web/assets/tokens.css`**：
   - 确立「折纸蜂巢翠绿 `#0b7a62 / #52d1b3` + 琥珀金 `#d99b1e / #f4b942`」为全端唯一品牌色。
   - 8 级字号比例尺（`11px` 起，根除 `8–9px` 极小字）、5 档圆角（`6/8/12/16/999`）、4px 栅格、Light/Dark 双主题全量令牌（亮色 `--fg-faint: #5f7069` 对比度 `≥ 4.78:1`）。
   - 11 个 WP 状态与 5 类红线语义色全端统一表（`BLOCKED_ON_HUMAN` 红、`PAUSED` 橙琥珀、`IN_DEV` 翠绿、`GATE_CHECKING` 紫、`IN_REVIEW` 琥珀、`DONE` 绿、`HIGH_RISK` 玫红）。
   - `web/index.html`、`web/panel.html` 与 `docs/agent-hub-使用指南.html` 三端统一引用/对齐该规范与折纸蜂巢 Logo（修复重复 `id="ah-origami-bg"`、补 `panel.html` `favicon`、文档去 `Master/Slave` 改 `审阅席/交付席`）。
2. **主看板 `/` 首屏与交互重塑**：
   - `52px` 顶栏 + 可折叠 `44px` 单行 KPI Strip + `42px` 待裁决横幅（0 条时绿条，≥1 条时摘要条可展开裁决抽屉）→ `1280×840` 首屏露出 5 列看板 **`≥ 540px`**。
   - `.board` 取消死板的 `min-width: 1200px`，改自适应 `grid-template-columns: repeat(5, minmax(210px, 1fr))` 并在小屏优雅滚屏。
   - 空态渲染居中「3 步启用引导卡」（实时显示执行端探测结果、建单入口、可复制开场 Prompt）。
   - 详情抽屉改为 5 个 Tab：`概况 | 蓝图 | 时间轴 | 会话链 | 接力单`；Token 水位三段式预警（`75%` 琥珀 / `95%` 橙红 / `100%` 轮转徽标）。
   - 仅当后端返回 `recommended_action` 且匹配当前按钮时渲染「推荐」徽标；增加 `?` 术语与快捷键速查抽屉（`J/K` 切裁决单、`Enter` 聚焦推荐操作、`Esc` 关弹窗/抽屉）。
3. **悬浮小窗 `/panel` 同步与减负**：
   - 读取并写入同一 `localStorage['agent-hub-theme']`，增加主题切换按钮。
   - 概览 Tab 移除 `SSE 在线订阅` 大数字卡（移至底栏 tooltip），改为「需要关注（待裁决 + ≥75% Token 临近轮转 WP）」。
   - 支持点击跳转主窗口深链：`/?wp=<id>&tab=sessions`、`/?decision=<id>`、`/?view=harness`（主看板启动时解析 `location.search` 并自动打开对应抽屉/弹窗）。
4. **前端 SSE 增量去风暴**：
   - 修复 `app.js` 启动时重复请求 `/api/status`。
   - 监听 SSE 事件执行 250ms 防抖的**增量状态 patch**（仅在重连或检测到事件 ID 断层时回退全量刷新）。
   - 看板卡片与裁决卡按 `data-package-id` / `data-decision-id` 局部更新；`/panel` 跳过非当前可见 Tab 的 `innerHTML` 重绘，且仅在 Running Tab 可见时拉取活跃会话。

---

## 三、Agent Hub 正式蓝图草案（Blueprint Markdown — 待主人确认锁定）

```markdown
# 蓝图：Agent Hub v0.2 质量、10× 性能与 UI/UX 全面升级（REQ-UPGRADE-01）

## 目标
在不破坏既有核心契约（11 个 MCP 工具、4 个 DSH Host Tool、SQLite WAL、独立 worktree、永不自动 push）的前提下，完成三路评测发现的全部 P0/P1 缺陷修复、10× 性能架构升级，以及主看板/悬浮小窗/使用指南的统一设计系统与易用性重塑。

## 仓库与分支约定
- 目标仓库：`<repo-root>`（独立 Git 仓库）
- 基准分支：`main`
- 集成分支：`hub/REQ-UPGRADE-01`
- 临时分支：`hub-wp/REQ-UPGRADE-01/<WP-CODE>`
- **绝对红线**：严禁自动 `git push`；严禁将集成分支合入 `main`；严禁覆盖运行中的 `%LOCALAPPDATA%\Programs\agent-hub\` 或终止宿主 `agent-hub-desktop.exe`；严禁运行 `scripts/package-desktop.ps1`；严禁修改 `%LOCALAPPDATA%\agent-hub\agent-hub.db`、`~/.gemini/` 或 `<DSH_HOME>`。

## 架构硬约束
1. 业务规则与校验只允许存在 Rust HTTP API 一处；MCP / CLI / DSH 原生 Tool 保持薄适配层。
2. 保持既有 11 个 MCP 工具名、4 个 DSH Host Tool 名与主要 REST 路径向后兼容；新增接口/查询参数一律可选或向后兼容。
3. 数据库迁移（`MIGRATION_3`）必须幂等，兼容旧版 `schema_version = 2` 数据库平滑升级。
4. 零外部前端框架依赖（继续保持原生 HTML/CSS/ES2020 + `rust-embed` 内嵌单二进制）。
5. 统一 `web/assets/tokens.css` 为 `/`、`/panel` 与 `docs/agent-hub-使用指南.html` 的唯一色彩/字号/圆角事实来源。

## 可检查验收准则
- A1. **状态机零卡死**：门禁 3 连败 `REWORK_BREAKER` 经 `ACCEPT_ADVICE` 或 `DIRECTIVE` 批复后恢复到 `IN_DEV`（非 `GATE_CHECKING`），可继续 `submit` 并通过。
- A2. **Windows 引号命令**：`verify_cmd` 包含双引号（如 `node -e "process.exit(0)"`）在 Windows 实跑退出码 `0`。
- A3. **失联红线落地**：`Hub::detect_stall` 接入周期后台巡检，超过 `stall_timeout_minutes` 无心跳自动转 `BLOCKED_ON_HUMAN` + `EXECUTION_ANOMALY`。
- A4. **并行 diff 准确**：兄弟工作包合入集成分支后，其余并行包 `diff_stat`/`diff_preview` 不含兄弟包反向删除行。
- A5. **Harness 容错 & 单需求急停**：任一执行端配置不可读时 `GET /api/harness/status` 仍返回 `200` 且其他 3 端正常；`POST /api/initiatives/:id/pause` 与 `/resume` 生效。
- A6. **DB 与接口 10× 性能**：`10` 需求/`150` WP/`3,000` 事件基准下，`GET /api/work-packages` 仅 ≤ 2 条 SQL 查询、`GET /api/decisions` 仅 1 条 SQL 查询、`EXPLAIN QUERY PLAN` 无 `SCAN decisions` 与无 `TEMP B-TREE FOR GROUP BY`；实测吞吐较基线 `232 RPS` 提升 ≥ 8–10×。
- A7. **锁解耦与异步门禁**：全局 `git_permit` 替换为按 `repo_path` 锁且在 `verify_cmd` 前释放；2s 门禁运行期间，无关工作包 `claim` 不再发生 `+2s` 阻塞；单 WP 纯 git 开销较 `~3.97 s` 显著下降（目标 ≤ 600 ms）。
- A8. **传输与 SSE 去风暴**：静态资源支持 `gzip`/`br` 与 `ETag` `304`；无游标 `GET /api/events` 默认 ≤ 50 条回放；`GET /api/initiatives` 默认不含 `blueprint_markdown`；前端 SSE 突发事件走防抖增量更新且不重绘隐藏 Tab；`dsh-hub-bridge` 26+ 测试全绿且不重复 GET `pkg`。
- A9. **UI 风格与对比度统一**：`web/assets/tokens.css` 统一 `/`、`/panel` 与 `docs/agent-hub-使用指南.html`；11 个 WP 状态与 5 类红线跨端色彩 100% 一致；无 `8–9px` 极小字；亮色 `--fg-faint` 对比度 ≥ 4.5:1；无硬编码「推荐」徽标；`index.html` 无重复 SVG ID；`panel.html` 含 `favicon`、主题同步与深链跳转。
- A10. **首屏与可用性**：`1280×840` 下即使存在 2 条 OPEN 裁决单，主看板 5 列仍首屏露出 ≥ 500px；空态有 3 步引导卡；Token 水位具备 `75%/95%/100%` 三段预警；详情抽屉支持 Tab 导航；`REWORK_BREAKER` 默文案全中文。
- A11. **可配置阈值与文档一致**：8 项 `HubConfig` 阈值支持运行期配置；`architect_rotate_hint_rounds` 输出计数与提醒标识；`SKILL.md` 说明 `work_packages.code` 全局唯一；`hub_escalate` 描述修正。
- A12. **全量测试通过**：Rust `cargo test` 全绿（新增对应回归测试）且 `dsh-hub-bridge` `node --test` 全绿；`hub/REQ-UPGRADE-01` 收口后临时 worktree 与 `hub-wp/` 分支 0 残留。

## 明确非目标（Non-Goals）
- 不引入 React/Vue/Tailwind/npm 构建链（保持原生零构建）。
- 不接入企微/QQ 通知推送（留待 v2 `Notifier`）。
- 不修改 DSH 核心安装包（`app.asar`）或 profile 配置。
- 不自动打包覆盖宿主正在运行的 `agent-hub-desktop.exe`（由主人最终验收后手动执行 `package-desktop.ps1`）。
```

---

## 四、5 包 WBS DAG 拆解与逐包派发规格

```text
  Phase 1                Phase 2 (可并行, max_concurrency=2)        Phase 3               Phase 4
┌───────────┐          ┌───────────────────┐                     ┌───────────┐         ┌───────────┐
│ WP-UPG-01 │─────────▶│ WP-UPG-02         │────────────────────▶│ WP-UPG-04 │────────▶│ WP-UPG-05 │
│ 核心止血   │          │ SQLite/锁解耦/    │                     │ SSE/桥接/ │         │ 配置化/   │
│ 与规则修复 │          │ 异步Git/压缩缓存  │                     │ 懒WebView2│         │ 复测/文档 │
└─────┬─────┘          └───────────────────┘                     └─────▲─────┘         └───────────┘
      │                ┌───────────────────┐                           │
      └───────────────▶│ WP-UPG-03         │───────────────────────────┘
                       │ tokens.css/UI重塑 │
                       │ 首屏/前端去风暴   │
                       └───────────────────┘
```

> **自我托管安全规则**：因当前运行中的旧版 `agent-hub.exe` 仍存在 Windows `verify_cmd` 双引号转义 Bug，**全部 5 个工作包的 `verify_cmd` 刻意不含任何双引号**；所有编码全部使用带需求前缀的全局唯一编码 `WP-UPG-01` ~ `WP-UPG-05`；`WP-UPG-02`（纯 Rust 后端）与 `WP-UPG-03`（纯 Web/文档前端）无文件交集，可安全并行。

| 编码 | 标题 | 依赖 | 高风险 | `verify_cmd`（无双引号） | 核心 `scope` | 核心 `non_goals` |
|---|---|---|---|---|---|---|
| **`WP-UPG-01`** | 核心规则止血：状态机卡死、Windows 引号、三点 diff、看门狗、Harness 容错与单需求急停 | 无 | `false` | `cargo test` | `src/hub/decisions.rs`、`src/hub/delivery.rs`、`src/hub/control.rs`、`src/hub/initiatives.rs`、`src/git_ops/local.rs`、`src/server/harness.rs`、`src/server/handlers.rs`、`src/server/mod.rs`、`src/server/state.rs`、`src/db.rs`（仅加 `recommended_action` 可空列迁移）、对应 `tests/` | 不改 `web/` 前端；不做 SQLite 连接池/N+1/锁解耦（留 `WP-UPG-02`）；不改 `dsh-hub-bridge/`；不跑 `package-desktop.ps1`。 |
| **`WP-UPG-02`** | 后端 10× 性能引擎：N+1 清零、读写连接池、仓库级异步锁、无盘合入与压缩缓存 | `WP-UPG-01` | `false` | `cargo test` | `Cargo.toml`、`src/db.rs`、`src/hub/wbs.rs`、`src/hub/mod.rs`、`src/hub/decisions.rs`、`src/hub/delivery.rs`、`src/hub/initiatives.rs`、`src/server/state.rs`、`src/server/operations.rs`、`src/server/web.rs`、`src/server/handlers.rs`、`src/server/mod.rs`、`src/git_ops/local.rs`、对应 `tests/` | 不改 `web/` 前端（保持 `/api/initiatives` 可选 `?include=blueprint`，兼容现前端）；不改 `src/desktop/` 与 `dsh-hub-bridge/`；不跑 `package-desktop.ps1`。 |
| **`WP-UPG-03`** | 统一设计系统与易用性重塑：tokens.css、首屏压缩、假推荐移除、三端对齐与前端 SSE 去风暴 | `WP-UPG-01` | `false` | `cargo test --test web_assets` | `web/assets/tokens.css`（新）、`web/assets/app.css`、`web/assets/panel.css`、`web/assets/app.js`、`web/assets/panel.js`、`web/index.html`、`web/panel.html`、`docs/agent-hub-使用指南.html`、`tests/web_assets.rs` | 不改 `src/` 后端逻辑；不改 `dsh-hub-bridge/`；不引入 npm/框架依赖；不跑 `package-desktop.ps1`。 |
| **`WP-UPG-04`** | 流控与桌面端收尾：SSE 预序列化与回放封顶、Active Sessions 接口、桥接去 N+1 与 WebView2 懒加载 | `WP-UPG-02`, `WP-UPG-03` | `false` | `cargo test && node --test dsh-hub-bridge/test/*.test.js` | `src/server/events.rs`、`src/server/handlers.rs`、`src/server/mod.rs`、`src/server/state.rs`、`src/desktop/app.rs`、`src/desktop/runtime.rs`、`dsh-hub-bridge/lib/bridge.js`、`dsh-hub-bridge/test/`、对应 Rust 测试 | 不跑 `package-desktop.ps1`；不改 `web/assets/tokens.css`；不触碰宿主 DSH profile。 |
| **`WP-UPG-05`** | 配置化收尾与基准验收：8 项阈值配置、审阅轮数提醒、Skill/文档对齐与性能回归记录 | `WP-UPG-04` | `false` | `cargo test && node --test dsh-hub-bridge/test/*.test.js` | `src/config.rs`、`src/cli/mod.rs`、`src/server/state.rs`、`src/server/handlers.rs`、`src/hub/delivery.rs`、`skills/hub-architect/SKILL.md`、`dsh-hub-bridge/lib/tools.js`、`docs/SPEC.md`、`docs/UPGRADE-BENCHMARK-AFTER.md`（新） | 不跑 `package-desktop.ps1`；不改核心 UI 布局与 git 引擎。 |

*(注：`WP-UPG-04` 与 `WP-UPG-05` 的 `verify_cmd` 如需确认 Windows `cmd /C` 对 `&&` 支持——`cmd` 原生支持 `&&` 且无双引号，安全可用。)*

---

## 五、狗食（Dogfooding）执行前置清单（3 项待主人拍板）

1. **前置决策 1 — Git 仓库基线（首个真实狗食发现！）**
   - 现状：若 `agent-hub` 放在另一个仓库内作为未跟踪子目录，直接基于父仓建 worktree 会得到不含 `agent-hub/` 的空目录。
   - **选项 A（强烈推荐）**：将 `agent-hub` 初始化为独立 Git 仓库（`git init -b main` 并提交基线），worktree 轻快且不干扰父仓改动。
   - **选项 B**：将 `agent-hub/` 提交至父仓分支作为基线（worktree 会检出整个父仓，体积较大）。
2. **前置决策 2 — 蓝图与派发范围确认**
   - **选项 A**：一次确认全部 5 个工作包（`WP-UPG-01` ~ `WP-UPG-05`，`max_concurrency = 2`），由 Agent Hub 全自动串并行推进。
   - **选项 B**：先只派发 Phase 1–2 的 `WP-UPG-01` 与 `WP-UPG-02`（先修 Bug + 后端 10× 性能），验收后再追加 UI 包。
3. **前置决策 3 — 三端启动与审阅席通道**
   - 现状：`7788` 端口未监听，DSH Desktop 未启动，当前 Antigravity 会话尚未挂载 `agent-hub` MCP。
   - 请启动 `agent-hub-desktop.exe`（或授权我拉起）与 DSH Desktop（确认 `dsh-hub-bridge` SSE 在线），并选择审阅席接入方式：
     - **选项 A**：我直接在当前会话通过 `http://127.0.0.1:7788/api/*` + 后台 `agent-hub.exe wait` 履职（100% 等价于 MCP 薄代理，无需重启会话）。
     - **选项 B**：你在 Antigravity 重连 `agent-hub` MCP 后，新开/续接会话使用 11 个 `hub_*` 工具。

### 派发就绪载荷
- 已在 Scratch 备好完整 JSON 载荷：`<scratch-dir>/architect-upgrade-payload.json`。
- 主人拍板上述 3 项后，我将严格按 `hub-architect` Skill 执行：`创建 REQ-UPGRADE-01 → 原子创建 WP-UPG-01..05 → 锁定蓝图 → 后台挂起 agent-hub wait（0 Token 休眠）→ 逐包审阅与 approve 合入 → 全部 DONE 后全局复核收口`，并在全程真实记录 Agent Hub 自身暴露的新问题。
