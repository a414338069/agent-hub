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

构建一个名为 `agent-hub` 的本地研发协同中台（Rust 单二进制 + SQLite WAL + 内嵌 Web 看板），配合一个纯代码的 DSH Cordis 桥接插件 `dsh-hub-bridge` 与两份通用角色 Skill（`hub-architect` / `hub-tech-lead`），将研发协作收敛为**「人只在起点定蓝图、红线点拍板、终点做验收」**的闭环：

1. **席位与执行端解耦**：中台只识别**审阅席**与**交付席**两个**席位**以及统一的**工作包**协议，不绑定具体工具。
2. **WBS 并行与物理隔离**：**需求单**按有向无环依赖图（DAG）拆解为**工作包**；无依赖工作包在并发上限内并行派发，各自独占独立 `git worktree`；前置依赖通过**审阅席**验收且合入**集成分支**后才解锁下游；单包合入即删临时 worktree 与分支，收口时兜底清零。
3. **交工前置机械门禁**：**交付席**交工时由 Rust 中台先做确定性核验（干净提交、真实 diff 统计、`verify_cmd` 通过），低级失败直接退回自修，0 高阶 Token 浪费。
4. **零 Token 事件唤醒**：**审阅席**通过后台阻塞命令 `agent-hub wait` 监听 SSE，**交付席**（DSH）由 `dsh-hub-bridge` 插件监听 SSE 并原生创建/续推桌面可见会话，等待期均不消耗模型 Token。
5. **交工边界主动轮转**：每次**推进轮**交工时由 DSH 插件读取真实 Token 水位，达到 `400,000 tokens` 或满 `3` 个**推进轮**即在 DSH `550,464` 自动压缩线之前主动生成**接力单**并归档旧会话，下一轮自动拉起新会话接力并完整记录进**会话链**。
6. **可控红线与急停**：5 类人工介入红线自动冻结**工作包**并生成结构化**裁决单**进入 Web 看板「待裁决收件箱」；任意时刻支持单包或全局一键急停。

## User Stories

### 主人（人类）

1. 作为主人，我希望在**审阅席**桌面端聊透需求并确认原型后，只需一句话就将**需求单**、**蓝图**与 WBS 依赖图挂上看板启动自动推进，以便摆脱后续人肉搬运。
2. 作为主人，我希望能在本地 Web 看板直接手动录入**需求单**和**工作包**，以便有时不经聊天也能直接派发任务。
3. 作为主人，我希望在看板上按状态列一眼看清每个**需求单**下所有**工作包**的当前阶段、依赖解锁情况、并发运行数与**推进轮**计数，以便随时掌握全局进度。
4. 作为主人，我希望在**工作包**详情页看到只读**蓝图**、完整时间轴（派单、**交工单**、审阅裁定、批示）以及**会话链**（含每一任会话 ID、状态、Token 水位与**接力单**），以便随时切回 DSH 桌面端打开原会话审阅完整思考与工具调用过程。
5. 作为主人，我希望所有需要我拍板的事项都以结构化**裁决单**汇总在「待裁决收件箱」（写清卡点、备选方案、**审阅席**建议），以便我花十几秒做出批复并立刻恢复流水线。
6. 作为主人，我希望批复**裁决单**时能选择不同动作（采纳方案、补充批示、更新**蓝图**、放行高风险变更、重置重试计数继续推进，或取消该**工作包**），以便灵活处理各种意外分叉。
7. 作为主人，我希望随时在看板一键触发单个**工作包**或全局的急停暂停（`PAUSED`）并在排查后恢复，以便在发现方向偏离时立刻止损。
8. 作为主人，我希望在**需求单**全部**工作包**完成或被主动取消后，系统完成收口并保证临时 worktree 与临时分支 0 残留，以便本地仓库长期整洁。
9. 作为主人，我希望未来可以把任意**席位**切换给另一款更强的**执行端**而无需修改 `agent-hub` 核心逻辑，以便不被单一厂商或客户端锁定。
10. 作为主人，我希望当某个**执行端**不支持自动唤醒（例如纯官方 ChatGPT 桌面/网页端）时，仍可将其用于前期**蓝图**讨论或人工二审，而不阻塞自动化主闭环。

### 审阅席（Architect）

11. 作为**审阅席**，我希望通过统一接口创建**需求单**、锁定**蓝图**、批量提交带依赖关系的**工作包**（自动校验 DAG 无环），以便快速发起可并行推进的研发计划。
12. 作为**审阅席**，我希望启动后台阻塞命令 `agent-hub wait` 进入 0 Token 休眠，只在有**交工单**到达或触发需介入事件时被秒级唤醒，以便最大限度节省高阶额度。
13. 作为**审阅席**，我希望被唤醒时只收到精简的**交工单**（摘要、真实变更统计、验证结果、疑问清单），而不是冗长的终端过程日志，以便保持高阶判断力与上下文预算。
14. 作为**审阅席**，我希望审阅通过后调用裁定接口，由中台自动尝试合入**集成分支**、清理临时 worktree 并在前置依赖全满足时自动解锁下游**工作包**，以便无需手动编排顺序。
15. 作为**审阅席**，我希望审阅发现偏差时能提交结构化打回意见开启下一**推进轮**，由中台自动通知**交付席**续推或接力，以便持续纠偏直至达标。
16. 作为**审阅席**，我希望在发现**蓝图**缺口或高风险敏感改动时能主动发起**裁决单**并暂停对应**工作包**，以便绝不越权替主人拍板。
17. 作为**审阅席**，我希望当中台累计审阅裁定达到提醒阈值（约 10 轮）时在 review 响应与状态快照中收到换班提示（`architect_review_count` / `architect_rotate_hint`），因为全部状态都在中台中，新会话挂载同一**需求单**即可 1 秒无缝接班。

### 交付席（Lead）

18. 作为**交付席**，我希望就绪的**工作包**能被桥接插件自动领取并在独立 `git worktree` 中以原生桌面会话启动（完整继承 MCP、Skills 与子 Agent 派发能力，且拥有清晰 UI 标题并归属对应 workspace），以便像人类直接指派一样完整履行编码主管职责。
19. 作为**交付席**，我希望通过绑定真实会话身份的原生工具读取当前**工作包**详情、只读**蓝图**、最新**接力单**与历史审阅意见，以便精准掌握上下文而不越界改动**蓝图**。
20. 作为**交付席**，我希望完成实现并提交代码后调用交工工具提交**交工单**，由中台自动执行确定性机械门禁校验；若未通过则返回具体失败原因供我原地自修，以便快速消灭编译/单测低级错误。
21. 作为**交付席**，我希望同一**工作包**收到打回意见或解冲突请求时，若当前会话仍活跃则直接通过 `followup` 在原会话续推（运行中自动排队），以便保留刚刚建立的代码上下文。
22. 作为**交付席**，我希望在交工边界检测到上下文达到 `400,000 tokens` 或本会话已推进满 `3` 轮时，被提示趁清醒输出结构化**接力单**并归档当前会话，下一轮自动由新会话带着**接力单**接力，以便长程任务绝不因上下文膨胀或自动压缩失真而跑偏。
23. 作为**交付席**，我希望在遇到无法自行消化的需求歧义或外部阻碍时，能主动调用升级工具生成**裁决单**并挂起等待主人指示，以便不盲目猜需求或陷入死循环。

### 系统与看门狗

24. 作为系统，我希望在**工作包**通过审阅后合入**集成分支**遇到 Git 冲突时，先自动把冲突信息退回**交付席**尝试解决 1 轮，仍失败再生成**裁决单**交主人处理，以便既提高自愈率又防止无限卡死。
25. 作为系统，我希望在**交付席**会话出现异常报错（`turn/end (error)` / `agent/error`）、挂起等待人工输入（`pendingInput` 含 `approval` 或 `question`）或单轮超过 `25` 分钟无进展时，自动生成**裁决单**并标注明确原因，以便绝不悄无声息地死锁。
26. 作为系统，我希望在**交付席**同一**工作包**连续机械门禁失败满 `3` 次或被**审阅席**打回满 `3` 轮时自动熔断并生成**裁决单**，以便杜绝死循环消耗额度。
27. 作为系统，我希望严格拒绝任何对**蓝图**的未经主人裁定修改，拒绝绕过依赖解锁或突破 `max_concurrency` 上限的派发，以便确保全局不变量不被任意**执行端**破坏。

## Implementation Decisions

### 1. 系统模块划分

- **`agent-hub`（Rust 单二进制 + SQLite WAL）**：
  - **Domain & Scheduler 内核**：维护**需求单**、**蓝图**只读守卫、**工作包**状态机、WBS DAG 无环校验、依赖解锁与并发槽位调度（默认 `max_concurrency = 3`）、5 条**裁决单**红线判定。
  - **Persistence 层**：SQLite（开启 WAL 模式与外键约束），单文件零外部运维依赖。
  - **Git & Gate 执行器**：基于本机 `git` 管理**集成分支**、每**工作包**独立 `git worktree` 创建/合入/冲突检测/两级清理，以及交工前置机械门禁（干净工作区 + 新 commit + 真实 `git diff --stat` + 实跑 `verify_cmd`）。
  - **HTTP + SSE 服务与内嵌 Web 看板**：仅绑定 `127.0.0.1`（默认端口配置化）；提供完整 REST API、SSE 事件流（含 `Last-Event-ID` 断点续传或启动全量状态对账），并将轻量单页看板静态资源编译嵌入二进制。
  - **MCP Server（stdio）**：薄代理本地 HTTP API，供 Antigravity 等外部**执行端**挂载使用。
  - **CLI 入口**：提供 `serve`、`mcp`、`wait`、`status`、`pause`、`resume`、`cleanup` 子命令。
  - **`Notifier` 扩展接口**：预留可插拔 Trait，v1 提供空实现（仅落日志与看板），为 v2 接入企微/QQ 通知预留稳定接缝。
- **`dsh-hub-bridge`（DSH Cordis Host 插件）**：
  - 纯代码常驻监听 `agent-hub` SSE 事件流，调度原生 DSH 会话创建、续推、交工边界水位检测与**接力单**轮转、生命周期/阻塞看门狗，并向 DSH 注册原生 Host Tool 供会话内 Agent 调用。
- **通用角色 Skills**：
  - `hub-architect`（约束**审阅席**的蓝图锁定、拆单规范、`agent-hub wait` 用法、精简证据审阅与 10 轮换班提示）；
  - `hub-tech-lead`（约束**交付席**的上下文读取、只读蓝图红线、机械门禁自修、交工与**接力单**模板）。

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
                                                     ▼       │ 或 冲突自解 (1轮)
                                              [GATE_CHECKING]│
                                                │ 通过       │
                                                ▼            │
                                              [IN_REVIEW] ───┘
                                                │ 通过
                                                ▼
                                              [MERGING] ──冲突(首轮)──▶ [IN_DEV]
                                                │ 合入成功 + 即时清理worktree
                                                ▼
                                              [DONE]

  旁支状态：
  · 触发 5 条红线任一 ──▶ [BLOCKED_ON_HUMAN] (绑定待批 Decision；主人批复后按动作回到对应状态)
  · 主人急停         ──▶ [PAUSED] (冻结自动派发/唤醒/流转，恢复后回到暂停前状态)
  · 主人取消         ──▶ [CANCELLED] (清理对应 worktree 与临时分支)
```

### 3. 核心逻辑数据模型

- **`initiatives`（需求单）**：唯一编码（如 `REQ-001`）、标题、目标仓库绝对路径、基准分支、**集成分支**名（`hub/<req-id>`）、**蓝图** Markdown 正文与版本号、全局状态（`ACTIVE / PAUSED / COMPLETED / CANCELLED`）、并发上限、创建时间与更新时间。
- **`work_packages`（工作包）**：**全局唯一**编码（`code` 在整个库范围内 `UNIQUE`，不是需求单内唯一；推荐带需求单前缀如 `WP-UPG-01`，与任一已有工作包重复（含跨需求单）返回 `409`）、所属**需求单**、标题、目标描述、改动边界 `scope`、禁止触碰项 `non_goals`、验收命令 `verify_cmd`、是否标记高风险、当前状态、暂停前状态、当前**推进轮** `review_round`、机械门禁连续失败次数 `gate_failures`、合入冲突已重试次数 `conflict_retries`、worktree 路径、临时分支名、最后进度心跳时间。
- **`work_package_deps`（WBS 依赖边）**：`(work_package_id, depends_on_id)` 复合主键；写入时必须执行拓扑排序 / DFS 无环校验，且禁止跨**需求单**成环。
- **`timeline_events`（时间轴）**：自增序号（同时作为 SSE `id` 支持对账）、所属**需求单**/**工作包**、事件类型（派单 / 交工单 / 门禁失败 / 审阅通过 / 审阅打回 / 合入成功 / 合入冲突 / 接力单 / 裁决单 / 人工批示 / 状态变更）、来源**席位**与 `session_id`、精简结构化 JSON 载荷、时间戳。
- **`session_chain`（会话链）**：`(work_package_id, seq)`、**执行端**标识（如 `dsh`、`antigravity`）、真实 `session_id`、**席位**、会话状态（`ACTIVE / ROTATED / FAILED / CANCELLED`）、最近上报 `token_used`、该会话累计推进轮数 `rounds_in_session`、起止时间。
- **`handoffs`（接力单）**：所属**工作包**、来源 `session_id`、版本号、当前进度摘要、已改文件列表、关键决策与取舍、剩余问题与风险、下一步行动指引、创建时间。
- **`decisions`（裁决单）**：唯一编码、所属**工作包**、触发红线类型（5 类枚举）、阻塞背景摘要、备选方案列表、**审阅席**建议、状态（`OPEN / RESOLVED`）、主人批复动作与意见、创建时间与解决时间。

### 4. 统一契约接口

- **HTTP API 与 SSE**：
  - 需求单：`POST /api/initiatives`、`GET /api/initiatives`、`GET /api/initiatives/:id`、`PUT /api/initiatives/:id/blueprint`、`POST /api/initiatives/:id/lock-blueprint`、`GET /api/initiatives/:id/timeline`、`POST /api/initiatives/:id/complete`、`POST /api/initiatives/:id/cancel`、`POST /api/initiatives/:id/cleanup`
  - 工作包与 WBS：`GET /api/work-packages`、`GET /api/initiatives/:id/work-packages`、`POST /api/initiatives/:id/work-packages`（支持批量建包 + 依赖边，事务内校验 DAG）、`GET /api/work-packages/:id`、`POST /api/work-packages/:id/claim`、`POST /api/work-packages/:id/submit`、`POST /api/work-packages/:id/review`、`POST /api/work-packages/:id/escalate`、`POST /api/work-packages/:id/heartbeat`、`POST /api/work-packages/:id/pause`、`POST /api/work-packages/:id/resume`、`GET /api/work-packages/:id/timeline`。`POST /api/work-packages/:id/review` 的响应在工作包字段之外返回 `action`、`merge`、`decision`，并追加 `architect_review_count`（中台累计审阅裁定轮数）与 `architect_rotate_hint`（累计达到 `architect_rotate_hint_rounds` 时为 `true`）
  - 会话与接力单：`GET /api/work-packages/:id/sessions`（返回 `sessions` 与 `should_rotate`）、`POST /api/work-packages/:id/sessions`（注册/更新状态与 token）、`GET /api/work-packages/:id/handoffs`、`POST /api/work-packages/:id/handoffs`、`GET /api/work-packages/:id/handoffs/latest`
  - 裁决单与控制：`GET /api/decisions`、`POST /api/decisions/:id/resolve`、`POST /api/control/pause`、`POST /api/control/resume`、`GET /api/status`（保持 `StatusSummary` 既有字段不变，HTTP 响应以 `#[serde(flatten)]` 追加 `sse_subscribers`：当前活跃 SSE 订阅连接数，随 `EventBus` 订阅的创建与释放实时计数；另返回 `architect_review_count` 与 `architect_rotate_hint`。审阅裁定轮数按已持久化的 `review_approved` / `review_rejected` 事件累计，每次 `approve` 或 `reject` 记一轮，跨工作包、跨服务重启保留；达到 `architect_rotate_hint_rounds`（默认 10）后 `architect_rotate_hint` 为 `true`）
  - 事件流：`GET /api/events`（SSE，携带单调递增事件 ID，支持按 `initiative`、`work_package`、`seat`、`event_type` 过滤）
- **MCP Server（`agent-hub mcp`）**：向外部**审阅席**提供 11 个薄代理工具：`hub_create_initiative`、`hub_upsert_work_packages`（v1 仅原子批量创建，重复 code 返回 409）、`hub_get_initiative`、`hub_lock_blueprint`、`hub_list_work_packages`、`hub_get_work_package`、`hub_get_work_package_timeline`、`hub_review_work_package`、`hub_create_decision`、`hub_list_decisions`、`hub_complete_initiative`。`hub_lock_blueprint` 代理 `POST /api/initiatives/:id/lock-blueprint`；`hub_list_work_packages` 的 `initiative_id` 省略时列出全部工作包；`hub_get_work_package_timeline` 代理 `GET /api/work-packages/:id/timeline`，返回 `{ work_package_id, latest_submission, events }`：`latest_submission` 是最近一条 `submission_received` 事件的 `payload`（无则 `null`），`events` 按时间升序取最后 `limit` 条（默认 20，最多 100）。
- **CLI（`agent-hub`）**：`serve`、`mcp`、`wait`（阻塞订阅 SSE，匹配条件即输出精简 JSON/Markdown 摘要并以退出码 `0` 退出；全局急停或超时可返回区分退出码）、`status`、`pause`、`resume`、`cleanup`。
- **DSH 原生 Host Tool（`dsh-hub-bridge`）**：`hub_get_context`（返回蓝图 + 工作包 + 最新接力单 + 最新打回/门禁意见）、`hub_submit`（交工触发机械门禁）、`hub_save_handoff`（保存接力单并触发旧会话归档标记）、`hub_escalate`（主动发起裁决单）。所有调用自动附带 `exec.agent?.id` 供中台核验会话绑定一致性。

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
  - `max_conflict_retries = 1`
  - `handoff_token_threshold = 400_000`
  - `handoff_round_threshold = 3`
  - `stall_timeout_minutes = 25`
  - `architect_rotate_hint_rounds = 10`
- **阈值配置来源与优先级**（8 项阈值全部可覆盖，优先级从高到低）：
  1. **CLI**：`agent-hub serve` 的 `--max-concurrency`、`--max-review-rounds`、`--max-gate-retries`、`--max-conflict-retries`、`--handoff-token-threshold`、`--handoff-round-threshold`、`--stall-timeout-minutes`、`--architect-rotate-hint-rounds`；`--config <PATH>` 指定配置文件。
  2. **环境变量**：`AGENT_HUB_MAX_CONCURRENCY`、`AGENT_HUB_MAX_REVIEW_ROUNDS`、`AGENT_HUB_MAX_GATE_RETRIES`、`AGENT_HUB_MAX_CONFLICT_RETRIES`、`AGENT_HUB_HANDOFF_TOKEN_THRESHOLD`、`AGENT_HUB_HANDOFF_ROUND_THRESHOLD`、`AGENT_HUB_STALL_TIMEOUT_MINUTES`、`AGENT_HUB_ARCHITECT_ROTATE_HINT_ROUNDS`；未传 `--config` 时可用 `AGENT_HUB_CONFIG` 指定配置文件路径。内嵌桌面端启动时也读取这些环境变量与 `AGENT_HUB_CONFIG`。
  3. **配置文件**：TOML（默认；`.json` 后缀按扁平 JSON 对象解析），示例 `max_concurrency = 4`。键名与 `HubConfig` 字段一致，只写需要覆盖的字段；未知键、非整数、负数一律报错。
  4. **默认值**：以上来源均未覆盖的字段使用上表默认值。
  合并后执行启动校验：8 项阈值必须全部为正整数（`!= 0`）。`agent-hub serve` 在绑定端口与打开数据库之前校验，内嵌桌面端在打开数据库前校验；配置文件不可读、格式错误、未知键、类型错误或任一阈值为 0 时 `serve` 以非 0 退出并输出 `invalid hub configuration: ...`，不会带着失效的门禁启动。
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
- **水位读取与轮转时机**：每次交工成功后读取 `ctx.tokenMeter.measure(session).totalTokens`（与 `rounds_in_session` 共同判断 `>= 400_000` 或 `>= 3`）；超线则向当前会话发最后一条 `followup` 要求调用 `hub_save_handoff` 保存**接力单**，完成后将该会话标为 `ROTATED`，下一轮改为 `create` 新会话并注入**接力单**。
- **插件安装与重载**：作为本地 npm bundle 包通过 DSH 插件安装器以 `link:` 方式安装到 profile，不直接手改 profile 配置或核心 `app.asar`。

### 7. 五条裁决单红线

以下任一条件触发时，对应**工作包**自动转入 `BLOCKED_ON_HUMAN` 并生成结构化**裁决单**：

1. **返工/门禁熔断**：同一**工作包**审阅打回达 `max_review_rounds`（3）或机械门禁连续失败达 `max_gate_retries`（3）；
2. **蓝图越界**：任一**席位**上报发现**蓝图**未覆盖的分叉或必须修订**蓝图**；
3. **合入冲突失败**：**集成分支**合入冲突经**交付席** 1 轮自解后仍失败；
4. **执行端异常/阻塞/超时**：DSH `turn/end (error)`、`pendingInput`（`approval` / `question`）或超过 `stall_timeout_minutes`（25 分钟）无心跳进展；
5. **高风险红线**：**工作包**被标记为高风险变更，验收合入前须主人显式放行。

## Testing Decisions

### 什么构成好测试

- 只验证外部可观测行为（状态机流转、真实 Git 分支与 worktree 状态、HTTP/SSE/MCP/CLI 协议响应、事件顺序与退出码），不绑定私有函数与内部实现细节。
- 测试完全隔离在临时目录与临时 SQLite 数据库中，使用真实 `git` 仓库与可控 `verify_cmd`，可重复、确定性高、运行快。

### 三大高阶测试接缝（Testing Seams）

1. **Seam 1 — Hub 端到端集成接缝（核心接缝）**：启动真实 `agent-hub` HTTP/SSE/SQLite 服务与真实临时 Git 仓库，验证 WBS DAG 无环校验、并行解锁与并发上限、worktree 隔离创建、机械门禁（脏工作区 / 无新 commit / `verify_cmd` 非 0 拦截 3 次熔断）、**审阅席**打回与通过、合入冲突退回 1 轮与升级**裁决单**、单包合入即清与需求收口兜底清零、5 类**裁决单**触发与批复恢复、全局/单包急停、**蓝图**只读保护。
2. **Seam 2 — CLI 与 MCP 契约接缝**：针对运行中的测试态 `agent-hub serve`，拉起真实 `agent-hub wait` 子进程和 `agent-hub mcp` stdio 会话，验证 0 Token 阻塞等待在目标事件到来时立即唤醒并输出精简摘要、急停/超时退出语义、以及 MCP 工具的参数校验与错误传递。
3. **Seam 3 — `dsh-hub-bridge` 桥接插件接缝**：构建轻量 Fake Cordis `ctx`（模拟 `agents`、`agentPresets`、`sessionTitle`、`workspace`、`tokenMeter`、`sessionController`、`tools` 与事件总线）连接 Mock `agent-hub` HTTP/SSE 服务，验证 `fetch` SSE 解析与断线重连、`create`/`mount('standard')`/`rename`/`attachSession`/`followup` 调用链、运行中排队、`400K` 与 `3` 轮边界触发写**接力单**并归档切换新会话、`turn/end (error)` 与 `pendingInput` 看门狗上报、以及 `hub_*` 原生工具自动绑定 `exec.agent.id`。

### 先例与运行环境

- 本子项目为新建独立 Rust + DSH 插件工程，仓库内暂无 Rust 测试先例。
- 本机已核实具备 `rustc 1.100.1` / `cargo 1.100.1` 以及 Node 24 / DSH `0.4.0-alpha.1` Desktop profile 环境。

## Out of Scope

- IM 通知推送（企业微信 / QQ）与手机端双向批复（v1 仅预留 `Notifier` 接口，留待 v2 接入）。
- 对封闭的 ChatGPT 官方桌面端 / 网页端实施 UI 自动化点击、脚本注入或爬虫轮询。
- 多用户认证、权限体系、公网暴露与云端多租户部署（v1 严格仅限本机 `127.0.0.1` 单人使用）。
- 自动 `git push` 到远端仓库、自动创建 PR 或未经主人显式确认将**集成分支**合入主干分支。
- 修改 DSH 核心安装文件（`app.asar`）或篡改内置压缩器源码。

## Further Notes

- **技术核实基线**：针对 DSH `0.4.0-alpha.1` Desktop profile 只读核实的桥接调研记录（2026-12-24）。
- **本地文档落盘说明**：因 `agent-hub` 为新建本地子项目，尚未配置外部 Issue Tracker，本全局 SPEC 直接落盘为仓库内权威文档；若后续希望接入外部 Issue Tracker 发布，可按需运行 `/setup-matt-pocock-skills`。
- **分阶段推进**：完整 WBS 拆解及 Phase 1（`WP-01`）编码派发指令见 [WBS.md](./WBS.md)。
