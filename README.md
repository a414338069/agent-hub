# Agent Hub

Agent Hub 是本机运行的多执行端研发协同工具：主人定蓝图、拍板、验收，审阅席负责拆 WBS、审阅裁定，交付席在独立 worktree 里实现、自测并过机械门禁。默认只监听 `http://127.0.0.1:7788`，**永不自动 `git push`，也不替你合并主干**。

## 产品定位与双席架构

Agent Hub 把**席位**和**执行端**解耦：席位规定职责，执行端只是入驻席位的客户端。核心是 Rust 单二进制、SQLite WAL、内嵌 Web 看板、桌面托盘端，以及四套内嵌桥接（`dsh-hub-bridge` / `pi-hub-bridge` / `codex-hub-bridge` / `claude-hub-bridge`）。v0.6.0 起服务端内置**本地 Worker 托管器**，可直接拉起并保活 Pi Agent / Codex CLI / Claude Code 的桥接 Worker。

| 角色 | 默认执行端与入口 | 职责 |
|---|---|---|
| 主人（你） | 看板 / 悬浮窗 / DSH 会话 | 起点定蓝图，红线点拍板（技术项先由审阅席处置），终点验收合主干 |
| 审阅席（Architect） | 工作流编队可选 5 端（Antigravity / DSH Desktop / Pi Agent / Codex / Claude Code）+ `hub-architect` Skill + 13 个 `hub_*` MCP 工具（也兼容其他 MCP 客户端） | 拆 WBS、锁蓝图、低 Token `wait` 休眠、审阅 `approve / reject`、自主处置 ARCHITECT 层级技术裁决、升级裁决单 |
| 交付席（Lead） | 自动交付执行池四端：DSH Desktop + `dsh-hub-bridge`、Pi Agent + `pi-hub-bridge`、Codex（Desktop / CLI）+ `codex-hub-bridge`、Claude Code + `claude-hub-bridge`，四端均可入池；配 `hub-tech-lead` Skill + 4 个 `hub_*` 交付工具 | 自动认领、独立 worktree 实现与自测、交工过机械门禁、按水位保存接力单 |
| Agent Hub 中台 | `agent-hub.exe` / 桌面端（含本地 Worker 托管器） | 需求单与 WBS DAG 调度、持久化、SSE 推送、Git 隔离与清理、机械门禁、MCP 代理、托管 CLI 桥接 Worker |

主链路：`需求单 → 只读蓝图 → 工作包（独立 worktree）→ hub_submit 机械门禁 → 审阅 approve → 集成分支 hub/<REQ> → 人工最终验收`。工作包卡住或遇到蓝图未覆盖的分叉时，会生成结构化裁决单：纯技术/环境故障先由审阅席在预算内自主处置（默认每工作包最多 2 次），超出预算或遇到蓝图越界、审阅打回熔断、DSH 弹窗阻塞、高风险等主人层红线时才进入「待主人拍板」；审阅席升级时生成「人话视图」（发生了什么 / 影响范围 / 为什么需要你拍板 / 选项后果）。

## v0.7.1 补丁更新

- **真实 Git 主干合入探测（`MainMergeStatus`）**：已收口（`COMPLETED`）需求单由后端在释放 SQLite 读锁后批量探测本地 Git 真实状态（`merged` / `pending` / `unknown`），并按规范化仓库路径去重；对已删除的集成分支回退 `git log --fixed-strings --grep` 识别合入记录，Windows 下复用 `CREATE_NO_WINDOW` 静默执行。
- **Ref 指纹内存缓存（`MainMergeProbeCache`）**：缓存结果以 `refs/heads/<base>`、`refs/heads/<integration>`、`packed-refs` 与 `reftable/tables.list` 文件指纹 + 60s TTL 失效，合并/删分支/删仓库即时更新，热调用耗时从 ~1.25s 降至 ~10ms。
- **完成态文案降噪**：工作包完成态简化为「已合入集成分支」（所属需求单确认已合入主干时升级为「已合入主干」），需求单徽标按实测状态动态显示「已合入主干」/「已收口 · 待合入主干」/「已收口」。
- **版本统一 0.7.1**：`Cargo.toml`、`Cargo.lock`（仅 root `agent-hub` 条目）、四个桥接 `package.json` 与 `scripts/agent-hub.iss` 统一为 `0.7.1`。

## v0.7.0 新特性

- **多套工作流编队（`WorkflowProfile`）**：执行端装配升级为「工作流编队（可自由新增多套）+ 执行端底座装配（每个客户端只装一次）」双层结构。每套编队 = 1 个审阅席 + 1~N 个交付席，全部 5 端（Antigravity / DSH Desktop / Pi Agent / Claude Code / Codex）均可作审阅席，允许同一客户端跨套复用与同端双席（如「纯 DSH 闭环」「纯 Pi 闭环」）。新增 `GET/PUT /api/harness/profiles` 读写命名编队：`GET` 返回 `{profiles, seats, prefs_path}`，`PUT` 接受 `{profiles: [...]}` 或裸数组并保留其它偏好；列表第一套为默认编队（缺省 `id="default"`、名称「默认编队」）。缺 `profiles` 的旧 `harness-prefs.json` 自动合成 1 套默认编队保持向后兼容；`profiles` 非空时有效交付席池 `effective_tech_leads()` 取全部编队 `delivery_harnesses` 的有序去重并集，确保本地 Worker 托管器自动维持所有被引用 CLI 交付席在线。`PUT /api/harness/profiles` 校验至少 1 套、名称非空、id 唯一（留空按名称生成）、交付席去重保序且至少 1 项；非法请求返回 `400` 且不改动已存偏好；`PUT /api/harness/seats` 未带 `profiles` 时保留已有自定义编队。
- **全 5 端审阅席 MCP 原生装配（补齐 DSH Desktop 与 Pi Agent）**：DSH Desktop 作为审阅席时读写 `<dsh_home>/profiles/desktop/cordis.patch.yml` 中 `@deepseek-ai/dsh-mcp-manager/server` 的受管围栏块（`# >>> agent-hub-mcp (managed by Agent Hub) >>>` … `# <<< agent-hub-mcp <<<`，YAML 单引号路径、原子写、写前 `.bak` 备份），`probe` 同时兼容识别手动在 DSH UI 添加的 `agent-hub` 条目；DSH 交付席装配/卸载仍不触碰 `cordis.patch.yml` 与 `package.json`。Pi Agent 作为审阅席时读写 `<pi_agent_dir>/mcp.json` 的 `mcpServers["agent-hub"]`（`exposure: "direct"`，保留其他条目并做 `.bak` 备份）；Pi 交付席仍只管理 `hub-tech-lead` 与 `pi-hub-bridge` 扩展，不写 `mcp.json`。Antigravity / Codex / Claude 的审阅席 MCP 装配路径保持既有契约；各桥接运行期嵌入文件数保持不变：DSH 17、Pi 10、Codex 9、Claude 9。
- **需求单编队快照与认领硬拦截**：SQLite Migration 7 仅对 `initiatives` 做可空列增量迁移（`profile_id` / `profile_name` / `architect_harness` / `delivery_harnesses`）。建单（`POST /api/initiatives` / `hub_create_initiative`）与切换（`PATCH /api/initiatives/:id`）时按编队快照审阅席与允许的交付席列表，并广播 `initiative_routing_updated` SSE；`POST /api/work-packages/:id/claim` 对非允许交付席（含不带 `harness` 的匿名认领）返回 HTTP `403` 硬拦截；旧需求单 `delivery_harnesses IS NULL` 不设限保持兼容。
- **四端桥接路由预过滤与同端双席隔离**：DSH / Pi / Codex / Claude 四套桥接在抢单前按需求单 `delivery_harnesses` 预过滤，并监听 `initiative_routing_updated` 重新平衡；`delivery_harnesses` 缺失或为空的历史需求单保持兼容放行。同端双席场景下，`dsh-hub-bridge` 在托管 `[WP-*]` 会话的 `tools.guard` 中阻止调用审阅席 MCP 工具（用户手开的非 `[WP-*]` 会话不受限），`pi-hub-bridge` 启动 `pi --mode rpc` 交付子进程时传入 `--exclude-tools mcp__agent-hub__*`（保留其他 MCP 与 4 个交付工具）。
- **审阅席 MCP 由 12 个扩展为 13 个工具**：新增 `hub_list_profiles`（无入参、拒绝多余字段，薄代理 `GET /api/harness/profiles`）；`hub_create_initiative` 支持可选 `profile_id`（编队 id 或显示名，按 id 优先、再按显示名精确匹配）与 `delivery_harnesses`（覆盖编队交付席列表，取值限 5 端且至少 1 项）。`hub-architect` Skill 同步更新为 13 个 MCP 工具，并约定**多套工作流编队识别**：开场带编队口令（`你是 Agent Hub【〈编队名〉】编队的审阅席，本次需求按该编队推进。`）直接匹配编队；未指定且 `hub_list_profiles` 返回多套编队时，先向主人列出编队并询问选择，得到答复后再建单。
- **看板侧边栏开关、双层装配与编队切换**：Topbar 最左固定 `◧` 侧边栏开关（`Ctrl+B`，输入框内不触发），移除侧边栏 `<` 与顶部 `≡ 需求单`，修复「全部全部」→「全部需求」；执行端装配弹窗改为「工作流编队（可自由新增多套）」+「执行端底座装配（每个客户端只装一次）」双层，支持新建/编辑/复制/删除/设为默认编队与复制开场口令；需求单卡片与工具栏展示编队胶囊，新建需求单弹窗可选择编队，卡片/工具栏可切换编队或仅覆盖交付席（`PATCH /api/initiatives/:id`）。
- **高并发 WBS 拆单规范、双席 Skill 升级与冲突自解次数调宽**：`hub-architect` Skill 阶段 0 新增**契约先行**（跨模块共享 API 路径 / JSON 字段 / 事件名在蓝图正文写死，解除前端 / 桥接等后端的假依赖）与**WBS 并行度自检**（呈报 WBS 必须显式标出首波并行数 `RootCount` 与关键路径波次 `Waves`，并逐条核验每条 `depends_on` 是否离开它就无法实现或无法跑通 `verify_cmd`）；拆单规则重构为 4 条高并发铁律（① 默认并行，只加真阻塞边，严禁因可能改到同一文件或可能 Merge Conflict 把可并行任务串行化；② 优先垂直切片；③ 公共强前置极薄化（Expand 思路：极轻最小可编译骨架根包快速合入释放宽并行）；④ 消灭无扇出的 1→1 串行链）；`hub_create_initiative` 示例不再锚定 `max_concurrency=1`，改为按首波并行数设置或省略默认 `3`。`hub-tech-lead` Skill 在「实现、自检与交工」与「合入冲突」强调高并发退回解冲突时先 `git merge <integration>` 同步最新集成分支再重跑 `verify_cmd` 到绿后提交，降低二次冲突概率；默认 `max_conflict_retries` 由 `1` 提升为 `3`，前 3 次冲突退回 `IN_DEV` 自解，第 4 次冲突才进入 `BLOCKED_ON_HUMAN` 并生成 `MERGE_CONFLICT` 裁决单。
- **版本统一 0.7.0**：`Cargo.toml`、`Cargo.lock`（仅 root `agent-hub` 条目）、四个桥接 `package.json` 与 `scripts/agent-hub.iss` 统一为 `0.7.0`；v0.4 / v0.5 / v0.6 历史特性与契约段落保持不变。

## v0.6.1 新特性

- **收口自动同步审阅席 Token**：需求单收口（`POST /api/initiatives/{id}/complete` / `hub_complete_initiative`）会在清理完成后自动以只读、尽力而为方式扫描 Antigravity `transcript.jsonl` 并写入双席 Token 账本，失败仅记录告警、不阻塞收口；同时在工作包详情「双席 Token 账本」区块与需求单详情抽屉补齐手动同步入口。
- **运行中调整并发上限**：新增 `PATCH /api/initiatives/{id}`（支持 `ACTIVE` / `PAUSED` 调整 `max_concurrency`），广播 `initiative_concurrency_updated` SSE 事件；DSH / Pi / Codex / Claude 四套桥接监听该事件后立即触发 `reconcile` 抢单。调低上限为软上限（不中断运行中工作包，仅限制新认领）。看板工具栏与需求单详情抽屉点击并发即可弹窗调整。
- **GitHub 自动发布工作流**：新增 `.github/workflows/release.yml`，推送 `v*` tag 时自动构建 Windows 安装包 + 便携包与 macOS Universal 制品（macOS 构建暂设 `continue-on-error: true`）并发布至 GitHub Releases。

## v0.6.0 新特性

- **本地 Worker 托管器**：Rust `src/runner/` 随内嵌桌面端的服务生命周期运行，按交付席池 `tech_leads` 自动拉起并保活 Pi Agent / Codex CLI / Claude Code 的桥接 Worker（DSH Desktop 仍由自身插件运行）；`--smoke` 禁用托管器、不拉起外部 Worker。仅当对应执行端在 `tech_leads` 中、用户未暂停、桥接已释放且 `node` 与对应 CLI 均已探测时自动静默启动；取消勾选或退出 Hub 会优雅回收整棵进程树。托管偏好（模型 `model`、思考深度 `thinking_effort`、权限档位 `permission_mode`、暂停 `paused`）持久化在 `harness-prefs.json` 的 `runner_configs.{pi_agent,codex_cli,claude_code}`，点「保存席位指派」后平滑重启生效。
- **托管状态与可靠性**：状态为 `running`（托管运行中）/ `paused`（已暂停）/ `stopped`（未启用）/ `missing_prereq`（缺少前置）/ `missing_bridge`（缺少前置，桥接未释放）/ `crashed`（启动异常）；异常退出按 `2s → 5s → 15s` 退避重启，连续失败 5 次熔断为「启动异常」。stdout / stderr 环形日志保留最近 100 行供行内「查看托管日志」查看。Windows 以 `CREATE_NO_WINDOW` 无黑框启动，并用 Job Object `KILL_ON_JOB_CLOSE` 防孤儿；macOS / Unix 使用独立进程组，停止时先 `SIGTERM`、宽限 5 秒后 `SIGKILL`。Hub 始终持有 Worker stdin 匿名管道写端作为生命线，Hub 崩溃时 Worker 读到 EOF 自退。
- **Codex 双轨（审阅席 MCP + 交付席自动抢单）**：行标签「Codex（Desktop / CLI）」。目录优先级：用户自定义 `codex_home` > 环境变量 `CODEX_HOME` > `~/.codex`；配置文件 `<codex_home>/config.toml`，审阅席把 `[mcp_servers.agent-hub]` 无损写入并保留用户 `openai_base_url` / `model_providers`，Skill 写入 `<codex_home>/skills/`。交付席额外释放 9 个内嵌 `codex-hub-bridge` 运行期文件到 `<local_appdata>/agent-hub/codex-hub-bridge/`（Windows `%LOCALAPPDATA%`；macOS `~/Library/Application Support`），装配状态以 `WorkerStatus{dir,installed,files,released}` 展示。Bridge 通过 SSE `?client=codex_bridge` 自动抢单，`claimed_harness: "codex_cli"`，会话链 `harness: "codex"`，Token 账本 `harness: "codex_cli"`、`source: "exact_events"`，4 桶为 `input_tokens / cached_input_tokens / cache_write_input_tokens / output_tokens`（output 已含 reasoning，不重复相加）。协议上保留用户 `config.toml`（不传 `--ignore-user-config`），以 `-c approval_policy="never"`、`-c sandbox_mode="<mode>"`（默认 `workspace-write`，UI 可切 `read-only` / `danger-full-access`）和 `-c mcp_servers.agent-hub.command/args` 指向 `agent-hub mcp --role lead --work-package-id <id> --session-id <sid> --url <url>`；Prompt 走 stdin `-`，首次 `codex exec --json --cd <worktree> ... -`，续推 `codex exec resume <thread_id> --json ... -`；解析 `thread.started` 与 `turn.completed.usage`，支持最新裁决置顶、水位轮转、DONE / CANCELLED 优雅退出与 stdin 生命线自退。
- **Claude Code 自动交付**：行标签「Claude Code」。目录优先级：用户自定义 `claude_config_dir` > 环境变量 `CLAUDE_CONFIG_DIR` > `~/.claude`；MCP 配置写入 `<claude_config_dir>/.claude.json`（未自定义时为 `~/.claude.json`），Skill 写入 `<claude_config_dir>/skills/`。交付席额外释放 9 个内嵌 `claude-hub-bridge` 运行期文件到 `<local_appdata>/agent-hub/claude-hub-bridge/`。Bridge 通过 SSE `?client=claude_bridge` 自动抢单，`claimed_harness: "claude_code"`，会话链 `harness: "claude"`，Token 账本 `harness: "claude_code"`、`source: "exact_events"`；只从 `type: "result"` 的 `result.modelUsage` 提取跨 `--resume` 累计 4 桶 `inputTokens / outputTokens（已含 thinkingTokens，不重复加）/ cacheReadInputTokens / cacheCreationInputTokens` 并幂等上报 `/api/usage/report`。协议上每工作包生成临时单包 MCP JSON，执行 `claude -p --output-format stream-json --verbose --strict-mcp-config --mcp-config <tmp> --permission-mode <mode>`（默认 `bypassPermissions`，UI 可切 `acceptEdits` / `auto` / `dontAsk`）`--disallowedTools AskUserQuestion --append-system-prompt <无人值守约束>`；Prompt 写入 `child.stdin` 后立即 `end`，续推带 `--resume <session_id>`；忽略可能全 0 的 `assistant.message.usage`，支持最新裁决置顶、水位轮转、DONE / CANCELLED 与 stdin 生命线自退。
- **执行端装配 UI 真相校准与托管控制台**：席位编排区明确区隔「自动交付执行池」（DSH Desktop / Pi Agent / Codex（Desktop / CLI） / Claude Code，全部带桥接自动抢单）与「手动 MCP 接入」（Antigravity，仅 MCP + Skill，不自动抢单）。Pi / Codex / Claude 详情内置**托管控制台**：实时托管状态徽标、模型 / 思考深度（effort）/ 权限档位配置并随「保存席位指派」平滑重启、一键暂停/恢复与重启、可折叠「查看托管日志」；降级手动启动命令保留在排障折叠区。Codex / Claude 详情展示 `CODEX_HOME` / `CLAUDE_CONFIG_DIR` 探测路径与自定义目录覆写、MCP 状态与桥接释放状态。普通浏览器或附着模式下（无桌面写令牌）所有写按钮与参数保存禁用并明确提示只读。
- **四端桥接徽标**：顶栏 / 悬浮窗徽标扩展为 DSH / Pi / Codex / Claude 四端，读取 `/api/status` 的 `sse_subscribers_by_client.{dsh_bridge,pi_bridge,codex_bridge,claude_bridge}`，由 SSE `subscribers_changed` 实时刷新；主看板顶栏按已勾选交付席或当前在线端紧凑展示、不挤爆，悬浮窗展示各端在线连接数。
- **macOS 支持**：GUI `.app` 启动时补全 PATH（登录 shell PATH 缓存 + `/opt/homebrew/bin`、`/usr/local/bin`、`~/.volta/bin`、`~/.local/bin`、`~/.nvm/versions/node/*/bin`）并透传给托管 Worker；macOS / Unix 使用独立进程组与 stdin 生命线。打包脚本在 `.app` 内随带 `dsh-hub-bridge`（17 个）、`codex-hub-bridge`（9 个）、`claude-hub-bridge`（9 个）三套运行期资产；四套桥接（含 10 个文件的 `pi-hub-bridge`）全部内嵌进二进制，由执行端装配在运行期释放到数据目录。详见 [macOS 打包与制品构建指南](docs/MACOS-PACKAGING.md)。

## v0.5.0 新特性

- **执行端装配按审定原型重设计**：弹窗顶部是席位编排区（审阅席单选 + 交付席执行池多选胶囊，实时展示单席串行 / 多 Runner 并发策略与保存按钮）；主体为 5 行紧凑清单（Antigravity / DSH Desktop / Pi Agent / Claude Code / Codex CLI），席位徽标跟随顶部编排，彻底移除 2×2 留白与卡片内重复席位下拉；每行用「详情 ▾」单行手风琴展开目录探测与卸载按钮，排障路径与降级/启动命令默认折叠在 `<details>` 中。Claude Code / Codex CLI / Antigravity 在池中标注「MCP」（MCP + Skill 接入，不后台抢单），DSH Desktop / Pi Agent 标注「自动抢单」。
- **多交付席执行池**：`tech_leads` 数组持久化多个交付席（至少 1 个，去重保序），`tech_lead` 镜像首项兼容旧客户端；工作包认领写入 `claimed_harness` 防跨端抢占；SSE 统计与 Token 账本新增 `pi_bridge` 与 `harness` 维度，看板与悬浮窗顶部桥接徽标（`DSH / Pi` 双端）分别展示在线/离线/未知。
- **Pi Agent 交付席插件 `pi-hub-bridge`**：面向 `@earendil-works/pi-coding-agent` 1.12+ 的零外部 npm 依赖组合——Pi Extension（注册 4 个原生 `hub_*` 工具、无人值守系统约束、`turn_end` 4 桶 Token 上报）与 Node 24 SSE/RPC 桥接 Worker（`?client=pi_bridge` 自动抢单、在 worktree 启动 `pi --mode rpc`、处理续推/裁决指令置顶/水位接力）。执行端装配会把 10 个内嵌运行期文件释放到 `<PI_AGENT_DIR>/extensions/pi-hub-bridge/`，做增量校验与卸载备份；`test/` 与 `test-kit/` 永不进入嵌入资产与安装包。
- **DSH 思考深度常驻配置**：`reasoningEffort` 在所有模型选择下常驻显示（含「跟随全局默认」单独覆盖与目录缺字段兜底），切换模型按 `high → medium → defaultEffort` 取智能默认，绝不误落 `low`。
- **发布收口**：版本号统一为 `0.5.0`（`Cargo.toml` / `Cargo.lock` / `dsh-hub-bridge/package.json` / `pi-hub-bridge/package.json` / `scripts/agent-hub.iss`）；Windows 打包脚本同时纳入 `dsh-hub-bridge`（17 个文件）与 `pi-hub-bridge`（10 个文件）运行期资产；`hub-tech-lead` Skill 补充子代理委派指引与 Pi Agent 交付席兼容说明。

## v0.4.0 新特性

- **两级裁决与权限硬隔离**：`ARCHITECT`（技术/环境故障）与 `HUMAN`（永远直达主人）两层路由；`hub_handle_technical_decision` 供审阅席处置技术裁决，`POST /api/decisions/:id/resolve` 硬拒绝 `mcp-architect` 客户端（403）；审阅席可原地升级主人并发出 `decision_escalated_to_human`。
- **统一水位阈值**：新增 `GET/PATCH /api/config` 并持久化 `handoff_token_threshold` 与 `handoff_round_threshold`，`should_rotate` 与 DSH 设置页共用同一事实来源，默认 `400,000 tokens / 3 轮`，不再出现 400,000 vs 600,000 两套阈值。
- **双席 Token 账本**：持久化精确 4 桶 Token（输入 / 输出 / 缓存读 / 缓存写）与峰值上下文，按需求单 → 工作包 → 席位（审阅席 / 交付席）→ 模型拆分，明确区分「累计消耗」与「当前上下文水位」；看板支持「同步审阅席 Token」。
- **桥接可靠性根治**：阻塞态不再误触发水位轮转；`decision_resolved` 不再被静默吞掉；运行中 `hub_submit` 与 `gate_failed` 不再重复排队撞车；最新裁决指令置顶渲染「【最新裁决指令（必须优先执行）】」；交付席精确 4 桶 Token 折叠上报到 `/api/usage/report`。

## Windows 安装指南

**运行要求**：Windows 10/11 x64，Microsoft Edge WebView2 Runtime。DSH 插件随包提供，无需手工搬文件；仓库开发与测试另需 Rust 工具链（见 `rust-toolchain.toml`）与 Node 24。

### 安装版（推荐）

1. 双击 `AgentHub-Setup-win-x64.exe`（0.7.1；由 `scripts\build-installer.ps1` 默认生成到 `%LOCALAPPDATA%\agent-hub-dist\`；直接编译 `scripts\agent-hub.iss` 时输出到 `dist\`）。
2. 按向导完成安装：按当前用户安装，不需要管理员权限，默认目录为 `%LOCALAPPDATA%\Programs\agent-hub`；可按需勾选桌面图标与安装后启动。
3. 启动后确认右下角系统托盘图标已出现。数据默认存放在 `%LOCALAPPDATA%\agent-hub\`（`agent-hub.db`、`worktrees\`、`webview2\`、`desktop.log`）。

### 便携版

1. 将 `AgentHub-portable-win-x64.zip` 解压到普通目录，例如 `%LOCALAPPDATA%\Programs\agent-hub`（压缩包内为 `agent-hub\` 目录，含 `agent-hub-desktop.exe`、`WebView2Loader.dll`、`agent-hub.exe`、`skills\`、纯净的 `dsh-hub-bridge\`、`pi-hub-bridge\`、`codex-hub-bridge\`、`claude-hub-bridge\` 及 `SHA256SUMS.txt`）。
2. 可用 `Get-FileHash <文件> -Algorithm SHA256` 对照 `SHA256SUMS.txt` 校验完整性。
3. 双击 `agent-hub-desktop.exe` 启动。便携包与安装版共用默认数据目录 `%LOCALAPPDATA%\agent-hub\`。

### 避开 Low Mandatory Level 目录

不要把桌面端放在带 `Low Mandatory Level` 完整性标签的目录中运行，否则 Windows UIPI 可能拦截对 `explorer.exe` 的托盘注册，导致右下角没有托盘图标。安装/解压到 `%LOCALAPPDATA%\Programs\agent-hub` 这类普通 Medium 完整性目录；可用下面的命令检查：

```powershell
icacls "$env:LOCALAPPDATA\Programs\agent-hub\agent-hub-desktop.exe"
```

若输出包含 `Low Mandatory Level`，请把整个桌面端目录移到正常目录后重新启动，并确认同目录存在 `WebView2Loader.dll`。

## 桌面端：托盘与双窗

- **启动**：`agent-hub-desktop.exe [--port 7788] [--start-hidden]`，无黑窗常驻托盘；单实例保护，重复双击会唤起已运行实例。若端口已被外部 `agent-hub.exe serve` 占用，桌面端自动附着复用该服务。
- **主窗口**：首次启动显示主工作台（`/`）：左侧是常驻可折叠的**需求单侧边栏**（`+ 新建需求单`、按编号/标题/仓库即时搜索、`进行中 | 已结束 | 全部` 分段、分组汇总与带进度条的需求单列表），右侧是**看板 / 列表双视图**工作区；点右上角 `×` 只隐藏到托盘，不停止服务。主看板同时提供「执行端装配」与实时桥接徽标。
- **悬浮小窗**：左键点击托盘图标呼出 `/panel`，含「概览 / 待裁决直批 / 运行中」三个 Tab；底栏可打开「执行端装配」、主窗口或退出，点窗外自动收起。
- **托盘右键菜单**：打开悬浮小窗、打开主窗口、在浏览器中打开、全局急停/恢复、开机自启动、打开数据目录、退出。
- **实时桥接徽标（四端）**：主看板与悬浮窗顶部基于 `/api/status` 的 `sse_subscribers_by_client.{dsh_bridge,pi_bridge,codex_bridge,claude_bridge}` 展示 DSH / Pi / Codex / Claude 各端的在线 / 离线 / 未知（任一在线即显示在线态；未知时显示 `未知`）。主看板顶栏按已勾选交付席或当前在线端紧凑展示、不挤爆，悬浮窗备注分别给出各端连接数；桥接连接或断开后由 `subscribers_changed` 实时切换、无需刷新页面。桌面端内置监控计入 `desktop` 分类，不冒充桥接连接。
- **0.3 看板体验**：侧边栏默认筛选「进行中」（`ACTIVE` + `PAUSED`），不把已收口历史单灌满看板；窄屏（`< 960px`）自动退化为抽屉遮罩。右侧工具栏提供 `看板 | 列表` 切换：切到「已结束」或点选 `COMPLETED` / `CANCELLED` 需求单时自动切到列表视图并给出轻量提示，切回「进行中」或 `ACTIVE` / `PAUSED` 需求单时自动切回看板视图，也可随时手动覆盖。看板 5 列固定在视口高度内、每列独立滚动；「已完成」列改为紧凑单行卡片，默认只展示最新 5 条并可展开其余，也可一键折叠为右侧窄条。列表视图按需求单折叠分组，组内工作包一行一个，点击任意行滑出右侧详情抽屉。
- **0.4 两级收件箱与 Token 面板**：待裁决收件箱拆为置顶红标「待主人拍板」与下方可折叠「审阅席处置中」（含「由主人接管裁决」）；裁决卡优先展示 `human_brief` 的人话摘要与选项后果，`raw_evidence` 折叠进 `<details>`。托盘仅在 `open_human > 0` 时亮红点，Tooltip 区分待主人裁决与审阅席处置中。需求单侧边栏 / 顶栏与工作包列表行 / 详情抽屉展示双席累计 Token（审阅席 vs 交付席、缓存命中率、公共开销），与「当前上下文水位」分开呈现；需求单上提供「同步审阅席 Token」按钮。

## 一键「执行端装配」

在桌面端主窗口顶栏点击**「执行端装配」**，无需手改 JSON / TOML、寻找 Skill 文件或手动安装插件：

1. 在顶部席位编排区选择审阅席（单选，默认 Antigravity）与交付席执行池（多选胶囊，至少 1 个，默认 DSH Desktop）。执行池分两组：「**自动交付执行池**」列出 DSH Desktop / Pi Agent / Codex（Desktop / CLI） / Claude Code（全部带桥接自动抢单），「**手动 MCP 接入**」列出 Antigravity（仅 MCP + Skill，不自动抢单）；可同时勾选多端组成并发执行池，审阅席下方实时展示单席串行 / 多 Runner 并发策略与工作包独占归属（`claimed_harness`），确认后点「保存席位指派」。
2. 主体仍是 5 行紧凑清单（固定顺序 Antigravity / DSH Desktop / Pi Agent / Claude Code / Codex（Desktop / CLI）），只读展示各端探测徽标、MCP / Skill / 桥接状态与席位徽标（随顶部编排实时变化）；点「详情 ▾」展开单行手风琴。Pi / Codex / Claude 行内新增**托管控制台**：实时托管状态徽标、模型 / 思考深度（effort）/ 权限档位、一键暂停/恢复与重启、可折叠「查看托管日志」；降级手动启动命令保留在排障折叠区。Codex / Claude 详情同时展示 `CODEX_HOME` / `CLAUDE_CONFIG_DIR` 探测路径与自定义目录覆写。
3. 点行内「预览」核对文件路径与配置片段，点「一键装配」后「确认写入配置」：写入前自动生成 `.bak-<时间戳>` 备份；卸载按钮会先备份再移除 `agent-hub` 项、对应 Skill 与桥接扩展/插件（DSH 开发态链接会保留）。

各执行端自动处理范围：

- **Antigravity**：仅手动 MCP 接入——保序合并 JSON MCP 配置并写入角色 `SKILL.md`，不释放交付桥接、不自动抢单。
- **Claude Code**：保序合并 JSON MCP 配置并写入角色 `SKILL.md`；进入交付席时额外释放 9 个内嵌 `claude-hub-bridge` 运行期文件到 `<local_appdata>/agent-hub/claude-hub-bridge/`（`WorkerStatus{dir,installed,files,released}`），逐文件增量校验，卸载先备份移除。
- **Codex（Desktop / CLI）**：无损合并 `[mcp_servers.agent-hub]` 到 `<codex_home>/config.toml`（100% 保留原有注释、`openai_base_url`、`model_providers` 等其他表）并写入角色 `SKILL.md`；进入交付席时额外释放 9 个内嵌 `codex-hub-bridge` 运行期文件到 `<local_appdata>/agent-hub/codex-hub-bridge/`。
- **DSH Desktop**：写入 `<DSH_HOME>\skills\`，把 17 个内嵌运行期 `dsh-hub-bridge` 文件释放到 `%LOCALAPPDATA%\agent-hub\dsh-hub-bridge\`（按当前端口刷新 `baseUrl`），随后通过 **DSH 官方桌面 CLI**（`<InstallLocation>\resources\runtime\cli\bin\dsh.cmd`，由注册表只读探测，绝不使用全局 npm `dsh.cmd`）静默执行 `dsh.cmd plugin --profile desktop add link:<bridge_dir>` 自动安装插件，并回读 `profiles/desktop/package.json` 校验安装/启用状态。卡片补齐「插件已安装」「桥接在线」徽标、官方 CLI 探测路径、当前插件来源与「开发态已保护」提示。
  - **开发态保护**：检测到 `is_dev_link` 时保留本机开发源码链接，不执行覆盖安装，并在预览与装配结果中明确提示「开发态已保护」。
  - **重启提示**：安装后若插件未自动启用或 DSH 正在运行，会提示重启 DSH Desktop 并在 Plugins 页面确认 `dsh-hub-bridge` 已启用。
  - **优雅降级**：找不到官方 CLI 或命令失败时保留已释放的桥接目录与 Skill，并在结果中给出可复制目录与手动安装指引（`Plugins → Add plugin` 或 `plugin_manager(action="install_bundle", target="...")`）。
  - **只读探查**：仅只读解析 DSH profile 的 `package.json`，不直接手改 `package.json` / `cordis.patch.yml`，也不修改 `app.asar`。

- **Pi Agent**：写入 `<PI_AGENT_DIR>\skills\hub-tech-lead\SKILL.md`，并把 10 个内嵌运行期 `pi-hub-bridge` 文件（`index.js`、`worker.mjs`、`package.json`、`README.md` 与 6 个 `lib/*.js`）释放到 `<PI_AGENT_DIR>\extensions\pi-hub-bridge\`；增量校验每个文件是否与内嵌版本逐字节一致，已是最新时不重复写入，修改任一文件后重新装配即可修复。详情手风琴里展示 Pi Agent 目录、扩展目录、扩展文件数/释放状态与 Pi CLI 探测路径，并给出默认收起的 Worker 启动命令（`node "<扩展目录>/worker.mjs" --base-url <服务地址>`）与降级手动加载命令（`pi --extension "<扩展目录>"`）；卸载会先备份扩展目录与对应 Skill。

写入配置只在桌面端主窗口内嵌模式下放行（随机桌面令牌 + 同源校验，防 CSRF）；在普通浏览器或附着模式下仍可只读探测、预览改动和复制配置，但所有「一键装配 / 卸载 / 保存席位指派」以及托管控制台的模型、effort、权限参数与暂停/恢复、重启按钮均禁用并明确提示只读。

装配完成后，DSH Desktop 行应显示「插件已安装」与「DSH 桥接在线」徽标；按结果提示重启 DSH Desktop 并在 **Plugins** 页面确认 `dsh-hub-bridge` 已启用（降级场景按给出的手动步骤安装）。Pi Agent 行应显示「扩展已释放」与「Pi 桥接在线」徽标；Codex / Claude 行应显示「codex-hub-bridge 已释放」/「claude-hub-bridge 已释放」与对应「桥接在线」徽标。勾选进入自动交付执行池且 `node` 与对应 CLI 已探测后，托管器会自动拉起桥接 Worker，行内托管状态变为「托管运行中」；未就绪时显示「缺少前置」或「缺少前置（桥接未释放）」。新会话确认出现 `hub_get_context`、`hub_submit`、`hub_save_handoff`、`hub_escalate` 4 个 `hub_*` 交付工具，并看主看板 / 悬浮窗顶部徽标展示四端在线状态。

## 本地 Worker 托管器（v0.6.0）

托管器是服务端内置的 Rust 任务（`src/runner/`），随桌面端生命周期运行；DSH Desktop 不在此托管范围内（由自身插件宿主运行）。在桌面端占用端口以**内嵌模式**启动时启用；`agent-hub serve` 纯 CLI 或 `agent-hub-desktop --smoke` 不启用托管器，`/api/runners/*` 返回 `enabled: false`，不拉起任何外部 Worker。

**自动启动条件**：`seats.tech_leads` 包含 `pi_agent` / `codex_cli` / `claude_code` 中任一项、`runner_configs.<id>.paused` 不为 `true`、对应桥接 Worker 已释放、`node` 与对应 CLI 均已探测到。满足后静默拉起 `node <bridge>/worker.mjs --base-url <hub_url>` 并保活；取消勾选、暂停托管、卸载桥接或退出 Hub 时优雅回收整棵进程树。

**状态**：

| 状态 | 界面徽标 | 含义 |
|---|---|---|
| `running` | 托管运行中 | 托管进程存活 |
| `paused` | 已暂停 | 用户点「暂停托管」写入 `runner_configs.<id>.paused=true` |
| `stopped` | 未启用 | 未进入 `tech_leads`，或托管器当前模式已禁用 |
| `missing_prereq` | 缺少前置 | 未探测到 `node` 或对应 CLI |
| `missing_bridge` | 缺少前置（桥接未释放） | 桥接 Worker 文件尚未释放 |
| `crashed` | 启动异常 | 连续失败 5 次熔断 |

**托管偏好**：持久化在数据目录的 `harness-prefs.json`：`runner_configs.{pi_agent,codex_cli,claude_code}` 含 `model`、`thinking_effort`、`permission_mode`、`paused`；`codex_home`、`claude_config_dir` 保存自定义目录。点「保存席位指派」后托管器按新配置平滑重启对应 Worker。Pi Agent 没有独立权限档位，沿用 Pi CLI 自身配置；Codex 默认 `workspace-write`（可切 `read-only` / `danger-full-access`）；Claude 默认 `bypassPermissions`（可切 `acceptEdits` / `auto` / `dontAsk`）。

**接口**（写接口要求桌面写入令牌 `X-Agent-Hub-Desktop-Token` + 同源 `Origin`；缺令牌返回 `403 desktop_write_disabled`，令牌或来源不符返回 `403 desktop_write_forbidden`）：

| 接口 | 用途 |
|---|---|
| `GET /api/runners/status` | `{enabled, hub_url, runners[]}`；每个 runner 含 `id / label / status / pid / restart_count / last_error / recent_logs_count / effective_config`（`model / thinking_effort / permission_mode / paused / selected / node_path / cli_path / bridge_worker / path`） |
| `GET /api/runners/:id/logs` | 最近 stdout / stderr 环形日志：`{id, label, status, capacity, count, logs[{stream,line}]}`，默认 100 行 |
| `POST /api/runners/:id/toggle` | 切换 `paused` 并立即生效，返回最新状态载荷 |
| `POST /api/runners/:id/restart` | 清零失败计数并重启该 runner，返回最新状态载荷 |

`:id` 仅接受 `pi_agent` / `codex_cli` / `claude_code`，其他值返回 `404`；托管器禁用时写接口返回 `409 runners_disabled`。

**故障排查**：行内徽标为「缺少前置」时，检查 `node` 与对应 CLI 是否在 PATH（macOS GUI `.app` 已补全常见路径）、桥接是否释放；为「启动异常」时展开「查看托管日志」看最近 stderr，或点「重启托管」清空退避与熔断；为「已暂停」时点「恢复托管」。暂停只停托管 Worker，不会删除已保存的席位或桥接文件。

## DSH 设置 → Agent Hub 桥接

安装并启用 `dsh-hub-bridge` 后，打开 **DSH 设置 → Agent Hub 桥接**。该设置页由 `dsh-hub-bridge/client.js` 注册，保存后热生效，**无需重启 DSH**：

- **交付席执行模型（独立选模型）**：首项为「跟随 DSH 全局默认（当前：`<provider>/<model>`）」，其后按 Provider 分组列出模型目录；可为交付席单独选择 `provider / model / reasoningEffort`，支持思考强度的模型会联动显示思考强度下拉。模型目录为空或不可用时，可手填 Provider、Model 与思考强度。
- **Agent Hub 服务地址与连通性测试**：填写 `baseUrl`（默认 `http://127.0.0.1:7788`），点「测试连接」探测 `<baseUrl>/api/status` 并显示 HTTP 状态码与耗时；同时显示桥接自身的「已连接 / 连接中 / 已断开」状态。
- **接力轮转阈值（与中台统一）**：设置 `handoffTokenThreshold`（默认 `400000`）与 `handoffRoundThreshold`（默认 `3`），只接受正整数。保存时会同步 `PATCH /api/config` 并镜像中台响应；`should_rotate` 与设置页共用中台单一事实来源，不再出现 400,000 vs 600,000 脑裂。若中台离线或旧版本不支持 `/api/config`，设置页会保留本地值并给出明确提示。
- **生效范围**：模型覆盖对后续认领/恢复的会话立即生效，已运行的会话不受影响；`baseUrl` 变化会立即中止旧 SSE 连接并按新地址重连。若运行环境无法持久化，设置页会提示仅内存生效。
- **插件运行期资产**：`dsh-hub-bridge` 共 17 个运行期文件（根目录 5 个 + `lib\` 12 个，含 `usage.js`），`test\` 与 `test-kit\` 不随包发布；插件零外部 npm 运行时依赖，使用 Node 内置模块即可运行。
- **Pi 桥接运行期资产**：`pi-hub-bridge` 共 10 个运行期文件（根目录 4 个 + `lib\` 6 个），`test\` 与 `test-kit\` 同样不进入 `rust-embed` 与安装包；零外部 npm 依赖，仅用 Node 24 内置模块。说明见 [pi-hub-bridge/README.md](pi-hub-bridge/README.md)。
- **Codex / Claude 桥接运行期资产**：`codex-hub-bridge` 与 `claude-hub-bridge` 各 9 个运行期文件（根目录 `package.json`、`README.md`、`worker.mjs` + `lib\` 6 个），零外部 npm 依赖，仅用 Node 24 内置模块；`test\` 与 `test-kit\` 不进嵌入资产与安装包。说明见 [codex-hub-bridge/README.md](codex-hub-bridge/README.md) 与 [claude-hub-bridge/README.md](claude-hub-bridge/README.md)。

> 本地 `link:` 源码改动不会自动热重载；如需加载新源码，按 DSH 返回的提示重新启用/recomposition，必要时重启 DSH。重复安装同一个 bundle 不会重新加载。不要手改 DSH profile 的 `package.json` / `cordis.patch.yml`、不要把插件拷进 `node_modules`、不要改 `app.asar`。

## 日常 5 步工作流

1. **起点：聊清需求与蓝图（主人 + 审阅席）** — 在审阅席执行端说明目标仓库、基准分支和需求背景，先澄清边界、架构约束与可检查的验收准则，再产出蓝图与 WBS 拆分建议。
2. **拍板并放行（审阅席 → 中台 → 交付席）** — 确认各工作包的 `scope`、`non_goals`、`verify_cmd` 与依赖后，审阅席创建需求单、原子创建工作包、锁定蓝图，并启动 `agent-hub wait --initiative <ID> --until IN_REVIEW,BLOCKED_ON_HUMAN,BLOCKED_ON_ARCHITECT --format markdown` 进入 0 Token 休眠。交付席在并发上限内自动认领，在独立 `git worktree` 实现、自测并 `hub_submit` 过机械门禁；门禁失败由原会话自修；达到统一阈值 400,000 tokens 或 3 轮时提示保存接力单并轮转。
3. **过程围观** — 左键点托盘图标看悬浮小窗，或打开主看板。查看默认「进行中」需求单、工作包 5 阶段、并发占用、移交证据；用左侧常驻需求单侧边栏的搜索与状态分段快速定位，切到「已结束 / 全部」查看历史，并在看板 / 列表双视图间切换（已结束需求单自动进入列表视图）。点开工作包卡片可看只读蓝图、时间轴、会话链与接力单；点开 DSH 会话标题可看完整实现过程。
4. **红线拍板与急停（两级裁决）** — 纯技术/环境故障（门禁连败、合入冲突、执行异常/超时）先由审阅席在预算内用 `hub_handle_technical_decision` 处置（重试带指引或升级主人）；合入冲突默认给交付席 3 轮（`max_conflict_retries=3`）在 worktree 内自解，累计第 4 次冲突才升级；审阅 3 次打回、DSH 弹窗阻塞、蓝图越界、高风险以及超出干预预算的技术项永远直达主人。主人层裁决置顶在「待主人拍板」并展示人话视图，审阅席处置中的在下方折叠区；支持采纳建议、指令批示、重置重试、取消工作包或放行高风险。看板顶栏支持全局急停/恢复，工作包卡片支持单包暂停/恢复。
5. **终点：最终验收与合入主干（主人）** — 审阅席 `approve` 后工作包合入集成分支 `hub/<REQ>` 并解锁下游；全部工作包完成后，审阅席先调用 `POST /api/usage/sync-architect` 同步审阅席 Token，再在全局复核无误后收口（中台清空临时 worktree 与 `hub-wp/` 分支，但保留集成分支）。由你检查后再自行合并/推送：

```powershell
git diff --stat main..hub/<REQ>
git log --oneline main..hub/<REQ>
git worktree list
```

## 本地构建、测试与打包

**前置条件**：
- **Windows**：Windows 10/11 x64；Rust 工具链（`rust-toolchain.toml` 已统一为 `stable`；若本机无 MSVC `link.exe`，可执行 `rustup override set stable-x86_64-pc-windows-gnu`）；Node 24（仅桥接插件测试与开发时需要）；可选 Inno Setup 6（`winget install JRSoftware.InnoSetup`）。
- **macOS**：macOS 13+、Xcode Command Line Tools、Rust `stable`，详见 [macOS 打包与制品构建指南](docs/MACOS-PACKAGING.md)。

```powershell
# 构建服务端单二进制与桌面端（release）
cargo build --release --bin agent-hub
cargo build --release --features desktop --bin agent-hub-desktop

# 打包到默认绿色目录 %LOCALAPPDATA%\Programs\agent-hub
.\scripts\package-desktop.ps1

# 生成安装包（默认输出目录 %LOCALAPPDATA%\agent-hub-dist）
.\scripts\build-installer.ps1
```

`build-installer.ps1` 先在临时目录调用 `package-desktop.ps1` 组装载荷，再检测 Inno Setup 6 的 `ISCC.exe`：检测到则编译免管理员单文件安装包 `AgentHub-Setup-win-x64.exe`；未检测到则回退生成带 `SHA256SUMS.txt` 的便携包 `AgentHub-portable-win-x64.zip` 并提示安装 Inno Setup。两个脚本都支持 `-OutDir`，`package-desktop.ps1` 还会执行 `icacls` 低完整性检查。注意：默认运行打包脚本会覆盖宿主机 `%LOCALAPPDATA%` 下的安装目录；只在需要更新本机安装时执行，或显式传入独立的 `-OutDir`。

```powershell
# 核心回归：四套桥接 Node 测试 + Rust 核心/HTTP/桌面资产测试
node --test dsh-hub-bridge/test/*.test.js
node --test pi-hub-bridge/test/*.test.mjs
node --test codex-hub-bridge/test/*.test.mjs
node --test claude-hub-bridge/test/*.test.mjs
cargo test --lib
# 完整验收（v0.7.0）
cargo test --quiet && cargo test --features desktop --lib desktop:: --quiet
cargo test --test runners
cargo test --test ux01_subscribers_sse
cargo test --test web_assets
cargo test --test v05_release
cargo test --test harness_adapters
cargo test --test harness_api
cargo test --test http_api
```

## 文档导航

- [macOS 打包与制品构建指南](docs/MACOS-PACKAGING.md) — macOS `.app` / `.dmg` / `.tar.gz` 一键构建、签名公证与首次真机验证清单
- [Agent Hub 使用指南（HTML）](docs/agent-hub-使用指南.html) — 图文心智模型、首次装配、日常 5 步、试飞与排障 FAQ
- [全局规格说明 SPEC](docs/SPEC.md) — 产品问题、解决方案、用户故事与系统规格
- [领域术语表 GLOSSARY](GLOSSARY.md) — 需求单、蓝图、工作包、席位、执行端、接力单等标准用语
- [端到端试飞 Runbook](docs/E2E-RUNBOOK.md) — 临时测试仓上的端到端演练与验收步骤
- [DSH 桥接插件说明](dsh-hub-bridge/README.md) — 插件配置、设置 API、运行行为与本地测试
- [Pi Agent 桥接说明](pi-hub-bridge/README.md) — Extension 工具、SSE/RPC Worker、托管交付与零依赖边界
- [Codex 桥接说明](codex-hub-bridge/README.md) — `codex exec / resume` 协议、沙箱档位、Token 4 桶与托管模式
- [Claude Code 桥接说明](claude-hub-bridge/README.md) — 临时 MCP JSON、`--resume` 续推、`modelUsage` 4 桶与托管模式
- [WBS 与交付拆分](docs/WBS.md) — 需求与工作包组织说明
- 架构决策记录：[ADR 0001 单二进制与双工具面](docs/adr/0001-rust-single-binary-and-dual-tool-surface.md) · [ADR 0002 worktree 隔离与机械门禁](docs/adr/0002-worktree-isolation-and-mechanical-gate.md) · [ADR 0003 事件唤醒与 400K 轮转](docs/adr/0003-event-driven-wakeup-and-400k-handoff-rotation.md)

## 开源许可

本项目以 [MIT License](LICENSE) 开源发布。

边界：Agent Hub 只在本机 `127.0.0.1` 提供服务和 MCP 代理；蓝图只读、变更走裁决单；不自动 push、不自动合入主干；不修改 DSH `app.asar` 或 DSH profile。
