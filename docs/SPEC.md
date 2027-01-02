# Agent Hub 全局规格说明（SPEC）

> 语境词汇见 [GLOSSARY.md](../GLOSSARY.md)。关键架构取舍见 [ADR 0001](./adr/0001-rust-single-binary-and-dual-tool-surface.md)、[ADR 0002](./adr/0002-worktree-isolation-and-mechanical-gate.md)、[ADR 0003](./adr/0003-event-driven-wakeup-and-400k-handoff-rotation.md)。

## Problem Statement

当前用户同时使用两类不同成本与能力的**执行端**推进研发：高阶推理模型（如 Antigravity 中的 Gemini）额度宝贵，适合做需求澄清、架构设计、拆解与审阅；中低阶模型（如 DSH 中的 `deepseek-flash`）性价比极高，且用户已把 DSH 配置为具备完整 MCP、Skills 与子 Agent 派发能力的「编码主管」。

痛点在于中间必须靠**主人亲自充当消息总线**：反复把架构指令搬运给 DSH、等完成后把 diff 与结果搬回审阅席，遇到打回再人工往返多轮。同时用户明确拒绝以下几种走偏的解法：

- 不愿把某个**执行端**永久绑死成「高阶」或「低阶」，未来模型迭代时希望自由替换**席位**背后的**执行端**；
- 不愿用无会话痕迹的裸 CLI 取代桌面端工作流，希望**交付席**产生的每一次原生会话都留在桌面端里实时可见、可随时点开审阅；
- 不愿用定时轮询 LLM 的方式白烧高阶额度，也不愿让单个长程**工作包**在无限续推中撞上上下文压缩或失智错乱；
- 当**需求单**拆出无依赖的并行**工作包**时，需要真正的物理隔离与收口清理，不能互相覆盖或留下满地临时目录。

## Solution

构建一个名为 `agent-hub` 的本地研发协同中台（Rust 单二进制 + SQLite WAL + 内嵌 Web 看板 + 本地 Worker 托管器），配合四套纯代码桥接（`dsh-hub-bridge` / `pi-hub-bridge` / `codex-hub-bridge` / `claude-hub-bridge`）与两份通用角色 Skill（`hub-architect` / `hub-tech-lead`），将研发协作收敛为**「人只在起点定蓝图、红线点拍板、终点做验收」**的闭环：

1. **席位与执行端解耦**：中台只识别**审阅席**与**交付席**两个**席位**以及统一的**工作包**协议，不绑定具体工具。
2. **WBS 并行与物理隔离**：**需求单**按有向无环依赖图（DAG）拆解为**工作包**；无依赖工作包在并发上限内并行派发，各自独占独立 `git worktree`；前置依赖通过**审阅席**验收且合入**集成分支**后才解锁下游；单包合入即删临时 worktree 与分支，收口时兜底清零。
3. **交工前置机械门禁**：**交付席**交工时由 Rust 中台先做确定性核验（干净提交、真实 diff 统计、`verify_cmd` 通过），低级失败直接退回自修，0 高阶 Token 浪费。
4. **零 Token 事件唤醒**：**审阅席**通过后台阻塞命令 `agent-hub wait` 监听 SSE；**交付席**由对应桥接监听 SSE 并自动抢单——DSH Desktop 由 `dsh-hub-bridge` 插件原生创建/续推桌面可见会话，Pi Agent / Codex CLI / Claude Code 由各自桥接 Worker 托管 CLI 会话（内嵌桌面端由本地 Worker 托管器随席位自动拉起并保活），等待期均不消耗模型 Token。
5. **交工边界主动轮转（统一水位）**：每次**推进轮**交工时由 DSH 插件读取**统一配置**的水位阈值（`handoff_token_threshold` 默认 `400,000 tokens`、`handoff_round_threshold` 默认 `3` 个**推进轮**），达到即在 DSH `550,464` 自动压缩线之前主动生成**接力单**并归档旧会话，下一轮自动拉起新会话接力并完整记录进**会话链**。阈值通过 `GET/PATCH /api/config` 持久化到 `hub_control` 并即时刷新运行中的 `HubConfig`，`should_rotate` 与 DSH 设置页共用同一事实来源，不再出现 400,000 与 600,000 两套阈值。
6. **两级裁决与权限硬隔离**：纯技术/环境故障（门禁连败、合入冲突、执行异常/超时）先由**审阅席**在每工作包预算内（`max_architect_interventions` 默认 `2`）自主处置；审阅 3 次打回、DSH 弹窗阻塞、蓝图越界、高风险以及超出预算的技术项永远直达**主人**。`ARCHITECT` 层级裁决只能由 `hub_handle_technical_decision` 处置或原地升级；`POST /api/decisions/:id/resolve` 是主人路由，硬拒绝 `X-Agent-Hub-Client: mcp-architect`（403）。
7. **双席 Token 账本**：持久化精确 4 桶 Token（`input / output / cache_read / cache_write`）与峰值上下文，按需求单 → 工作包 → 席位（审阅席 / 交付席）→ 模型拆分，明确区分「累计消耗」与「当前上下文水位」；交付席由桥接精确折叠上报，审阅席通过只读解析 Antigravity transcript 同步，找不到日志时标记 `collected: false`。
8. **可控红线与急停**：5 类人工介入红线自动冻结**工作包**并生成结构化**裁决单**；主人层级裁决置顶在「待主人拍板」，以「人话视图」展示发生了什么 / 影响范围 / 为什么需要你拍板与选项后果，`raw_evidence` 默认折叠；审阅席处置中的在下方折叠区，托盘仅在 `open_human > 0` 时亮红点。任意时刻支持单包或全局一键急停。
9. **本地 Worker 托管器（v0.6.0）**：Rust `src/runner/` 随内嵌桌面端生命周期运行，按交付席池 `tech_leads` 自动拉起并保活 Pi Agent / Codex CLI / Claude Code 的桥接 Worker；状态机、失败退避与熔断、环形日志、跨平台进程树回收（Windows Job Object / macOS Unix 进程组 + stdin 生命线）与 macOS GUI PATH 补全统一由服务端负责。`--smoke` 禁用托管器、不拉起外部 Worker。

## User Stories

### 主人（人类）

1. 作为主人，我希望在**审阅席**桌面端聊透需求并确认原型后，只需一句话就将**需求单**、**蓝图**与 WBS 依赖图挂上看板启动自动推进，以便摆脱后续人肉搬运。
2. 作为主人，我希望能在本地 Web 看板直接手动录入**需求单**和**工作包**，以便有时不经聊天也能直接派发任务。
3. 作为主人，我希望在看板上按状态列一眼看清每个**需求单**下所有**工作包**的当前阶段、依赖解锁情况、并发运行数与**推进轮**计数，以便随时掌握全局进度。
4. 作为主人，我希望在**工作包**详情页看到只读**蓝图**、完整时间轴（派单、**交工单**、审阅裁定、批示）以及**会话链**（含每一任会话 ID、状态、Token 水位与**接力单**），以便随时切回 DSH 桌面端打开原会话审阅完整思考与工具调用过程。
5. 作为主人，我希望所有需要我拍板的事项都以结构化**裁决单**置顶在「待主人拍板」（展示人话视图：发生了什么 / 影响范围 / 为什么需要你拍板 / 选项后果，写清备选方案与**审阅席**建议，原始证据折叠），审阅席正在处置的技术项收在下方折叠区，以便我花十几秒做出批复并立刻恢复流水线。
6. 作为主人，我希望批复**裁决单**时能选择不同动作（采纳方案、补充批示、更新**蓝图**、放行高风险变更、重置重试计数继续推进，或取消该**工作包**），以便灵活处理各种意外分叉。
7. 作为主人，我希望随时在看板一键触发单个**工作包**或全局的急停暂停（`PAUSED`）并在排查后恢复，以便在发现方向偏离时立刻止损。
8. 作为主人，我希望在**需求单**全部**工作包**完成或被主动取消后，系统完成收口并保证临时 worktree 与临时分支 0 残留，以便本地仓库长期整洁。
9. 作为主人，我希望未来可以把任意**席位**切换给另一款更强的**执行端**而无需修改 `agent-hub` 核心逻辑，以便不被单一厂商或客户端锁定。
10. 作为主人，我希望当某个**执行端**不支持自动唤醒（例如纯官方 ChatGPT 桌面/网页端）时，仍可将其用于前期**蓝图**讨论或人工二审，而不阻塞自动化主流程。

### 审阅席（Architect）

11. 作为**审阅席**，我希望通过统一接口创建**需求单**、锁定**蓝图**、批量提交带依赖关系的**工作包**（自动校验 DAG 无环），以便快速发起可并行推进的研发计划。
12. 作为**审阅席**，我希望启动后台阻塞命令 `agent-hub wait` 进入 0 Token 休眠，只在有**交工单**到达或触发需介入事件时被秒级唤醒，以便最大限度节省高阶额度。
13. 作为**审阅席**，我希望被唤醒时只收到精简的**交工单**（摘要、真实变更统计、验证结果、疑问清单），而不是冗长的终端过程日志，以便保持高阶判断力与上下文预算。
14. 作为**审阅席**，我希望审阅通过后调用裁定接口，由中台自动尝试合入**集成分支**、清理临时 worktree 并在前置依赖全满足时自动解锁下游**工作包**，以便无需手动编排顺序。
15. 作为**审阅席**，我希望审阅发现偏差时能提交结构化打回意见开启下一**推进轮**，由中台自动通知**交付席**续推或接力，以便持续纠偏直至达标。
16. 作为**审阅席**，我希望在发现**蓝图**缺口或高风险敏感改动时能主动发起**裁决单**并暂停对应**工作包**，以便绝不越权替主人拍板。
17. 作为**审阅席**，我希望当中台累计审阅裁定达到提醒阈值（约 10 轮）时在 review 响应与状态快照中收到换班提示（`architect_review_count` / `architect_rotate_hint`），因为全部状态都在中台中，新会话读同一**需求单**并重新挂起 `agent-hub wait` 就能继续。

### 交付席（Lead）

18. 作为**交付席**，我希望就绪的**工作包**能被桥接插件自动领取并在独立 `git worktree` 中以原生桌面会话启动（完整继承 MCP、Skills 与子 Agent 派发能力，且拥有清晰 UI 标题并归属对应 workspace），以便像人类直接指派一样完整履行编码主管职责。
19. 作为**交付席**，我希望通过绑定真实会话身份的原生工具读取当前**工作包**详情、只读**蓝图**、最新**接力单**与历史审阅意见，以便精准掌握上下文而不越界改动**蓝图**。
20. 作为**交付席**，我希望完成实现并提交代码后调用交工工具提交**交工单**，由中台自动执行确定性机械门禁校验；若未通过则返回具体失败原因供我原地自修，以便快速消灭编译/单测低级错误。
21. 作为**交付席**，我希望同一**工作包**收到打回意见或解冲突请求时，若当前会话仍活跃则直接通过 `followup` 在原会话续推（运行中自动排队），以便保留刚刚建立的代码上下文。
22. 作为**交付席**，我希望在交工边界检测到上下文达到 `400,000 tokens` 或本会话已推进满 `3` 轮时，被提示趁清醒输出结构化**接力单**并归档当前会话，下一轮自动由新会话带着**接力单**接力，以便长程任务绝不因上下文膨胀或自动压缩失真而跑偏。
23. 作为**交付席**，我希望在遇到无法自行消化的需求歧义或外部阻碍时，能主动调用升级工具生成**裁决单**并挂起等待主人指示，以便不盲目猜需求或陷入死循环。

### 系统与看门狗

24. 作为系统，我希望在**工作包**通过审阅后合入**集成分支**遇到 Git 冲突时，先自动把冲突信息退回**交付席**尝试解决 3 轮（默认 `max_conflict_retries=3`），仍失败再生成**裁决单**交主人处理，以便既提高高并发下的自愈率又防止无限卡死。
25. 作为系统，我希望在**交付席**会话出现异常报错（`turn/end (error)` / `agent/error`）、挂起等待人工输入（`pendingInput` 含 `approval` 或 `question`）或单轮超过 `25` 分钟无进展时，自动生成**裁决单**并标注明确原因，以便绝不悄无声息地死锁。
26. 作为系统，我希望在**交付席**同一**工作包**连续机械门禁失败满 `3` 次或被**审阅席**打回满 `3` 轮时自动熔断并生成**裁决单**，以便杜绝死循环消耗额度。
27. 作为系统，我希望严格拒绝任何对**蓝图**的未经主人裁定修改，拒绝绕过依赖解锁或突破 `max_concurrency` 上限的派发，以便确保全局不变量不被任意**执行端**破坏。
28. 作为**审阅席**，我希望在收到 `ARCHITECT` 层级技术裁决时能用 `hub_handle_technical_decision` 给指引重试或附带人话摘要原地升级主人，且不能越权处理 `HUMAN` 层级项，以便技术问题快速自愈、主人只在真正需要拍板时被打扰。
29. 作为**主人**，我希望在需求单、工作包和席位维度看到准确的 4 桶 Token 累计消耗、缓存命中率、峰值上下文与需求级公共开销，并能在收口前同步审阅席 Token，以便区分「累计消耗」与「当前上下文水位」并掌握真实成本。
30. 作为**交付席**，我希望最新裁决指令置顶出现在任务消息顶部并优先于旧意见执行，且桥接不会在阻塞态误触发轮转或吞掉 `decision_resolved`，以便裁决真正生效、推进不撞车。
31. 作为**主人**，我希望在「执行端装配」里把 Pi Agent / Codex CLI / Claude Code 勾进交付席池后，服务端自动静默拉起对应桥接 Worker 并保活，退出或取消勾选时回收整个进程树，以便不必手工开终端跑 Worker。
32. 作为**主人**，我希望在 Pi / Codex / Claude 行内看到托管状态徽标、模型 / 思考深度 / 权限档位、暂停恢复、重启与最近 100 行托管日志，以便异常时不用翻终端就能定位。
33. 作为**主人**，我希望看板顶栏与悬浮窗实时显示 DSH / Pi / Codex / Claude 四端桥接在线情况，且主看板按已勾选交付席或在线端紧凑展示，以便一眼判断哪一端没连上。

## Implementation Decisions

### 1. 系统模块划分

- **`agent-hub`（Rust 单二进制 + SQLite WAL）**：
  - **Domain & Scheduler 内核**：维护**需求单**、**蓝图**只读守卫、**工作包**状态机、WBS DAG 无环校验、依赖解锁与并发槽位调度（默认 `max_concurrency = 3`）、5 条**裁决单**红线判定、按 `ARCHITECT` / `HUMAN` 两级路由与干预预算计数，以及双席 Token 账本聚合与审阅席日志采集。
  - **Persistence 层**：SQLite（开启 WAL 模式与外键约束，schema v6），单文件零外部运维依赖；持久化运行期阈值、两级裁决元数据、`token_usage_ledger`（含 `harness` 维度）、`work_packages.claimed_harness` 认领归属与 `seats` 执行池偏好。
  - **Git & Gate 执行器**：基于本机 `git` 管理**集成分支**、每**工作包**独立 `git worktree` 创建/合入/冲突检测/两级清理，以及交工前置机械门禁（干净工作区 + 新 commit + 真实 `git diff --stat` + 实跑 `verify_cmd`）。
  - **HTTP + SSE 服务与内嵌 Web 看板**：仅绑定 `127.0.0.1`（默认端口配置化）；提供完整 REST API、SSE 事件流（含 `Last-Event-ID` 断点续传或启动全量状态对账），并将轻量单页看板静态资源编译嵌入二进制。
  - **MCP Server（stdio）**：薄代理本地 HTTP API，供 Antigravity 等外部**执行端**挂载使用。
  - **本地 Worker 托管器（`src/runner/`）**：`RUNNER_IDS = [pi_agent, codex_cli, claude_code]`（DSH Desktop 由自身插件运行，不在托管范围）；`registry.rs` 解析各 CLI 与桥接 Worker 候选路径，`supervisor.rs` 串行状态机（启动 / 停止 / 退避 / 熔断 / 重启 / 暂停恢复 / 平滑重配），`child.rs` 负责跨平台进程树与 stdin 生命线，`logbuf.rs` 保留最近 100 行 stdout / stderr，`path.rs` 生成托管 Worker 的有效 PATH。默认退避 `2s → 5s → 15s`、连续失败 5 次熔断 `crashed`、`SIGTERM` 后宽限 5 秒升级 `SIGKILL`。仅内嵌桌面端（非 `--smoke`）调用 `AppState::start_runners()` 启用；`Drop` / 退出时发送 `Shutdown` 停止全部 Worker 并回收进程树。
  - **CLI 入口**：提供 `serve`、`mcp`、`wait`、`status`、`pause`、`resume`、`cleanup` 子命令。
  - **`Notifier` 扩展接口**：预留可插拔 Trait，v1 提供空实现（仅落日志与看板），为 v2 接入企微/QQ 通知预留稳定接缝。
- **`dsh-hub-bridge`（DSH Cordis Host 插件）**：
  - 纯代码常驻监听 `agent-hub` SSE 事件流，调度原生 DSH 会话创建、续推、交工边界水位检测与**接力单**轮转、生命周期/阻塞看门狗，并向 DSH 注册原生 Host Tool 供会话内 Agent 调用。运行期共 17 个文件（含 `lib/usage.js`），零外部 npm 运行时依赖。
  - 精确 4 桶 Token 折叠上报（按 `(turn, step)` 去重替换，`POST /api/usage/report`）；阻塞态（`BLOCKED_ON_HUMAN` / `PAUSED` / `DONE` / `CANCELLED`）禁止触发水位轮转；`#runExclusive(workPackageId)` 串行化 `hub_submit` 与 SSE 触发；最新 `decision_resolved` 的非空 `comment` 在任务消息顶部高亮为「【最新裁决指令（必须优先执行）】」。
- **`pi-hub-bridge`（Pi Agent 1.12+ 交付席桥接包）**：
  - 零外部 npm 依赖，仅用 Node 24 内置模块；运行期共 10 个文件（`index.js`、`worker.mjs`、`package.json`、`README.md` 与 6 个 `lib/*.js`），`test/` 与 `test-kit/` 不进入嵌入式资产与安装包。
  - **Pi Extension（`index.js`）**：仅当环境变量 `AGENT_HUB_WORK_PACKAGE_ID` 存在且为正整数时激活托管交付模式，注册 4 个原生工具 `hub_get_context / hub_submit / hub_save_handoff / hub_escalate`、注入无人值守系统约束，并在 `turn_end` 把 `event.message.usage` 折叠为精确 4 桶（`harness: "pi_agent"`、`seat: "lead"`、`source: "exact_events"`）上报 `POST /api/usage/report`。普通交互式 `pi` 会话保持静默，仅保留 `/hub` 查询命令。
  - **SSE/RPC Worker（`worker.mjs`）**：连接 `GET /api/events?client=pi_bridge`，抢单前读取 `/api/harness/status` 并要求 `seats.tech_leads` 包含 `pi_agent`；只对 `READY_FOR_DEV` 且 `claimed_harness` 为空或 `pi_agent` 的工作包调用 `POST /api/work-packages/:id/claim`（请求体 `{"harness":"pi_agent"}`）。在绑定 worktree 内启动 `pi --mode rpc`，处理续推、最新裁决指令置顶、水位轮转接力与 DONE/CANCELLED 优雅退出；Windows 上自动解析 `pi.cmd`/`pi.exe` 或回退 `cmd.exe /d /s /c pi ...`。
- **`codex-hub-bridge`（Codex Desktop / CLI 交付席桥接包）**：
  - 零外部 npm 依赖，仅用 Node 24 内置模块；运行期共 9 个文件（`package.json`、`README.md`、`worker.mjs` 与 6 个 `lib/*.js`：`config / http / sse / messages / codex-runner / usage`），`test/` 与 `test-kit/` 不进入嵌入式资产与安装包；内嵌为 `EmbeddedCodexBridge`，交付席装配释放到 `<local_appdata>/agent-hub/codex-hub-bridge/`。
  - **SSE/执行 Worker（`worker.mjs`）**：连接 `GET /api/events?client=codex_bridge`，抢单前要求 `seats.tech_leads` 包含 `codex_cli`；只认领 `READY_FOR_DEV` 且 `claimed_harness` 为空或 `codex_cli` 的工作包，写入 `{"harness":"codex_cli"}`；会话链登记 `harness: "codex"`、`seat: "lead"`，Token 账本上报 `harness: "codex_cli"`、`source: "exact_events"`。在 worktree 内首跑 `codex exec --json --cd <worktree> ... -`，续推 `codex exec resume <thread_id> --json ... -`；从 `thread.started.thread_id` 记录 thread id 到用户临时数据目录 `agent-hub-codex-bridge/threads.json`，从 `turn.completed.usage` 提取 4 桶（`non_cached_input = max(0, input_tokens - cached_input_tokens)` → `input_tokens`；`cached_input_tokens` → `cache_read_tokens`；`cache_write_input_tokens` → `cache_write_tokens`；`output_tokens` → `output_tokens`，`reasoning_output_tokens` 已含其中不重复加）。
  - **协议**：绝不传 `--ignore-user-config`，保留用户 `config.toml` 的模型与 `model_providers`；固定 `-c approval_policy="never"`、`-c sandbox_mode="<mode>"`（默认 `workspace-write`，可切 `read-only` / `danger-full-access`）、`-c mcp_servers.agent-hub.command/args` 指向 `agent-hub mcp --role lead --work-package-id <wpId> --session-id <sid> --url <hubUrl>`；Prompt 写入 stdin 后立即关闭（`-` 读取）；支持最新裁决置顶、`gate_failed` 回声抑制、水位轮转、DONE / CANCELLED 优雅退出与托管模式 stdin EOF 自退。
- **`claude-hub-bridge`（Claude Code 交付席桥接包）**：
  - 零外部 npm 依赖，仅用 Node 24 内置模块；运行期共 9 个文件（`package.json`、`README.md`、`worker.mjs` 与 6 个 `lib/*.js`：`config / http / sse / messages / claude-runner / usage`），`test/` 与 `test-kit/` 不进入嵌入式资产与安装包；内嵌为 `EmbeddedClaudeBridge`，交付席装配释放到 `<local_appdata>/agent-hub/claude-hub-bridge/`。
  - **SSE/执行 Worker（`worker.mjs`）**：连接 `GET /api/events?client=claude_bridge`，抢单前要求 `seats.tech_leads` 包含 `claude_code`；只认领 `READY_FOR_DEV` 且 `claimed_harness` 为空或 `claude_code` 的工作包，写入 `{"harness":"claude_code"}`；会话链登记 `harness: "claude"`、`seat: "lead"`，Token 账本上报 `harness: "claude_code"`、`source: "exact_events"`。每工作包/会话生成只含单包绑定 `agent-hub mcp --role lead ...` 的临时 MCP JSON（系统临时目录，退出即删，不写 worktree），执行 `claude -p --output-format stream-json --verbose --strict-mcp-config --mcp-config <tmp> --permission-mode <mode> --disallowedTools AskUserQuestion --append-system-prompt <无人值守约束>`；Prompt 写入 `child.stdin` 后立即 `end`；续推带 `--resume <claude_session_id>`（从 `system` / `init` 事件提取并持久化到临时目录 `agent-hub-claude-bridge/sessions.json`）。
  - **权限与 Token**：`--permission-mode` 默认 `bypassPermissions`，可切 `acceptEdits` / `auto` / `dontAsk`；忽略可能全 0 的 `assistant.message.usage`，只从 `type: "result"` 的 `result.modelUsage` 取跨 `--resume` 累计 4 桶（`inputTokens` → `input_tokens`、`outputTokens` → `output_tokens`（已含 `thinkingTokens`，不重复加）、`cacheReadInputTokens` → `cache_read_tokens`、`cacheCreationInputTokens` → `cache_write_tokens`），每次 result 以最新累计快照幂等上报 `/api/usage/report`；`modelUsage` 缺失时降级用 `result.usage` 累加。支持最新裁决置顶、水位轮转、DONE / CANCELLED 与 stdin 生命线自退。
- **通用角色 Skills**：
  - `hub-architect`（约束**审阅席**的蓝图锁定、契约先行与高并发拆单规范（WBS 并行度自检 `RootCount` / `Waves`、默认并行只加真阻塞边 / 优先垂直切片 / 公共强前置极薄化 / 消灭无扇出的 1→1 串行链 4 条高并发铁律）、`agent-hub wait --until BLOCKED_ON_ARCHITECT` 用法、精简证据审阅、两级技术裁决与 `hub_handle_technical_decision`、禁止直调 `/api/decisions/:id/resolve`、10 轮换班提示与收口前同步审阅席 Token）；
  - `hub-tech-lead`（约束**交付席**的上下文读取、置顶裁决指令优先执行、只读蓝图红线、机械门禁自修、交工与**接力单**模板、高并发下退回解冲突先 `git merge <integration>` 同步最新集成分支再重跑 `verify_cmd` 绿后提交、统一水位阈值、子代理委派指引与 DSH / Pi Agent / Codex / Claude Code 四端交付席兼容说明）。

### 2. 工作包状态机

```text
  [DRAFT] ──锁定并进入调度──▶ ┌─有未合入依赖─▶ [BLOCKED_BY_DEP] ──依赖全部合入─┐
                              └─无未合入依赖─▶ [READY_FOR_DEV] ◀───────────────┘
                                                     │
                                             交付席认领 (≤并发上限)
                                                     ▼
                                                 [IN_DEV] ◀──┐
                                                     │       │ 机械门禁失败 (<3次)
                                                 交付席提交   │ 或 审阅打回 (<3轮)
                                                     ▼       │ 或 冲突自解 (3轮)
                                              [GATE_CHECKING]│
                                                │ 通过       │
                                                ▼            │
                                              [IN_REVIEW] ───┘
                                                │ 通过
                                                ▼
                                              [MERGING] ──冲突(≤3轮)──▶ [IN_DEV]
                                                │ 合入成功 + 即时清理worktree
                                                ▼
                                              [DONE]

  旁支状态：
  · 触发 5 条红线任一 ──▶ [BLOCKED_ON_HUMAN] (绑定待批 Decision；按触发来源路由到 ARCHITECT 或 HUMAN。ARCHITECT 由审阅席用 hub_handle_technical_decision 重试或升级；HUMAN 由主人批复；处置后按动作回到对应状态)
  · 主人急停         ──▶ [PAUSED] (冻结自动派发/唤醒/流转，恢复后回到暂停前状态)
  · 主人取消         ──▶ [CANCELLED] (清理对应 worktree 与临时分支)
```

### 3. 核心逻辑数据模型

- **`initiatives`（需求单）**：唯一编码（如 `REQ-001`）、标题、目标仓库绝对路径、基准分支、**集成分支**名（`hub/<req-id>`）、**蓝图** Markdown 正文与版本号、全局状态（`ACTIVE / PAUSED / COMPLETED / CANCELLED`）、并发上限、创建时间与更新时间。
- **`work_packages`（工作包）**：**全局唯一**编码（`code` 在整个库范围内 `UNIQUE`，不是需求单内唯一；推荐带需求单前缀如 `WP-UPG-01`，与任一已有工作包重复（含跨需求单）返回 `409`）、所属**需求单**、标题、目标描述、改动边界 `scope`、禁止触碰项 `non_goals`、验收命令 `verify_cmd`、是否标记高风险、当前状态、暂停前状态、当前**推进轮** `review_round`、机械门禁连续失败次数 `gate_failures`、合入冲突已重试次数 `conflict_retries`、审阅席技术干预次数 `architect_interventions`（默认 `0`，主人执行 `RESET_RETRIES_AND_CONTINUE` 或 `UPDATE_BLUEPRINT` 时清零）、worktree 路径、临时分支名、最后进度心跳时间。
- **`work_package_deps`（WBS 依赖边）**：`(work_package_id, depends_on_id)` 复合主键；写入时必须执行拓扑排序 / DFS 无环校验，且禁止跨**需求单**成环。
- **`timeline_events`（时间轴）**：自增序号（同时作为 SSE `id` 支持对账）、所属**需求单**/**工作包**、事件类型（派单 / 交工单 / 门禁失败 / 审阅通过 / 审阅打回 / 合入成功 / 合入冲突 / 接力单 / 裁决单 / 人工批示 / 状态变更）、来源**席位**与 `session_id`、精简结构化 JSON 载荷、时间戳。
- **`session_chain`（会话链）**：`(work_package_id, seq)`、**执行端**标识（如 `dsh`、`antigravity`）、真实 `session_id`、**席位**、会话状态（`ACTIVE / ROTATED / FAILED / CANCELLED`）、最近上报 `token_used`、该会话累计推进轮数 `rounds_in_session`、起止时间。
- **`handoffs`（接力单）**：所属**工作包**、来源 `session_id`、版本号、当前进度摘要、已改文件列表、关键决策与取舍、剩余问题与风险、下一步行动指引、创建时间。
- **`decisions`（裁决单）**：唯一编码、所属**工作包**、触发红线类型（5 类枚举）、阻塞背景摘要、备选方案列表、**审阅席**建议、状态（`OPEN / RESOLVED`）、`owner_tier`（`ARCHITECT / HUMAN`）、`trigger_source`（`gate_failure / review_rejection / merge_conflict / execution_anomaly_error / execution_anomaly_blocked / execution_anomaly_timeout / blueprint_boundary / high_risk`）、`resolved_by`（`owner / architect / system`）、`escalated_from_tier`、`escalated_at`、`human_brief`（JSON：`summary / impact / why_human / option_effects`）、`raw_evidence`（默认折叠）、`recommended_action`、批复动作与意见、创建时间与解决时间。
- **`work_packages` 认领归属**：新增 `claimed_harness TEXT NULL`（Migration v6，列级幂等守卫）；交付席认领时写入所属执行端（`dsh_desktop` / `pi_agent` 等），并发抢单与 SSE 续推都据此过滤，旧记录 `NULL` 保持兼容。
- **`token_usage_ledger`（双席 Token 账本）**：所属**需求单**、可选**工作包**（为空归入需求级公共开销）、席位（`architect / lead`）、`session_id`、`harness`（`dsh_desktop` / `pi_agent` 等，Migration v6 新增）、`model`、4 桶 Token（`input_tokens / output_tokens / cache_read_tokens / cache_write_tokens`）、`context_peak_tokens`、`turns_count`、`source`（如 `exact_events` / `transcript`）、`updated_at`；唯一索引 `(initiative_id, COALESCE(work_package_id, 0), seat, session_id, model)` 用于幂等 upsert。
- **`hub_control`（运行控制）**：除全局急停外，持久化 `handoff_token_threshold` 与 `handoff_round_threshold`；服务重开与运行期 `PATCH /api/config` 均以它为准。
- **`harness-prefs.json`（执行端装配偏好）**：与数据库同目录；保存 `architect`、`tech_lead`（兼容镜像）、`tech_leads` 数组、`dsh_home`、`pi_agent_dir`、`codex_home`、`claude_config_dir` 与 `runner_configs`。`runner_configs` 按 `pi_agent / codex_cli / claude_code` 保存 `{model, thinking_effort, permission_mode, paused}`，由托管器实时读取；保存席位指派后 `AppState::reconcile_runners()` 触发平滑重启（plan 变化才重启，同配置不扰动）。

### 4. 统一契约接口

- **HTTP API 与 SSE**：
  - 需求单：`POST /api/initiatives`、`GET /api/initiatives`、`GET /api/initiatives/:id`、`PUT /api/initiatives/:id/blueprint`、`POST /api/initiatives/:id/lock-blueprint`、`GET /api/initiatives/:id/timeline`、`POST /api/initiatives/:id/complete`、`POST /api/initiatives/:id/cancel`、`POST /api/initiatives/:id/cleanup`
  - 工作包与 WBS：`GET /api/work-packages`、`GET /api/initiatives/:id/work-packages`、`POST /api/initiatives/:id/work-packages`（支持批量建包 + 依赖边，事务内校验 DAG）、`GET /api/work-packages/:id`、`POST /api/work-packages/:id/claim`、`POST /api/work-packages/:id/submit`、`POST /api/work-packages/:id/review`、`POST /api/work-packages/:id/escalate`、`POST /api/work-packages/:id/heartbeat`、`POST /api/work-packages/:id/pause`、`POST /api/work-packages/:id/resume`、`GET /api/work-packages/:id/timeline`。`POST /api/work-packages/:id/review` 的响应在工作包字段之外返回 `action`、`merge`、`decision`，并追加 `architect_review_count`（中台累计审阅裁定轮数）与 `architect_rotate_hint`（累计达到 `architect_rotate_hint_rounds` 时为 `true`）
  - 会话与接力单：`GET /api/work-packages/:id/sessions`（返回 `sessions` 与 `should_rotate`）、`POST /api/work-packages/:id/sessions`（注册/更新状态与 token）、`GET /api/work-packages/:id/handoffs`、`POST /api/work-packages/:id/handoffs`、`GET /api/work-packages/:id/handoffs/latest`
  - 裁决单与控制：`GET /api/decisions`（支持 `status`、`work_package_id` / `work_package`、可选 `owner_tier=HUMAN|ARCHITECT`）、`POST /api/decisions/:id/resolve`（主人路由，可批任意层级；硬拒绝 `X-Agent-Hub-Client: mcp-architect`，返回 `403`）、`POST /api/decisions/:id/architect-resolve`（审阅席受限路由：硬编码 `Actor::Architect`，校验 `status=OPEN`、`owner_tier=ARCHITECT`、动作白名单、非空 `comment`、非主人专属触发源，并在事务内原子检查 `architect_interventions < max` 后自增）、`POST /api/decisions/:id/escalate`（审阅席主动原地 `ARCHITECT -> HUMAN`，写入人话摘要/备选/建议与 `escalated_from_tier`/`escalated_at`，发 `decision_escalated_to_human`）、`POST /api/control/pause`、`POST /api/control/resume`、`GET /api/status`（保持 `StatusSummary` 既有字段不变，HTTP 响应以 `#[serde(flatten)]` 追加 `sse_subscribers`；`decisions` 返回 `{ open, resolved, open_human, open_architect }`；另返回 `architect_review_count` 与 `architect_rotate_hint`。审阅裁定轮数按已持久化的 `review_approved` / `review_rejected` 事件累计，每次 `approve` 或 `reject` 记一轮，跨工作包、跨服务重启保留；达到 `architect_rotate_hint_rounds`（默认 10）后 `architect_rotate_hint` 为 `true`）
  - 配置与 Token 账本：`GET /api/config`、`PATCH /api/config`（运行期更新并持久化 `handoff_token_threshold` 与 `handoff_round_threshold`，正整数校验，立即刷新运行中 `HubConfig`）、`POST /api/usage/report`（幂等 upsert 4 桶 Token、峰值上下文、轮数、模型与来源）、`GET /api/initiatives/:id/usage`（需求单总计、`by_seat`（`architect` / `lead`）、`by_model`、`by_work_package`、`initiative_overhead`、缓存命中率与峰值上下文）、`POST /api/usage/sync-architect`（只读解析 Antigravity `transcript.jsonl`，可指定 `conversation_id` 或自动扫描近期含该需求单 `hub_*` 调用的会话，按 `hub_get_work_package` / `hub_review_work_package` / `hub_handle_technical_decision` 归因到工作包，其余归需求级公共开销；找不到日志返回 `collected: false`）
  - 事件流：`GET /api/events`（SSE，携带单调递增事件 ID，支持按 `initiative`、`work_package`、`seat`、`event_type` 过滤；桥接订阅以 `?client=dsh_bridge|pi_bridge|codex_bridge|claude_bridge` 分类，订阅变化时广播 `subscribers_changed` 快照，驱动四端徽标实时刷新）
- **MCP Server（`agent-hub mcp`）**：向外部**审阅席**提供 12 个薄代理工具：`hub_create_initiative`、`hub_upsert_work_packages`（v1 仅原子批量创建，重复 code 返回 409）、`hub_get_initiative`、`hub_lock_blueprint`、`hub_list_work_packages`、`hub_get_work_package`、`hub_get_work_package_timeline`、`hub_review_work_package`、`hub_create_decision`、`hub_list_decisions`（支持可选 `owner_tier`）、`hub_handle_technical_decision`、`hub_complete_initiative`。`hub_lock_blueprint` 代理 `POST /api/initiatives/:id/lock-blueprint`；`hub_list_work_packages` 的 `initiative_id` 省略时列出全部工作包；`hub_get_work_package_timeline` 代理 `GET /api/work-packages/:id/timeline`，返回 `{ work_package_id, latest_submission, events }`：`latest_submission` 是最近一条 `submission_received` 事件的 `payload`（无则 `null`），`events` 按时间升序取最后 `limit` 条（默认 20，最多 100）。`ApiClient` 默认带 `X-Agent-Hub-Client: mcp-architect`；`hub_handle_technical_decision(decision_id, action)` 只接受 `retry_with_guidance`（映射 `/api/decisions/:id/architect-resolve` 的 `RESET_RETRIES_AND_CONTINUE`，必须带非空 `comment`）或 `escalate_to_human`（映射 `/api/decisions/:id/escalate`，支持 `human_summary / impact / why_human / options / architect_advice`）。
- **CLI（`agent-hub`）**：`serve`、`mcp`、`wait`（阻塞订阅 SSE，匹配条件即输出精简 JSON/Markdown 摘要并以退出码 `0` 退出；`--until` 支持状态名、时间轴事件与虚拟目标 `BLOCKED_ON_ARCHITECT`，仅匹配存在 `OPEN` 且 `owner_tier == ARCHITECT` 裁决单的工作包；`BLOCKED_ON_HUMAN` 保持兼容；全局急停或超时可返回区分退出码）、`status`、`pause`、`resume`、`cleanup`。
- **DSH 原生 Host Tool（`dsh-hub-bridge`）**：`hub_get_context`（返回蓝图 + 工作包 + 最新接力单 + 最新打回/门禁/裁决意见）、`hub_submit`（交工触发机械门禁）、`hub_save_handoff`（保存接力单并触发旧会话归档标记）、`hub_escalate`（主动发起裁决单）。所有调用自动附带 `exec.agent?.id` 供中台核验会话绑定一致性。设置页保存阈值时同步 `PATCH /api/config`；桥接按 `(turn, step)` 折叠 `assistant/chunk(usage)` 与 `assistant/message(usage)` 后 `POST /api/usage/report`。
- **交付席装配 HTTP API**：`GET /api/harness/status`（只读探测 5 个执行端，返回 `write_enabled`、`hub_url`、`cli_path`、`cli_exists`、`node_path`、`codex_home`、`claude_config_dir`、`sse_subscribers`、`sse_subscribers_by_client`（含 `dsh_bridge` / `pi_bridge` / `codex_bridge` / `claude_bridge` / `desktop` / `dashboard` / `panel` 等分端计数）、`seats` 与 `harnesses[]`；`seats` 含 `architect` 单选、`tech_leads` 数组、`tech_lead` 兼容镜像、`dsh_home`、`pi_agent_dir`、`codex_home`、`claude_config_dir` 与 `runner_configs`；DSH 返回 `bridge` 释放/插件状态，Pi Agent 返回 `cli_path` 与 `extension{dir,installed,files,released}`，Codex CLI / Claude Code 返回 `cli_path` 与 `worker{dir,installed,files,released}`）、`POST /api/harness/preview`、`POST /api/harness/apply`、`POST /api/harness/uninstall`（写操作要求桌面令牌 + 同源校验，缺令牌 403 `desktop_write_disabled`，令牌或 Origin 不符 403 `desktop_write_forbidden`）、`PUT /api/harness/seats`（接受 `tech_leads` 数组并去重保序、至少 1 项；仅传旧 `tech_lead` 时降为单元素池，`tech_lead` 镜像首项；`dsh_home`、`pi_agent_dir`、`codex_home`、`claude_config_dir` 必须是绝对路径；`runner_configs` 按执行端保存 `{model, thinking_effort, permission_mode, paused}`，保存成功后调用 `reconcile_runners()` 让托管器平滑重启生效）。Pi Agent 的装配在交付席时额外释放内嵌 `pi-hub-bridge` 扩展、增量校验并在卸载时备份移除；Codex / Claude 在交付席时分别释放内嵌 `codex-hub-bridge` / `claude-hub-bridge` 各 9 个运行期文件到 `<local_appdata>/agent-hub/<bridge>/`，增量校验并备份卸载。
- **本地 Worker 托管 API**：`GET /api/runners/status` → `{enabled, hub_url, runners[]}`（`RunnerInfo{id, label, status, pid, restart_count, last_error, recent_logs_count, effective_config}`；`effective_config` 含 `hub_url / model / thinking_effort / permission_mode / paused / selected / node_path / cli_path / bridge_worker / path`）；`GET /api/runners/:id/logs` → `{id, label, status, capacity, count, logs[{stream,line}]}`（默认 100 行环形缓冲，单行最长 4000 字符）；`POST /api/runners/:id/toggle` 切换 `runner_configs.<id>.paused` 并立即停止 / 拉起；`POST /api/runners/:id/restart` 清空失败计数与熔断并重启。`:id` 仅接受 `pi_agent / codex_cli / claude_code`，其他返回 404；写接口走与装配相同的桌面令牌 + 同源校验（缺令牌 403 `desktop_write_disabled`）；托管器未启用时（`--smoke` / 纯 CLI serve）读接口返回 `enabled: false` 且不拉起 Worker，写接口返回 `409 runners_disabled`。
- **嵌入式桥接资产**：`src/harness/assets.rs` 同时提供 `EmbeddedBridge`（`dsh-hub-bridge/`，17 个运行期文件，`cordis.patch.yml` 按 `hub_url` 渲染）与 `EmbeddedPiBridge`（`pi-hub-bridge/`，10 个运行期文件），两者均排除 `test/` 与 `test-kit/`。

### 5. WBS、Worktree、机械门禁与配置阈值

- **Worktree 隔离与命名**：每个**需求单**的临时 worktree 统一放置于可配置的集中根目录（避免散落污染目标仓库父目录），按 `<req-id>/<wp-id>` 隔离；临时分支命名 `hub-wp/<req-id>/<wp-id>`（与集成分支 `hub/<req-id>` 隔离命名空间，避免 Git 引用前缀冲突）；**集成分支**命名 `hub/<req-id>`。
- **两级自动清理**：
  1. 单个**工作包**合入**集成分支**成功后，立即执行 worktree 移除与临时分支删除（含 `git worktree prune`）；
  2. **需求单**收口（`complete`）或取消（`cancel`）时，扫描并清理该**需求单**残留的全部临时 worktree 与临时分支，确保 0 残留；提供手动 `cleanup` 命令兜底。
- **交工前置机械门禁**：工作区无未提交改动（排除忽略文件）、相对**集成分支**存在新 commit、由 Hub 实跑 `git diff --stat` 与有限行数的 diff 摘要、若声明 `verify_cmd` 则在对应 worktree 实跑并核验退出码为 `0`。任一失败记录真实输出尾部摘要，不唤醒**审阅席**。
- **默认可配置阈值**：
  - `max_concurrency = 3`
  - `max_review_rounds = 3`
  - `max_gate_retries = 3`
  - `max_conflict_retries = 3`
  - `max_architect_interventions = 2`（每工作包审阅席技术干预预算，必须 `> 0`）
  - `handoff_token_threshold = 400_000`
  - `handoff_round_threshold = 3`
  - `stall_timeout_minutes = 25`
  - `architect_rotate_hint_rounds = 10`
- **阈值配置来源与优先级**（9 项阈值全部可覆盖，优先级从高到低）：
  1. **CLI**：`agent-hub serve` 的 `--max-concurrency`、`--max-review-rounds`、`--max-gate-retries`、`--max-conflict-retries`、`--max-architect-interventions`、`--handoff-token-threshold`、`--handoff-round-threshold`、`--stall-timeout-minutes`、`--architect-rotate-hint-rounds`；`--config <PATH>` 指定配置文件。
  2. **环境变量**：`AGENT_HUB_MAX_CONCURRENCY`、`AGENT_HUB_MAX_REVIEW_ROUNDS`、`AGENT_HUB_MAX_GATE_RETRIES`、`AGENT_HUB_MAX_CONFLICT_RETRIES`、`AGENT_HUB_MAX_ARCHITECT_INTERVENTIONS`、`AGENT_HUB_HANDOFF_TOKEN_THRESHOLD`、`AGENT_HUB_HANDOFF_ROUND_THRESHOLD`、`AGENT_HUB_STALL_TIMEOUT_MINUTES`、`AGENT_HUB_ARCHITECT_ROTATE_HINT_ROUNDS`；未传 `--config` 时可用 `AGENT_HUB_CONFIG` 指定配置文件路径。内嵌桌面端启动时也读取这些环境变量与 `AGENT_HUB_CONFIG`。
  3. **配置文件**：TOML（默认；`.json` 后缀按扁平 JSON 对象解析），示例 `max_concurrency = 4`。键名与 `HubConfig` 字段一致，只写需要覆盖的字段；未知键、非整数、负数一律报错。
  4. **默认值**：以上来源均未覆盖的字段使用上表默认值。
  合并后执行启动校验：9 项阈值必须全部为正整数（`!= 0`）。`agent-hub serve` 在绑定端口与打开数据库之前校验，内嵌桌面端在打开数据库前校验；配置文件不可读、格式错误、未知键、类型错误或任一阈值为 0 时 `serve` 以非 0 退出并输出 `invalid hub configuration: ...`，不会带着失效的门禁启动。
- **运行期统一入口**：`GET /api/config` 返回含上述 9 项的运行配置；`PATCH /api/config` 仅接受 `handoff_token_threshold` 与 `handoff_round_threshold`（正整数校验），写入 `hub_control` 后立即刷新运行中 `HubConfig`，`GET /api/work-packages/:id/sessions` 的 `should_rotate` 与 DSH 设置页保存都读取同一阈值。
- **锁蓝图后追加工作包策略**：蓝图锁定后、需求单仍为 `ACTIVE` 时，`POST /api/initiatives/:id/work-packages`（及 `hub_upsert_work_packages`）仍可追加工作包；追加只写新工作包与依赖边，不改写已锁定的 `blueprint_markdown`。追加批次与新建一致：编码须全局唯一（冲突 `409` 并整批回滚）、依赖仅可引用同需求单已有或同批工作包、同批插入后做 DAG 无环校验。新包不在 `DRAFT` 停留，创建事务内直接按依赖状态置为 `READY_FOR_DEV`（前置依赖已全部 `DONE`）或 `BLOCKED_BY_DEP`（等待解锁），之后按既有依赖解锁与 `max_concurrency` 并发上限参与认领，不能凭追加绕过并发限制。

### 6. DSH 0.4.0-alpha.1 关键集成约定

依据实测技术核实报告（2026-12-24，Desktop profile），`dsh-hub-bridge` 必须遵守以下运行时约束：

- **创建原生桌面会话**：调用 `ctx.agents.create({ sessionId, meta: { cwd }, setup })`；在 `setup` 内必须显式调用 `ctx.agentPresets.mount(agentCtx, 'standard')`（否则不会挂载 skills、sub-agent 与 compaction 预设）；随后调用 `ctx.sessionTitle.rename(handle.agent.session, title)` 写入真实 UI 标题（例如 `[WP-001] 标题`），并调用 `workspace.attachSession(sessionId)` 归入对应工作区避免掉入“未分组”；最后用 `agent.followup(userMessage)` 投递首条任务指令。
- **续推与排队**：先查 `ctx.agents.get(sessionId)`，离线会话先调 `ctx.agents.resume({ resumeSessionId })`，再调 `agent.followup(userMessage)`；会话运行中调用不会报错，会原生进入持久 `next-turn` 队列。
- **SSE 监听**：Host 插件运行时（Node 24 / Electron 44）无全局 `EventSource`，必须使用 `fetch` + `ReadableStream` 解析 SSE 并实现带退避的断线重连与状态补拉。
- **生命周期与阻塞判据**：
  - 正常完成本轮：监听 `session/event` 中 `turn/end` 且 `reason.kind === 'completed'`（不可仅凭 `agent/status === 'idle'` 判断）；
  - 异常终止：监听 `agent/error` 或 `turn/end` 且 `reason.kind === 'error'`；
  - 等待人工审批/提问：监听 `agent/paused` 后主动调用 `ctx.sessionController.state({ sessionId })` 检查 `pendingInput` 是否含 `'approval'` 或 `'question'`（`agent/paused` 本身不区分原因）。
- **水位读取与轮转时机**：每次交工成功后以中台 `GET /api/config` 与 `should_rotate` 为准（默认 `>= 400_000` 或 `rounds_in_session >= 3`）；`BLOCKED_ON_HUMAN` / `PAUSED` / `DONE` / `CANCELLED` 状态禁止触发水位轮转。超线则向当前会话发最后一条 `followup` 要求调用 `hub_save_handoff` 保存**接力单**，完成后将该会话标为 `ROTATED`，下一轮改为 `create` 新会话并注入**接力单**。DSH 设置页保存阈值时同步 `PATCH /api/config`，消除 `min(server, local)` 脑裂；`decision_resolved` 到达空闲轮转中会话时必须投递而非静默吞掉；`hub_submit` 与 `#onTurnCompleted` 在 `#runExclusive(workPackageId)` 内串行，抑制运行中 `hub_submit` 与重复 SSE `gate_failed` 撞车。
- **精确 4 桶 Token 上报**：从 `session.snapshotEvents(fromSeq)` 提取 `assistant/chunk(usage)` 与 `assistant/message(usage)`，按 `(turn, step)` 去重替换，在 `turn/end` 与 `hub_submit` 边界 `POST /api/usage/report`；累计消耗与当前上下文水位分开呈现。
- **插件安装与重载**：作为本地 npm bundle 包通过 DSH 插件安装器以 `link:` 方式安装到 profile，不直接手改 profile 配置或核心 `app.asar`。

### 7. 五条裁决单红线与两级路由

以下任一条件触发时，对应**工作包**自动转入 `BLOCKED_ON_HUMAN` 并生成结构化**裁决单**；触发来源按两级路由矩阵决定 `owner_tier`：

1. **返工/门禁熔断**：同一**工作包**审阅打回达 `max_review_rounds`（3）或机械门禁连续失败达 `max_gate_retries`（3）；
2. **蓝图越界**：任一**席位**上报发现**蓝图**未覆盖的分叉或必须修订**蓝图**；
3. **合入冲突失败**：**集成分支**合入冲突经**交付席** 3 轮自解后仍失败（第 4 次冲突）；
4. **执行端异常/阻塞/超时**：DSH `turn/end (error)`、`pendingInput`（`approval` / `question`）或超过 `stall_timeout_minutes`（25 分钟）无心跳进展；
5. **高风险红线**：**工作包**被标记为高风险变更，验收合入前须主人显式放行。

| 触发来源 | 默认层级 | 处置规则 |
|---|---|---|
| `REWORK_BREAKER(gate_failure)` | `ARCHITECT`（预算内） | 审阅席 `hub_handle_technical_decision(retry_with_guidance)` 或 `escalate_to_human`；预算用完直接 `HUMAN` 并标 `escalated_from_tier=ARCHITECT` |
| `MERGE_CONFLICT(merge_conflict)` | `ARCHITECT`（预算内） | 同上；审阅席重试后工作包恢复 `IN_DEV` |
| `EXECUTION_ANOMALY(execution_anomaly_error / execution_anomaly_timeout)` | `ARCHITECT`（预算内） | 同上；重试只刷心跳并保持其它计数（不误清 `review_round`） |
| `REWORK_BREAKER(review_rejection)` | `HUMAN`（永远直达） | 审阅打回达 `max_review_rounds`（3）；审阅席路由必 403 |
| `EXECUTION_ANOMALY(execution_anomaly_blocked)` | `HUMAN`（永远直达） | DSH `pendingInput`（`approval` / `question`）需主人；审阅席路由必 403 |
| `BLUEPRINT_BOUNDARY` | `HUMAN`（永远直达） | 只能由主人 `UPDATE_BLUEPRINT` 或其它动作裁定 |
| `HIGH_RISK` | `HUMAN`（永远直达） | 主人显式放行 |

### 8. v0.5.0 执行端装配重设计与多交付席

- **多交付席执行池与原子认领**：`SeatPrefs` 与 `/api/harness/seats` 兼容旧单字段 `tech_lead` 与新数组 `tech_leads`；`POST /api/work-packages/:id/claim` 空 body 或无 `harness` 字段仍可认领（`claimed_harness = NULL`），带 `harness` 时写入归属，后续跨端抢单/续推按 `claimed_harness` 过滤。SSE 客户端分类扩展为 `dsh_bridge`、`pi_bridge`、`desktop`、`dashboard`、`panel` 等，统计与 Token 账本新增 `pi_bridge` / `harness` 维度。
- **执行端装配弹窗（审定原型）**：顶部席位编排区 = 审阅席单选 + 交付席执行池多选胶囊（至少 1 个，标注「自动抢单」/「MCP」）+ 实时并发策略（单席串行 / 多 Runner 并发执行池 / 仅 MCP + Skill）与保存按钮；主体固定顺序 5 行紧凑清单（Antigravity / DSH Desktop / Pi Agent / Claude Code / Codex CLI），席位徽标跟随顶部编排实时变化，不再使用 2×2 卡片或卡片内重复席位下拉；每行「详情 ▾」单行手风琴展开目录探测与卸载按钮，DSH 与 Pi 的排障路径及降级/启动命令默认折叠在 `<details>` 中。看板与悬浮窗顶部桥接徽标同时展示 DSH / Pi 的在线、离线或未知状态。
- **DSH 思考深度常驻配置**：`reasoningEffort` 在所有模型选择下常驻显示，含「跟随全局默认」单独覆盖与目录缺字段兜底；切换模型按 `high → medium → defaultEffort` 取智能默认，绝不误落 `low`；认领请求携带 `harness: "dsh_desktop"`。
- **打包与版本收口**：`scripts/package-desktop.ps1` 与 `scripts/build-installer.ps1` 显式纳入 `pi-hub-bridge` 运行期文件并禁止 `test/`、`test-kit/`；版本号在 `Cargo.toml`、`Cargo.lock`、`dsh-hub-bridge/package.json`、`pi-hub-bridge/package.json`、`scripts/agent-hub.iss` 统一为 `0.5.0`；DSH 桥接 17 个文件与 Pi 桥接 10 个文件均不得进入安装包的测试目录。

### 9. v0.6.0 本地 Worker 托管器、Codex 双轨、Claude 自动交付与四端徽标

- **托管器生命周期**：内嵌桌面端在非 `--smoke` 时调用 `AppState::start_runners()` 启动 `RunnerSupervisor`（`--smoke` 与独立 `agent-hub serve` 不启动，`/api/runners/*` 返回 `enabled: false`）。`Drop` 与退出流程发送 `Shutdown`，停止全部子进程并回收进程树。托管器在 `reconcile` 时重新读取 `harness-prefs.json` 与探测环境：`selected = tech_leads.contains(id)`、`paused = runner_configs[id].paused`；只有 `selected && !paused && 桥接已释放 && node 与对应 CLI 可执行` 才 `Ready` 并拉起 `node <worker.mjs> --base-url <hub_url>`。启动参数通过环境变量传递：`AGENT_HUB_BASE_URL / AGENT_HUB_MANAGED_BY_HUB=1 / AGENT_HUB_RUNNER_ID / AGENT_HUB_CLI_PATH / PATH`，以及按端隔离的 `AGENT_HUB_MODEL`、`AGENT_HUB_THINKING_EFFORT`、`AGENT_HUB_PERMISSION_MODE`、`AGENT_HUB_PI_* / AGENT_HUB_CODEX_* / AGENT_HUB_CLAUDE_*`（含各端 `_CMD` 指向已探测 CLI）；启动前移除可能继承的 `AGENT_HUB_WORK_PACKAGE_ID / AGENT_HUB_SESSION_ID / AGENT_HUB_INITIATIVE_ID`，cwd 为 `<home_dir>` 而非桥接目录。
- **状态机与退避**：`RunnerState = running | paused | stopped | missing_prereq | missing_bridge | crashed`；`info()` 优先级：有子进程 → `running`；`paused` → `paused`；未选中 → `stopped`；选中未暂停则按前置 → `missing_prereq` / `missing_bridge`，前置就绪但熔断 → `crashed`，否则 `stopped`。子进程异常退出或启动失败累计失败次数，运行满 30 秒视为稳定并清零；失败按 `2s → 5s → 15s` 退避重试，连续 5 次熔断 `crashed`；`restart` / `toggle` 重置失败与熔断。`last_error` 暴露最近错误或缺失前置原因；`recent_logs_count` 反映环形日志条数。

  | RunnerState | 界面徽标（中文映射） | 触发条件 |
  |---|---|---|
  | `running` | 托管运行中 | 托管 Worker 进程存活 |
  | `paused` | 已暂停 | 用户点「暂停托管」，`runner_configs.<id>.paused = true` |
  | `stopped` | 未启用 | 该执行端不在 `tech_leads` 中，或托管器在当前模式未启用 |
  | `missing_prereq` | 缺少前置 | 未探测到 `node` 或对应 CLI |
  | `missing_bridge` | 缺少前置（桥接未释放） | 桥接 Worker 文件尚未释放到预期目录 |
  | `crashed` | 启动异常 | 连续失败 5 次触发熔断 |

  行内控制台通过 `GET /api/runners/:id/logs` 读取最近 100 行 stdout / stderr，折叠区标题为「查看托管日志（最近 N 条）」；`POST /api/runners/:id/toggle` 在暂停 / 恢复之间切换，`POST /api/runners/:id/restart` 清零退避与熔断后重启。
- **跨平台进程树与生命线**：`ManagedChild::spawn` 使用 `stdin/stdout/stderr` 管道、`kill_on_drop(true)`；Windows 加 `CREATE_NO_WINDOW` 并将子进程挂入 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 的 Job Object；Unix 用 `Command::process_group(0)` 建独立进程组。停止时 Unix 向进程组发 `SIGTERM`，5 秒未退升级 `SIGKILL`，Windows 先关闭 stdin 写端触发 EOF，再 `TerminateJobObject`。`ManagedChild` 持有一个不关闭的 stdin 写端：Hub 崩溃时内核关闭它，托管模式下的桥接 Worker 读到 EOF 后立即回收自己的 CLI 子进程并退出。日志读取按行写入 `LogBuffer`（容量 100，单行 4000 字符上限）。
- **macOS PATH 与目录**：`src/runner/path.rs` 生成的 `PATH` 先放探测到的 `node` 与各 CLI 所在目录，再合并 macOS 登录 shell PATH 缓存与 `macos_probe_path` 的 `preferred / fallback`（`/opt/homebrew/bin`、`/usr/local/bin`、`~/.volta/bin`、`~/.local/bin`、`~/.nvm/versions/node/*/bin`），去重后传给托管 Worker。macOS 的 `local_appdata` 回退为 `~/Library/Application Support`，桥接释放目录为 `~/Library/Application Support/agent-hub/{dsh-hub-bridge,codex-hub-bridge,claude-hub-bridge}`；`pi-hub-bridge` 释放到 `<pi_agent_dir>/extensions/pi-hub-bridge/`。
- **Codex 双轨**：同一执行端既可作为审阅席 MCP 接入（`<codex_home>/config.toml` 的 `[mcp_servers.agent-hub]`，Skill 写入 `<codex_home>/skills/`，不后台抢单），也可进入交付席执行池（释放 `codex-hub-bridge` 9 个文件、由托管器或手动 Worker 自动抢单）。目录解析：`prefs.codex_home` > `CODEX_HOME` > `~/.codex`（`HarnessEnv::resolve_codex_home`）；`config.toml` 写入用 `toml_edit` 无损合并，保留用户 `openai_base_url`、`model`、`model_providers` 等既有配置；卸载先备份 `config.toml.bak-<时间戳>` 再移除 `agent-hub` 表。Bridge 的 SSE 客户端为 `codex_bridge`，会话链 `harness: "codex"`，Token 账本 `harness: "codex_cli"`；4 桶与协议见 Implementation Decisions §1 的 `codex-hub-bridge` 条目。
- **Claude Code 自动交付**：目录解析：`prefs.claude_config_dir` > `CLAUDE_CONFIG_DIR` > `~/.claude`；MCP 配置写入 `claude_config_path()`（自定义配置目录时为 `<claude_config_dir>/.claude.json`，否则为 `~/.claude.json`），Skill 写入 `<claude_config_dir>/skills/`，装配为保序 JSON 合并，保留其他 server 与字段。交付席释放 `claude-hub-bridge` 9 个文件；SSE 客户端为 `claude_bridge`，会话链 `harness: "claude"`，Token 账本 `harness: "claude_code"`；每次执行为当前工作包生成临时单包 MCP JSON 并通过 `--strict-mcp-config` 隔离用户级 MCP，退出即删。
- **执行端装配 UI 真相校准**：席位编排区把交付席池拆成「自动交付执行池」（DSH Desktop / Pi Agent / Codex（Desktop / CLI） / Claude Code，全部带桥接自动抢单）与「手动 MCP 接入」（Antigravity，仅 MCP + Skill，不自动抢单）两组；主体仍为 5 行紧凑清单与「详情 ▾」手风琴。Pi / Codex / Claude 行内托管控制台读取 `/api/runners/status`，展示状态徽标、PID / 重启次数 / 最近日志条数、模型、思考深度（effort）、权限档位（Codex 为 `workspace-write / read-only / danger-full-access`，Claude 为 `bypassPermissions / acceptEdits / auto / dontAsk`，Pi 无独立权限档位），提供「暂停托管 / 恢复托管」「重启托管」「刷新状态」与可折叠「查看托管日志（最近 N 条）」「刷新日志」；模型 / effort / 权限修改后随「保存席位指派」平滑重启生效。Codex / Claude 详情展示 `CODEX_HOME` / `CLAUDE_CONFIG_DIR` 探测路径、自定义目录覆写输入（绝对路径）、MCP 状态、`codex-hub-bridge` / `claude-hub-bridge` 释放状态与托管状态徽标；降级手动启动命令保留在排障折叠区（`<details>`）。无桌面写令牌（普通浏览器 / 附着模式）时，所有写按钮、席位保存与托管参数 / 暂停恢复 / 重启均禁用并明确提示只读；托管器未启用时仍可看状态与日志，但暂停/重启按钮禁用并提示原因。
- **四端桥接徽标**：`/api/status` 与 `/api/harness/status` 的 `sse_subscribers_by_client` 固定包含 `dsh_bridge / pi_bridge / codex_bridge / claude_bridge` 以及 `desktop / dashboard / panel` 等分类；主看板顶栏按已勾选交付席（`tech_leads`）或当前在线端渲染紧凑徽标，不挤爆；悬浮窗展示四端在线连接数并由轮询 / `subscribers_changed` 更新。任一在线显示在线态，任一离线显示离线态，全未知显示未知。
- **macOS 打包与资产**：`scripts/package-macos.sh` 在 `.app/Contents/Resources/` 随带 `dsh-hub-bridge`（17 个文件）、`codex-hub-bridge`（9 个文件）与 `claude-hub-bridge`（9 个文件）三套桥接，显式排除 `test/` 与 `test-kit/`；`pi-hub-bridge`（10 个文件）不落盘到 `.app`，而是与其余桥接一样内嵌在二进制中，由执行端装配在运行期释放。`src/harness/assets.rs` 的嵌入计数常量为 `BRIDGE_RUNTIME_FILE_COUNT = 17`、`PI_BRIDGE_RUNTIME_FILE_COUNT = 10`、`CODEX_BRIDGE_RUNTIME_FILE_COUNT = 9`、`CLAUDE_BRIDGE_RUNTIME_FILE_COUNT = 9`。

### 10. v0.7.0 多套工作流编队、全 5 端审阅席 MCP 装配与固定侧边栏开关

- **工作流编队（`WorkflowProfile`）**：每套编队为 `{id, name, architect_harness, delivery_harnesses}`，即 1 个审阅席 + 1~N 个交付席；全部 5 端（`antigravity` / `dsh_desktop` / `pi_agent` / `claude_code` / `codex_cli`）均可作审阅席，允许同一客户端跨套复用与同端双席。`GET /api/harness/profiles` 返回 `{profiles, seats, prefs_path}`；`PUT /api/harness/profiles` 接受 `{profiles: [...]}` 或裸数组，整体替换编队并保留其它偏好；默认编队为 `id="default"` / `name="默认编队"`。规范化规则：至少 1 套、`name` 非空且不超过 128 字符、`id` 非空且不超过 64 字符（留空时由名称生成）且唯一、`delivery_harnesses` 去重保序且至少 1 项；非法请求返回 `400 validation_error` 且不改动已存偏好。缺失 `profiles` 的旧 `harness-prefs.json` 自动合成 1 套默认编队保持向后兼容；`profiles` 非空时 `SeatPrefs::effective_tech_leads()` 返回全部编队 `delivery_harnesses` 的有序去重并集，`architect` 镜像首套编队审阅席、`tech_lead` 镜像首项、`tech_leads` 镜像并集，`RunnerSupervisor` 据此自动维持所有被引用 CLI 交付席在线；`PUT /api/harness/seats` 未带 `profiles` 时保留已有自定义编队。
- **需求单编队快照与认领硬拦截**：SQLite Migration 7 仅对 `initiatives` 做可空列增量迁移（`profile_id` / `profile_name` / `architect_harness` / `delivery_harnesses`）。`POST /api/initiatives` / `hub_create_initiative` 支持可选 `profile_id`（按 id 优先、再按显示名精确解析编队；空白或未知返回 `400`）与 `delivery_harnesses`（单独或同时给出时覆盖编队交付席），建单时快照以上四列；`PATCH /api/initiatives/:id` 支持 `profile_id` / `delivery_harnesses` 切换编队或仅覆盖交付席，并广播 `initiative_routing_updated` SSE。`POST /api/work-packages/:id/claim` 在需求单 `delivery_harnesses` 非空时硬拦截：非允许执行端与不带 `harness` 的匿名认领均返回 HTTP `403`；旧需求单 `delivery_harnesses IS NULL` 不设限保持向后兼容。
- **全 5 端审阅席 MCP 装配（含 DSH Desktop 与 Pi Agent）**：DSH Desktop 审阅席读写 `<dsh_home>/profiles/desktop/cordis.patch.yml` 中 `@deepseek-ai/dsh-mcp-manager/server` 的受管围栏块（`# >>> agent-hub-mcp (managed by Agent Hub) >>>` … `# <<< agent-hub-mcp <<<`，YAML 单引号路径、原子写、写前 `.bak` 备份），`probe` 兼容识别手动在 DSH UI 添加的 `agent-hub` 条目；DSH 交付席装配/卸载仍不触碰 `cordis.patch.yml` 与 `package.json`。Pi Agent 审阅席读写 `<pi_agent_dir>/mcp.json` 的 `mcpServers["agent-hub"]`（`exposure: "direct"`，保留其他条目、写前 `.bak` 备份）；Pi 交付席仍只管理 `hub-tech-lead` 与 `pi-hub-bridge` 扩展，不写 `mcp.json`。Antigravity / Codex / Claude 的审阅席 MCP 装配路径保持既有契约；各桥接运行期嵌入文件数不变：DSH=17、Pi=10、Codex=9、Claude=9。
- **审阅席 MCP 13 工具**：在原有 12 个基础上新增 `hub_list_profiles`（无入参、拒绝多余字段，薄代理 `GET /api/harness/profiles`）；`hub_create_initiative` 新增可选 `profile_id`（编队 id 或显示名）与 `delivery_harnesses`（至少 1 项，枚举 5 端，覆盖编队交付席）。`hub-architect` Skill 同步为 13 个工具并约定**多套工作流编队识别**：开场带口令（`你是 Agent Hub【〈编队名〉】编队的审阅席，本次需求按该编队推进。`）直接匹配对应编队；未指定且 `hub_list_profiles` 返回多套编队时，先向主人列出编队并询问选择，得到答复后再调用 `hub_create_initiative(profile_id=...)` 建单。
- **四端桥接路由预过滤与同端双席隔离**：DSH / Pi / Codex / Claude 四套桥接在抢单前按需求单快照的 `delivery_harnesses` 预过滤，监听 `initiative_routing_updated` SSE 后触发 `reconcile` 重新平衡；需求单 `delivery_harnesses` 缺失或为空时保持兼容放行。同端双席时，`dsh-hub-bridge` 在托管 `[WP-*]` 会话的 `tools.guard` 中阻止调用审阅席 MCP 工具（`mcp__agent-hub__*` / `agent-hub:*` 前缀与 13 个审阅席 `hub_*` 工具，用户手开的非 `[WP-*]` 会话不受限），`pi-hub-bridge` 启动 `pi --mode rpc` 交付子进程时传入 `--exclude-tools mcp__agent-hub__*`（保留 4 个交付工具与其他 MCP）。
- **Web 看板交互（v0.7.0）**：Topbar 最左固定 `◧` 侧边栏开关（`Ctrl+B`，输入框内不触发），移除侧边栏 `<` 与顶部 `≡ 需求单`，修复「全部全部」→「全部需求」；执行端装配升级为「工作流编队（可自由新增多套）」+「执行端底座装配（每个客户端只装一次）」双层结构，支持新建/编辑/复制/删除/设为默认编队与复制开场口令；需求单卡片与工具栏展示编队胶囊，新建需求单弹窗可选择编队，卡片/工具栏可切换编队或仅覆盖交付席（`PATCH /api/initiatives/:id`）。
- **版本与验收**：版本号统一为 `0.7.0`（`Cargo.toml`、`Cargo.lock` 仅 root `agent-hub` 条目、4 个桥接 `package.json`、`scripts/agent-hub.iss`）；`tests/v04_release.rs`、`tests/v05_release.rs`、`tests/web_assets.rs` 对齐版本与 Skill/文档断言；四端 `node --test` + `cargo test -- --test-threads=2` + `cargo check --features desktop --bin agent-hub-desktop` 全绿。
- **高并发 WBS 拆单规范、双席 Skill 升级与默认冲突自解次数调宽**：`hub-architect` Skill 阶段 0 新增**契约先行**（跨模块共享 API 路径 / JSON 字段 / 事件名在蓝图正文写死，解除前端 / 桥接等后端假依赖）与**WBS 并行度自检**（呈报 WBS 必须显式标出首波并行数 `RootCount` 与关键路径波次 `Waves`，并逐条核验每条 `depends_on` 是否离开它就无法实现或无法跑通 `verify_cmd`）；拆单规则重构为 4 条高并发铁律（① 默认并行只加真阻塞边 ② 优先垂直切片 ③ 公共强前置极薄化 / Expand 思路 ④ 消灭无扇出的 1→1 串行链）；`hub_create_initiative` 示例不再锚定 `max_concurrency=1`，改为按首波并行数设置或省略使用默认 `3`；`hub-tech-lead` Skill 强调高并发退回解冲突时先 `git merge <integration>` 同步最新集成分支再重跑 `verify_cmd` 绿后提交。默认 `max_conflict_retries` 由 `1` 提升为 `3`：前 3 次合入冲突退回 `IN_DEV` 自解，累计超过上限（第 4 次冲突）进入 `BLOCKED_ON_HUMAN` 并生成 `MERGE_CONFLICT` 裁决单。

## Testing Decisions

### 什么构成好测试

- 只验证外部可观测行为（状态机流转、真实 Git 分支与 worktree 状态、HTTP/SSE/MCP/CLI 协议响应、事件顺序与退出码），不绑定私有函数与内部实现细节。
- 测试完全隔离在临时目录与临时 SQLite 数据库中，使用真实 `git` 仓库与可控 `verify_cmd`，可重复、确定性高、运行快。

### 三大高阶测试接缝（Testing Seams）

1. **Seam 1 — Hub 端到端集成接缝（核心接缝）**：启动真实 `agent-hub` HTTP/SSE/SQLite 服务与真实临时 Git 仓库，验证 WBS DAG 无环校验、并行解锁与并发上限、worktree 隔离创建、机械门禁（脏工作区 / 无新 commit / `verify_cmd` 非 0 拦截 3 次熔断）、**审阅席**打回与通过、合入冲突退回 3 轮与升级**裁决单**、单包合入即清与需求收口兜底清零、5 类**裁决单**触发与两级路由、`ARCHITECT` 处置与越权 403、`decision_escalated_to_human` SSE 刷新、统一水位阈值 `GET/PATCH /api/config` 持久化与即时刷新、双席 Token 汇总（`/api/usage/report`、`/api/initiatives/:id/usage`、`/api/usage/sync-architect`）、全局/单包急停、**蓝图**只读保护。
2. **Seam 2 — CLI 与 MCP 契约接缝**：针对运行中的测试态 `agent-hub serve`，拉起真实 `agent-hub wait` 子进程和 `agent-hub mcp` stdio 会话，验证 0 Token 阻塞等待在目标事件到来时立即唤醒并输出精简摘要、`--until BLOCKED_ON_ARCHITECT` 虚拟目标、急停/超时退出语义、以及 MCP 工具（含 `hub_handle_technical_decision` 与 `hub_list_decisions(owner_tier=...)`）的参数校验与错误传递。
3. **Seam 3 — `dsh-hub-bridge` 桥接插件接缝**：构建轻量 Fake Cordis `ctx`（模拟 `agents`、`agentPresets`、`sessionTitle`、`workspace`、`tokenMeter`、`sessionController`、`tools` 与事件总线）连接 Mock `agent-hub` HTTP/SSE 服务，验证 `fetch` SSE 解析与断线重连、`create`/`mount('standard')`/`rename`/`attachSession`/`followup` 调用链、运行中排队、`400K` 与 `3` 轮边界触发写**接力单**并归档切换新会话、阻塞态不轮转、`decision_resolved` 不吞事件、`hub_submit` 与 `gate_failed` 不撞车、最新裁决指令置顶渲染、设置页阈值同步 `PATCH /api/config`、精确 4 桶 Token 折叠上报、`turn/end (error)` 与 `pendingInput` 看门狗上报、以及 `hub_*` 原生工具自动绑定 `exec.agent.id`。
4. **Seam 4 — 本地 Worker 托管器与 CLI 桥接接缝（v0.6.0）**：`tests/runners.rs` 用注入的假 `node` / 假桥接 Worker 覆盖托管器状态机（选中、暂停、重启、平滑重配、退避 `2s → 5s → 15s`、连续 5 次熔断 `crashed`、100 行环形日志、`--smoke` 禁用、写接口令牌 / 同源校验、退出回收进程树与 stdin 生命线 EOF）；`tests/harness_codex_bridge.rs`、`tests/harness_claude_bridge.rs` 覆盖 Codex / Claude 的目录解析优先级、MCP 无损合并、9 文件桥接释放与卸载备份、macOS / Windows 打包脚本纳入桥接资产；`codex-hub-bridge/test/*.test.mjs` 与 `claude-hub-bridge/test/*.test.mjs` 用真实回环 mock hub 与 fake CLI 覆盖协议参数、JSONL 解析、4 桶 Token、裁决置顶、水位轮转与 DONE/CANCELLED 退出。

### 先例与运行环境

- 本子项目为新建独立 Rust + DSH 插件工程，仓库内暂无 Rust 测试先例。
- 本机已核实具备 `rustc 1.100.1` / `cargo 1.100.1` 以及 Node 24 / DSH `0.4.0-alpha.1` Desktop profile 环境。
- **v0.6.0 验收命令**：
  ```powershell
  cargo test --quiet && cargo test --features desktop --lib desktop:: --quiet && node --test pi-hub-bridge/test/*.test.mjs && node --test codex-hub-bridge/test/*.test.mjs && node --test claude-hub-bridge/test/*.test.mjs
  ```
  另可运行 `cargo test --test runners`、`cargo test --test harness_codex_bridge`、`cargo test --test harness_claude_bridge`、`cargo test --test harness_adapters`、`cargo test --test harness_api` 做专项回归。
- **v0.7.0 验收命令**：
  ```powershell
  node --test dsh-hub-bridge/test && node --test pi-hub-bridge/test && node --test codex-hub-bridge/test && node --test claude-hub-bridge/test && cargo test -- --test-threads=2 && cargo check --features desktop --bin agent-hub-desktop
  ```

## Out of Scope

- IM 通知推送（企业微信 / QQ）与手机端双向批复（v1 仅预留 `Notifier` 接口，留待 v2 接入）。
- 对封闭的 ChatGPT 官方桌面端 / 网页端实施 UI 自动化点击、脚本注入或爬虫轮询。
- 多用户认证、权限体系、公网暴露与云端多租户部署（v1 严格仅限本机 `127.0.0.1` 单人使用）。
- 自动 `git push` 到远端仓库、自动创建 PR 或未经主人显式确认将**集成分支**合入主干分支。
- 修改 DSH 核心安装文件（`app.asar`）或篡改内置压缩器源码。
- 按价格/美元做账单换算（v0.4.0 仅统计精确 4 桶 Token、缓存命中率与峰值上下文）。
- 新增 `work_packages.status` 枚举（保持 `BLOCKED_ON_HUMAN`；`BLOCKED_ON_ARCHITECT` 只是 `agent-hub wait` 的虚拟目标）或引入前端构建链/外部 npm、Cargo 依赖。

## Further Notes

- **技术核实基线**：针对 DSH `0.4.0-alpha.1` Desktop profile 只读核实的桥接调研记录（2026-12-24）。
- **v0.4.0 变更基线**：schema v5、两级裁决、统一水位阈值、双席 Token 账本与桥接可靠性根治；嵌入式桥接运行期文件 17 个（含 `lib/usage.js`），版本号在 `Cargo.toml`、`dsh-hub-bridge/package.json`、`scripts/agent-hub.iss` 统一为 `0.4.0`。
- **v0.5.0 变更基线**：schema v6（`work_packages.claimed_harness`、`token_usage_ledger.harness`）、多交付席执行池（DSH Desktop + Pi Agent）、`pi-hub-bridge` 10 个嵌入式运行期文件、执行端装配弹窗按审定原型重设计、思考深度常驻配置；版本号在 `Cargo.toml`、`Cargo.lock`、`dsh-hub-bridge/package.json`、`pi-hub-bridge/package.json`、`scripts/agent-hub.iss` 统一为 `0.5.0`；`tests/v05_release.rs` 与 `tests/web_assets.rs` 锁定 UI 结构、多交付席池、双桥接嵌入式文件数与全量回归。
- **v0.6.0 变更基线**：`src/runner/` 本地 Worker 托管器（Pi / Codex / Claude 三个 CLI runner，`harness-prefs.json.runner_configs`，`/api/runners/*`）、`codex-hub-bridge` 与 `claude-hub-bridge` 各 9 个嵌入式运行期文件、四端桥接徽标（`dsh_bridge / pi_bridge / codex_bridge / claude_bridge`）、执行端装配托管控制台与只读模式、macOS PATH 补全 / 进程组 / stdin 生命线与打包资产（`.app` 随带 dsh 17 + codex 9 + claude 9，pi 10 走内嵌运行期释放）；版本统一为 `0.6.0`。
- **v0.6.1 变更基线**：收口需求单（`POST /api/initiatives/{id}/complete`）自动尽力同步审阅席 Token 账本（支持 `ServerOptions.antigravity_brain_dir` 与 `AGENT_HUB_ANTIGRAVITY_BRAIN_DIR` 隔离测试），工作包与需求详情抽屉补齐同步入口；新增 `PATCH /api/initiatives/{id}` 运行中调整 `max_concurrency`（允许 `ACTIVE` / `PAUSED`，软下调不中断运行中任务）与 `initiative_concurrency_updated` SSE 事件，四套桥接即时 `reconcile`；新增 `.github/workflows/release.yml` 自动构建发布工作流；版本号统一为 `0.6.1`。
- **v0.7.0 变更基线**：多套工作流编队（`WorkflowProfile` + `GET/PUT /api/harness/profiles`，旧 `harness-prefs.json` 自动合成默认编队，`effective_tech_leads()` 取全部编队交付席有序去重并集）、全 5 端审阅席 MCP 装配补齐 DSH Desktop（`cordis.patch.yml` 受管围栏块）与 Pi Agent（`mcp.json`、`exposure: "direct"`）、需求单编队快照（Migration 7 可空列）与 `claim` 403 硬拦截、四端桥接路由预过滤 + `initiative_routing_updated` 重平衡 + DSH/Pi 同端双席隔离、审阅席 MCP 13 工具（`hub_list_profiles`、`hub_create_initiative(profile_id / delivery_harnesses)`）、Topbar 固定侧边栏开关（`Ctrl+B`）与「全部需求」、双层执行端装配与需求单编队切换；`hub-architect` 增加契约先行 / WBS 并行度自检（`RootCount` / `Waves`）与 4 条高并发拆单铁律、`hub-tech-lead` 强调高并发解冲突先同步集成分支再重跑 `verify_cmd`；默认 `max_conflict_retries` 调宽为 `3`；版本号统一为 `0.7.0`。
- **v0.7.1 变更基线**：`Initiative` 新增运行时字段 `main_merge_status`（`MainMergeStatus`：`merged` / `pending` / `unknown`，仅 `COMPLETED` 探测、无 schema 变更），由 `MainMergeProbeCache` 按规范化仓库路径批量探测本地 Git（`show-ref --heads`、`for-each-ref --merged`、已删分支回退 `log --fixed-strings --grep`）并基于 ref 指纹 + 60s TTL 缓存；看板工作包与需求单完成态文案降噪对齐真实合入状态；版本号统一为 `0.7.1`。
- **本地文档落盘说明**：因 `agent-hub` 为新建本地子项目，尚未配置外部 Issue Tracker，本全局 SPEC 直接落盘为仓库内权威文档；若后续希望接入外部 Issue Tracker 发布，可按需运行 `/setup-matt-pocock-skills`。
- **分阶段推进**：完整 WBS 拆解及 Phase 1（`WP-01`）编码派发指令见 [WBS.md](./WBS.md)。
