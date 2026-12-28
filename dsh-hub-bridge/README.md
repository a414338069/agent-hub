# dsh-hub-bridge

Agent Hub 的 **DSH 0.4.0-alpha.1 Cordis 插件**。Host 侧把本地 `agent-hub` 的 HTTP/SSE 服务接到 DSH 原生会话与工具系统上，让**交付席**工作包以可审阅的桌面会话运行，并在交工边界自动做上下文水位轮转；随附的 Web 客户端包（`client.js`）在 DSH「设置 → Agent Hub 桥接」提供原生设置页：独立选择交付席执行模型、测试连通性、调整接力轮转阈值，保存后立即生效。

- 纯 Node 24 ESM JavaScript，零外部运行时依赖（只用 Node 内置 `fetch`、`ReadableStream`、`node:crypto` 等）。
- 客户端包是 classic script，只 `require('react')`，没有构建步骤。
- 不使用全局 `EventSource`（DSH Host 运行时没有它）。
- 不修改 `app.asar`，不自动写入 DSH profile；安装由 DSH 官方插件安装器完成。
- 业务状态机、Git/worktree、门禁、会话链与接力单的唯一真源始终是 `agent-hub` HTTP API，本插件只是薄编排层与原生工具适配层。

## 环境与目录

- DSH Desktop `0.4.0-alpha.1`（`engines.dsh: "^0.4.0-alpha.1"`）
- Node 24（本机验证 `v24.22.3`）
- 运行中的 `agent-hub` HTTP 服务（默认 `http://127.0.0.1:7788`）

```text
dsh-hub-bridge/
├─ package.json          DSH bundle 清单：Host 入口、bundle patch 与 Web 客户端包声明
├─ cordis.patch.yml      插入 dsh-hub-bridge 插件行
├─ index.js              Host 入口：inject / apply、defineTool 接入、设置 API 注册与清理
├─ client.js             Web 客户端包：「设置 → Agent Hub 桥接」设置页
├─ lib/
│  ├─ config.js          baseUrl、model 覆盖与全部阈值校验
│  ├─ define-tool.js     解析不到 @deepseek-ai/dsh-tools 时的本地等价 defineTool 兜底
│  ├─ http.js            JSON fetch 客户端与 HubHttpError
│  ├─ sse.js             SSE 递增解析器、游标续传、指数退避重连
│  ├─ messages.js        原生 UserMessage、任务/接力/轮转提示文本
│  ├─ dsh-sessions.js    DSH 原生会话创建、mount、rename、attach、resume、token 读取、模型覆盖
│  ├─ settings-api.js    设置页同源 API：GET state / POST config / POST test
│  ├─ rotation.js        水位上报、should_rotate/本地阈值、单会话一次性提示
│  ├─ watchdog.js        running 心跳、异常上报、pendingInput 阻塞判定
│  ├─ tools.js           4 个原生 Host Tool 定义与注册
│  └─ bridge.js          全量对账、认领、事件路由、强绑定、清理编排、热更新与状态
├─ test/*.test.js        72 条真实 HTTP/SSE + Fake Cordis / Fake React 测试
├─ test/support/         仅测试使用的 Fake React 钩子运行时与 inject/connection 契约夹具
└─ test-kit/             仅测试使用的 Fake Cordis 与 MockHub（不是运行时文件）
```

运行期文件共 16 个（根目录 5 个 + `lib/` 11 个）；`test/` 与 `test-kit/` 不随包发布，也不会被嵌入桌面端资产。

## 配置

`cordis.patch.yml` 默认只写 `baseUrl`；其余配置在插件行 `config` 中按需覆盖，也可以在「设置 → Agent Hub 桥接」里改（见下节）：

| 配置项 | 默认值 | 说明 |
|---|---:|---|
| `baseUrl` | `http://127.0.0.1:7788` | 本地 `agent-hub` HTTP/SSE 基地址；须为 http(s) URL |
| `model` | `null` | 交付席执行模型覆盖：`null` 跟随 DSH 全局默认模型；或 `{ provider, model, reasoningEffort? }`（`provider`、`model` 必须同时非空，`reasoningEffort` 可省略） |
| `handoffTokenThreshold` | `400000` | 单会话 `totalTokens` 达到即触发一次轮转提示 |
| `handoffRoundThreshold` | `3` | 单会话 `rounds_in_session` 达到即触发一次轮转提示 |
| `heartbeatIntervalMs` | `30000` | `agent/status === running` 期间的心跳周期 |
| `reconnectBaseDelayMs` | `500` | SSE 断线后的首次指数退避；失败按 2 倍递增 |
| `reconnectMaxDelayMs` | `30000` | 重连退避上限，必须不小于 base delay |

除 `baseUrl` 外，所有数值必须是正整数。连接成功后会重置退避计数。

## 设置页与热生效

DSH「设置 → Agent Hub 桥接」由 `client.js` 向 `settings.section` 槽位注册（`id: 'agent-hub'`，`order: 15`，`label: () => 'Agent Hub 桥接'`），包含：

- **交付席执行模型**：首项「跟随 DSH 全局默认（当前：<provider>/<model>[ / <effort>]）」，其后按 Provider 分组列出模型目录；所选模型支持思考强度时联动展示「思考强度」下拉（默认取目录给出的 `defaultEffort`）。目录为空或不可用时改为手填 `Provider` / `Model` / 思考强度。
- **Agent Hub 服务地址**：`baseUrl` 输入 + 「测试连接」（探测 `<baseUrl>/api/status`，显示 HTTP 状态码与耗时毫秒数）+ 桥接自身连通状态（已连接 / 连接中 / 已断开）。
- **接力轮转阈值**：`handoffTokenThreshold` / `handoffRoundThreshold`，只接受正整数。
- **保存**：保存后立即生效，无需重启 DSH。

保存时（`POST /api/dsh-hub-bridge/config`）：

1. 先校验并调用 `bridge.updateConfig()`：模型覆盖与阈值对后续认领/恢复会话、下一次水位采样立即生效；`baseUrl` 变化会中止当前 SSE 连接并立即按新地址重连；`heartbeatIntervalMs` 在下一次心跳定时器启动时生效。已运行的会话不受模型变更影响。
2. 再通过官方 `ctx.configEditor.edit(row.entry, …)` 写入 `dsh-hub-bridge` 条目并保留其他字段。DSH 对非 volatile 配置的写入会重载本插件（重新执行 `apply`，不是重启 DSH）。运行环境没有 `configEditor`、找不到条目或写入失败时，接口仍返回 200，`persisted: false`，并在 `notice` 里说明仅内存生效。

同源设置 API 由 `lib/settings-api.js` 通过 `ctx.inject(['connection'], child => child.connection.fetch.register({ path, methods, requestBody: 'buffered', fetch }))` 注册。`connection` 是可选服务：它刻意不在静态 `inject` 列表里（缺服务会让整个插件停在 PENDING），缺失时静默跳过，不影响核心桥接。

| 接口 | 请求体 | 响应 |
|---|---|---|
| `GET /api/dsh-hub-bridge/state` | — | `{ config, status, defaultModel, catalog, catalogNotice, persistable }` |
| `POST /api/dsh-hub-bridge/config` | `{ baseUrl?, model?, handoffTokenThreshold?, handoffRoundThreshold? }` | `{ ok, config, status, persisted, notice }`；校验失败 400 `{ error: { message } }` |
| `POST /api/dsh-hub-bridge/test` | `{ baseUrl? }`（缺省用当前生效地址） | `{ ok, status, ms, error, baseUrl }`；探测失败也是 200 |

- `catalog` 形如 `[{ id, name, models: [{ id, name, reasoning: { efforts: [{ id, name }], defaultEffort } | null }] }]`。读取顺序：先调 `ctx.sessionController.modelCatalog()`，不可用时回退 `ctx.modelController.catalog()`（本机 DSH 0.4.0-rc.1 实际提供的入口）；两者都不可用、读取抛错或目录为空时返回 `catalog: []` 与友好的 `catalogNotice`，不返回 500。
- `defaultModel` 取 `ctx.agentDefaultModel.currentSelection()`；`status` 即 `bridge.getStatus()`：`{ started, stopped, baseUrl, connection: { state, lastError, lastConnectedAt, lastDisconnectedAt, disconnects } }`。
- 设置页用相对路径 `fetch('api/dsh-hub-bridge/…')` 调用，与 DSH 内置客户端一致；DSH 只允许 owner 身份访问这类精确路由。

## 运行行为

### 1. SSE 与全量对账

- 用 `fetch` + `res.body.getReader()` + `TextDecoder(stream: true)` 增量解析 `text/event-stream`，支持任意字节分块、UTF-8 跨块、CRLF/LF、多行 `data:`、注释 keep-alive。
- 首次启动先 `GET /api/status`，以 `latest_event_id` 作为初始游标，再全量对账 `GET /api/work-packages` 与 `GET /api/initiatives`；随后订阅 `GET /api/events` 并携带 `Last-Event-ID`，补发快照后的持久事件，不漏事件也不重放全部历史。
- 每次断线/连接失败后按退避重连；每次连接前（含启动与重连）重新调用 `/api/status`、`/api/work-packages`、`/api/initiatives` 对账，再用最后处理的 `Last-Event-ID` 续传。
- 对账只认领 `READY_FOR_DEV` 且所属需求单 `ACTIVE` 的工作包，遵守全局急停与该需求单 `max_concurrency`；工作包级队列与事件 ID 去重，避免重复认领、重复建会话、重复 `followup`。
- 调度输入变化或槽位释放事件会立即触发对账，不必等 SSE 重连：`initiative_resumed`、`blueprint_locked`、`work_package_state_changed` 且 `payload.to === 'READY_FOR_DEV'`、`work_package_resumed` 且 `payload.to === 'READY_FOR_DEV'`，以及释放并发槽位的 `merge_succeeded` 和 `decision_resolved` 且 `payload.status === 'CANCELLED'`。因此因 `max_concurrency` 排队停在 `READY_FOR_DEV` 的工作包会在槽位释放后被自动认领并拉起会话。其他 `decision_resolved`（如恢复到 `IN_DEV`）仍走既有的返工续推送。若已有对账正在运行，会合并安排一次后续对账，避免并发解锁/恢复/释放槽位时落在快照之外。
- 槽位占用与 Rust Hub 的 `occupies_delivery_slot` 对齐：`IN_DEV / GATE_CHECKING / IN_REVIEW / MERGING` 占槽；`PAUSED` 仅当 `paused_from` 是上述交付中状态，或 `paused_from = BLOCKED_ON_HUMAN` 且 `blocked_from` 是上述交付中状态时占槽；`BLOCKED_ON_HUMAN` 仅当 `blocked_from` 是上述交付中状态时占槽。因此从 `READY_FOR_DEV` 暂停的工作包不会挡住其他可认领工作包。

### 2. 原生桌面会话调度

新领单时严格按以下顺序执行：

1. `POST /api/work-packages/{id}/claim`，取得真实 `worktree_path` 与 `branch_name`；
2. `ctx.agents.create({ sessionId, meta: { cwd: worktree_path, agentPreset: 'standard' }, setup })`；
3. `setup` 内显式 `await ctx.agentPresets.mount(agentCtx, 'standard')`（`meta.agentPreset` 只是 header 元数据，不会自动挂 preset）；
4. `ctx.sessionTitle.rename(handle.agent.session, "[<WP-CODE>] <title>")`；
5. 若有匹配 workspace，调用 `workspace.attachSession(sessionId)`；
6. `POST /api/work-packages/{id}/sessions`，`action: register`、`harness: dsh`、`seat: lead`、`status: ACTIVE`；
7. `agent.followup(首条结构化 UserMessage)`。

`ctx.agents.create()` 与 `resume()` 都会带 `agentOptions`：优先取插件配置的 `model`（交付席独立选模型），未配置时取 `ctx.agentDefaultModel.currentSelection()` 的 `provider` / `model` / `reasoningEffort`。DSH 不会自动把默认模型套到程序化创建的 Agent 上，不传会在首轮报 `has no provider/model`。两者都不可用时退化为不传（由调用方另行处理）。修改 `model` 对后续认领/恢复的会话立即生效。

workspace 匹配使用本机已装 `dsh-session-bridge` 同款真实接口：`ctx.workspaceRegistry.resolveByPath(cwd)` 返回的 Workspace，再调用其 `attachSession(sessionId)`；解析失败或 attach 失败只记告警，不阻塞会话创建/登记/首轮指令。

返工、门禁失败、冲突自解、裁决单恢复回 `IN_DEV`（以及 `work_package_resumed` 事件）时，桥查询 `GET /api/work-packages/{id}/sessions`：

- 有 `ACTIVE` 的 `lead` 会话且 `ctx.agents.get(sid)` 在线：直接 `followup`；DSH 在会话运行中会自动把消息放入持久 `next-turn` 队列。
- 已登记 `ACTIVE` 但 `ctx.agents.get(sid)` 离线：先 `ctx.agents.resume({ resumeSessionId: sid })`，再 `followup`；不会重复登记。
- 无 `ACTIVE` 会话（例如上一任已 `ROTATED`）：拉取最新接力单，`create` 新会话，把最新接力单与最新审阅/冲突/门禁意见写入首条结构化 UserMessage，再登记进会话链。
- 对账时如果发现 `IN_DEV`、没有 ACTIVE 会话且有旧接力单，也会自动创建接力会话。
- 进程重启时若已有 `ACTIVE` 会话，第一次对账会把当时最新历史触发事件记为基线，不重放旧反馈；此后收到的新事件，以及同一进程断线期间发生、经 `Last-Event-ID` 重放/对账补回的事件仍会送达且只送达一次。若没有 ACTIVE 会话，则以最新反馈与接力单创建新任。

消息使用真实 DSH `UserMessage` 形状：

```js
{
  id: '<uuid>',
  role: 'user',
  content: [{ type: 'text', text: '...' }],
  source: { kind: 'user' }
}
```

### 3. 水位轮转

- 采样时点：每次 `hub_submit` 请求完成返回后（包括门禁返回 failed 的结构化结果），以及 `session/event` 的 `turn/end` 且 `reason.kind === 'completed'`。`agent/status === 'idle'` 不是完成判据，也不触发轮转。
- 用 `ctx.tokenMeter.measure(session).totalTokens` 读上下文水位并 `POST /sessions` 发送 `action: update_usage`（`token_used`）。
- 随后 `GET /sessions` 取服务端 `should_rotate`；同时以本地 `tokenUsed >= handoffTokenThreshold` 或 `rounds_in_session >= handoffRoundThreshold` 任一成立兜底。服务端或本地任一成立即触发。
- 同一会话只发送一次最后一条 `followup`，要求立即调用 `hub_save_handoff` 保存接力单；重复的 `turn/end (completed)`、再次交工或服务端持续报 `should_rotate` 都不会重发。
- `hub_save_handoff` 调用 `POST /handoffs`；Rust 服务端已在该事务里把源会话标为 `ROTATED`，桥不再重复调用 rotate。工具成功返回与 SSE `handoff_saved` / `session_rotated` 双路径幂等归档。
- 旧会话归档后：若工作包仍是 `IN_DEV`，桥自动继续并创建带最新接力单的新会话；若在 `IN_REVIEW` / `MERGING` 等，则等下一次返工/恢复事件再用新会话接手。

### 4. 生命周期与阻塞看门狗

| 信号 | 处理 |
|---|---|
| `agent/status: running` | 为该绑定的工作包启动周期 `POST /heartbeat`（启动即发一次，此后按 `heartbeatIntervalMs`） |
| `agent/status: idle` | 只停止心跳定时器；不当作成功/失败，也不触发轮转 |
| `agent/error` | 上报 `POST /escalate`，`{ kind: 'execution_anomaly', anomaly: 'error', detail }` |
| `session/event` → `turn/end` + `reason.kind === 'error'` | 同上；与同会话同 turn 的 `agent/error` 并发/顺序去重 |
| `session/event` → `turn/end` + `reason.kind === 'completed'` | 仅此处作为正常完成边界，触发水位采样/轮转检查 |
| `agent/paused` | 先 `await ctx.sessionController.state({ sessionId })`，仅当 `pendingInput` 含 `approval` 或 `question` 才上报 `anomaly: 'blocked'`；`other`/空不误报 |
| `agent/resumed` | 清除该会话上一轮 pause 的阻塞去重键 |
| `agent/disposed` | 清除心跳与阻塞去重状态 |

### 5. 4 个原生 Host Tool

通过 `defineTool` + `ctx.tools.register` 注册。真实 Host 中 `apply` 先尝试动态导入 DSH 自带的 `@deepseek-ai/dsh-tools`；用 `link:` 安装时插件从仓库目录加载、解析不到 `app.asar` 内的这个包（`ERR_MODULE_NOT_FOUND`），此时回退到 `lib/define-tool.js` 的本地等价实现（参数简写编译为 JSON Schema，并校验调用参数）。测试/嵌入时 `apply(ctx, config, runtime)` 可注入 `defineTool`、`fetchImpl`、`logger`、`sleep`、`randomUUID`，因此普通 Node 24 无需 `app.asar` 即可跑全部逻辑测试。

所有工具：

- 不接收模型伪造的工作包 id；以 `exec.agent.id` 作为唯一调用者身份，先在内存强绑定表查找，缺失时调用服务端工作包/会话列表反查 `ACTIVE + harness=dsh + seat=lead` 的绑定。
- 无 `exec.agent.id`、查无绑定或旧会话已 `ROTATED` 时拒绝调用；不会向 submit/handoffs/escalate 等变更端点发请求。
- 自己发出的每个 `fetch` 都原样透传 `exec.signal`（包括 `hub_submit` 完成后同步进行的水位 `update_usage` / 会话查询）。

| 工具 | 参数 | 行为 |
|---|---|---|
| `hub_get_context` | 无 | 返回 `{ work_package, blueprint: { read_only, initiative_id, initiative_code, initiative_title, version, locked, markdown }, latest_handoff, feedback }`；`feedback` 为时间轴中最近 12 条 `review_rejected / gate_failed / merge_conflict / decision_created / decision_resolved` |
| `hub_submit` | `summary`（必填） | `POST /work-packages/{id}/submit`，返回 `outcome`、更新后的工作包、门禁 `evidence` 与可选 `decision`；完成后触发水位采样/轮转检查 |
| `hub_save_handoff` | `progress_summary`（必填）、`changed_files`（字符串数组）、`key_decisions`、`remaining_risks`、`next_actions`（必填） | `POST /handoffs`；`source_session_id` 强制取绑定的 `exec.agent.id`；返回保存后的接力单，服务端同步把源会话归档为 `ROTATED` |
| `hub_escalate` | `kind`（`blueprint_boundary` 默认 / `execution_anomaly` / `high_risk`）及对应 `background`、`options`、`architect_advice` / `anomaly`、`detail` / `reason` | `POST /escalate`，返回新建裁决单；蓝图越界默认 `seat: 'lead'`，异常类别默认 `error` |

工具输出声明为 `object / additionalProperties: true`，返回值为 JSON-safe 对象，`render` 输出 JSON 文本。

## 本地测试

在 **`<repo-root>\dsh-hub-bridge`** 下执行：

```powershell
node --check client.js
node --test
```

测试不依赖 `app.asar`、不安装任何 npm 包。每次测试启动真实 `node:http` loopback Mock `agent-hub` 服务与 Fake Cordis `ctx`；插件代码走真实 `fetch` / `ReadableStream`，设置页用 Fake React 真实渲染：

- `test/sse.test.js`：字节分块 UTF-8、CRLF、多行 `data:`、注释、取消释放、`Last-Event-ID` 断线续传与退避。
- `test/claim-session.test.js`：单/多需求单并发上限、全局暂停与单包恢复、解锁/蓝图调度后 `READY_FOR_DEV` 的即时对账认领、`merge_succeeded` 与 `decision_resolved(CANCELLED)` 释放槽位后在同一 SSE 连接上自动认领排队工作包并拉起会话、`paused_from/blocked_from` 槽位语义、`claim → create → setup.mount → rename → attach → register → followup` 顺序、workspace attach 失败非阻塞、重连全量对账不重复。
- `test/rework.test.js`：在线 `followup`（审阅/门禁/冲突/裁决恢复）、离线 `resume → followup`、无 ACTIVE 且上一任 `ROTATED` 时注入最新接力单建新任、已有 ACTIVE 会话的进程重启不重放历史触发、断线期间事件在重连后只送达一次。
- `test/rotation.test.js`：399,999/400,000 token 边界、2/3 轮边界、服务端 `should_rotate` 兜底、唯一一次保存提示、保存后下一次 IN_DEV 切新会话。
- `test/watchdog.test.js`：`agent/error`、`turn/end(error)`、同 turn 去重、`agent/paused` + `approval/question` 才 blocked、`other`/空/idle 不误报、running 心跳与 idle 停止。
- `test/tools.test.js`：bundle 清单、4 个工具注册、真实路由与参数、自动绑定、旧会话失效、缺失 `exec.agent.id` 拒绝、每个工具 fetch 的 `exec.signal` 严格透传、内存映射为空时服务端反查。
- `test/model-selection.test.js`：`createSession` / `resume` 传 `agentOptions`：插件 `model` 覆盖优先，清除后回退 DSH 默认模型，默认模型服务不可用时不传。
- `test/hot-config.test.js`：`model` 校验、降低阈值后下一次采样即触发轮转、改 `baseUrl` 后 SSE 立即连到新地址并中止旧连接、`getStatus()` 连通状态、非法补丁不改状态、停止后冻结。
- `test/settings-api.test.js`：`state` / `config` / `test` 三接口的正常与错误分支、目录回退与降级提示、`configEditor` 缺失/无条目/写入失败、400 校验、超时竞速、无 `connection` 时静默跳过、`stop()` 后路由释放。
- `test/client-settings.test.js`：classic-script 注册形状、只 `require('react')`、默认模型首项文案、按 Provider 分组、思考强度联动、含 `/` 与 `:` 的模型 id 往返、空目录手填回退、阈值校验、测试连接结果文案、保存请求体与未持久化提示。

当前结果：**72 passed, 0 failed**（Node `v24.22.3`，含本地 `defineTool` 兜底、`apply` 无注入时的两条回归测试，以及模型选择、热更新、设置 API 与设置页渲染测试）。

## 本机 DSH 本地 `link:` 安装说明（验收通过后由你执行）

本仓库交付**不自动安装**，也不修改 `<DSH_HOME>\profiles\desktop`。DSH 官方安装器会把本地目录包以 `link:` 依赖形式装入 profile，并写入 `dsh.profile.bundles`。推荐任选一种官方方式：

1. **DSH Desktop 界面**：打开 **Plugins → Add plugin**，选择本地目录  
   `<repo-root>\dsh-hub-bridge`
2. **在 DSH 会话里调用 `plugin_manager` 工具**（等价安装动作）：

   ```text
   plugin_manager(
     action = "install_bundle",
     target = "<repo-root>/dsh-hub-bridge"
   )
   ```

安装器应把依赖写成类似下面的本地 `link:` 条目（这是官方安装器产生的结果，**不要手改** profile）：

```json
"dsh-hub-bridge": "link:<repo-root>/dsh-hub-bridge"
```

并把它加入 profile 的 `dsh.profile.bundles`。**不要**手工编辑 `<DSH_HOME>\profiles\desktop\package.json` 或 `cordis.patch.yml`，不要直接往 profile 的 `node_modules` 拷文件，也不要运行 pnpm 改 profile；这些都由 `plugin_manager` / Plugins 安装器负责。不要修改 `app.asar`。

安装/启用前确认：

- `agent-hub` 服务已启动并监听 `baseUrl`（默认 `http://127.0.0.1:7788`）。
- 本目录下 `node --test` 已全部通过。
- 在 DSH 中新增一条真实会话（由插件认领工作包后自动创建），能在会话列表看到 `[<WP-CODE>] <title>` 标题，并能看到 `hub_get_context`、`hub_submit`、`hub_save_handoff`、`hub_escalate` 四个工具。

验收只读探测命令：

```powershell
node --test
Invoke-RestMethod http://127.0.0.1:7788/api/status
```

若之后修改了本地 linked 源码，可先保存文件，再通过 DSH 插件管理对该行执行启用/recomposition（等效 `plugin_manager set_plugin` 的 `enabled: true`）让 Host 重新加载；是否需要重启以 DSH 返回的 `application` 状态为准。不要在未确认前反复安装同一 bundle（重复 install 不会 reload）。

> 本轮交付只验证了 Node 24 下的真实 HTTP/SSE、Fake Cordis 与 Fake React 逻辑测试；**未实际执行 profile 安装、未在真实 DSH Host 内加载插件、未实际打开设置页**，真实安装与 UI 验收由验收人在本机执行上述步骤确认。

## 边界与已知取舍

- 不修改 DSH 的 `app.asar`、不自动写 profile，不引入 Axios、事件流库等运行时依赖。
- 真正的 `defineTool` 只在 DSH Host 可解析；普通 Node 直接 `import('./index.js')` 不会触发该动态导入，调用 `apply` 时才加载（测试通过 runtime 注入替身）。
- SSE 的初始游标来自启动时 `/api/status.latest_event_id`；事件处理失败时会推进到已读取事件并安排一次恢复对账，避免卡死在坏事件上。
- 轮转提示一旦发出就严格单会话一次；若模型始终不调用 `hub_save_handoff`，桥不会重复催促，也不会自行把会话标为 `ROTATED`，由主人/审阅席按红线处理。
- 服务端 `hub_save_handoff` 已负责归档源会话，桥不重复调用 rotate，避免二次状态变更。
- `hub_get_context.feedback` 只筛审阅/门禁/冲突/裁决事件；接力单由 `latest_handoff` 单独返回，`handoff_saved` 不在 feedback 数组中。
- `client.js` 遵守 DSH classic-script 契约（`window.__ModuleLoader__.load({ id: 'dsh-hub-bridge', factory(require) { ... } })`，仅 `require('react')`），用 `React.createElement` 而非 JSX，不引入构建步骤与外部依赖。
- 设置 API 的模型目录在已安装的 DSH 0.4.0-rc.1 上走 `ctx.modelController.catalog()` 回退；若未来版本提供 `ctx.sessionController.modelCatalog()` 会优先使用它。
