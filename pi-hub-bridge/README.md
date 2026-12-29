# pi-hub-bridge

面向 `@earendil-works/pi-coding-agent` 1.12+ 的 Agent Hub 交付席桥接包：零外部 npm 依赖，仅使用 Node 24 内置模块。

它由两部分组成：

1. **Pi Extension（`index.js`）**：在 Pi 进程内注册原生 `hub_*` 工具、注入无人值守交付席系统约束，并在 `turn_end` 把 `event.message.usage` 折叠成精确的 4 桶 Token 上报到 Agent Hub。
2. **桥接守护 Worker（`worker.mjs`）**：连接 Agent Hub SSE，按席位配置自动认领工作包，在独立 worktree 启动 `pi --mode rpc` 子进程，处理续推、裁决指令置顶、水位轮转接力，以及 DONE/CANCELLED 的优雅退出。

## 目录结构

```text
pi-hub-bridge/
├── package.json          # type: module + pi.extensions: ["./index.js"] + version 0.5.0
├── index.js              # Pi Extension 入口（默认导出工厂函数）
├── worker.mjs            # Node 24 SSE/RPC 守护 Worker（也可 import 做测试）
├── lib/
│   ├── config.js         # 环境变量 / CLI 配置校验、模型与 thinking 归一化
│   ├── http.js           # HubClient（fetch JSON + 错误封装）
│   ├── sse.js            # SSE 增量解析、带 Last-Event-ID 的重连器
│   ├── messages.js       # 任务文本、最新裁决置顶、轮转文本、系统约束
│   ├── rpc-client.js     # 严格 LF 分帧的 JSONL 解码器与 Pi RPC 子进程客户端
│   └── usage.js          # 4 桶 Token 精确折叠与 /api/usage/report 上报
├── test/
│   ├── lib.test.mjs
│   ├── extension.test.mjs
│   ├── worker.test.mjs
│   ├── fixtures/fake-pi-child.mjs
│   └── support/mock-hub.mjs
└── README.md
```

## 零依赖与安全边界

- 只有 Node 内置模块（`node:crypto`、`node:child_process`、`node:fs`、`node:path`、`node:url`），没有 `dependencies`，不需要 `npm install`。
- 普通交互式 `pi` 会话未设置 `AGENT_HUB_WORK_PACKAGE_ID` 时**保持静默**：不注册任何 `hub_*` 工具、不挂生命周期钩子、不发起后台请求，只注册 `/hub` 状态命令。
- 托管交付模式下，4 个工具的参数 Schema 不包含 `work_package_id` / `session_id` / `source_session_id`，并设置 `additionalProperties: false`；执行体只使用宿主注入的绑定工作包与会话，模型无法伪造 id。
- 不读写用户目录下的 Pi 配置；测试不依赖真实远程 LLM，也不依赖本机真实的 `~/.pi` 目录（全部使用 mock hub 与 fake RPC 子进程）。

## Pi Extension

`package.json` 声明：

```json
{
  "type": "module",
  "pi": {
    "extensions": ["./index.js"]
  }
}
```

可直接用 `pi --extension <路径>/pi-hub-bridge/index.js` 加载，或把整个目录放到 Pi 的扩展目录中。Worker 启动子进程时会显式传入 `--extension <pi-hub-bridge>/index.js`。

### 普通交互会话

只注册 `/hub` 命令。执行 `/hub` 时读取 `GET /api/status` 并显示 Agent Hub 运行状态、工作包总数与需求单数量；Hub 不可达时显示查询失败原因，不抛出未捕获异常。

### 托管交付模式

仅当环境变量 `AGENT_HUB_WORK_PACKAGE_ID` 存在且为正整数时激活。此时额外注册：

| 工具 | 绑定与行为 |
|---|---|
| `hub_get_context` | 读取绑定的工作包、只读蓝图（`read_only: true`）、最新接力单、最近审阅/门禁/冲突/裁决反馈。 |
| `hub_submit` | 向绑定工作包提交机械门禁，参数仅 `summary`。 |
| `hub_save_handoff` | 保存结构化接力单，`source_session_id` 自动取绑定会话；成功后调用 `ctx.shutdown()`，让当前会话在本次运行 settle 后优雅退出，由 Worker 启动继任会话。 |
| `hub_escalate` | 上报蓝图缺口、执行异常或高风险；请求体与 `dsh-hub-bridge` 同构。 |

生命周期钩子：

- `pi.on("before_agent_start")`：把无人值守交付席约束追加到系统提示（幂等，不重复拼接）。约束包括：先读 `hub_get_context`、只修改绑定 worktree、禁止 `ask_user_question` / `request_user_input`、禁止反问等待人工确认、自主拍板并在 `hub_submit.summary` 说明取舍、只有真正红线才升级。
- `pi.on("turn_end")`：读取 `event.message.usage`，把 `input` / `output` / `cacheRead` / `cacheWrite` 折叠为精确 4 桶，按模型聚合，`POST /api/usage/report`，`harness` 固定为 `"pi_agent"`、`seat` 为 `"lead"`、`source` 为 `"exact_events"`。`reasoning` 已包含在 `output` 中，不重复累加；`cacheWrite1h` 是 `cacheWrite` 的子集，也不重复累加。
- `pi.on("session_shutdown")`：清理内存中的会话用量折叠状态。

用量行字段：`initiative_id`、`work_package_id`、`seat`、`session_id`、`harness: "pi_agent"`、`model`（`provider/model` 格式）、`input_tokens`、`output_tokens`、`cache_read_tokens`、`cache_write_tokens`、`context_peak_tokens`、`turns_count`、`source`。每轮 `turn_end` 都上报累计折叠值，Agent Hub 按 `(initiative, work_package, seat, session, model)` 幂等 upsert，不会重复计数。

## 桥接 Worker

### 启动

```sh
node pi-hub-bridge/worker.mjs --base-url http://127.0.0.1:7788
```

常用参数：

| 参数 | 环境变量 | 说明 |
|---|---|---|
| `--base-url <url>` | `AGENT_HUB_BASE_URL` 或 `AGENT_HUB_URL` | Agent Hub 地址，默认 `http://127.0.0.1:7788`。 |
| `--model <model>` | `AGENT_HUB_PI_MODEL` | Pi 模型模式；可写 `provider/model` 或纯模型名。也支持对象形式配置（`{ provider, model }`，通过 `PiBridgeWorker` 配置传入）。 |
| `--thinking <level>` | `AGENT_HUB_PI_THINKING` | `off` / `minimal` / `low` / `medium` / `high` / `xhigh` / `max`。 |
| `--pi-command <cmd>` | `AGENT_HUB_PI_CMD` | 覆盖 `pi` 可执行文件；也可用 `AGENT_HUB_PI_CMD_ARGS`（JSON 字符串数组）附加前缀参数。 |
| `-h`, `--help` | — | 打印用法说明。 |

其他环境变量：`AGENT_HUB_PI_EXTENSION`（覆盖扩展入口路径）、`AGENT_HUB_HANDOFF_TOKEN_THRESHOLD`（默认 400000）、`AGENT_HUB_HANDOFF_ROUND_THRESHOLD`（默认 3）、`AGENT_HUB_RECONNECT_BASE_MS`、`AGENT_HUB_RECONNECT_MAX_MS`、`AGENT_HUB_SHUTDOWN_GRACE_MS`、`AGENT_HUB_CHILD_RESTART_MS`、`AGENT_HUB_RPC_TIMEOUT_MS`。

### Windows 上的 Pi 启动

Node 24 在 Windows 上不能直接 `spawn("pi")` 或 `spawn("pi.cmd")`（会得到 `ENOENT` / `EINVAL`）。Worker 未收到 `AGENT_HUB_PI_CMD` 时，会在 Windows 自动扫描 `PATH`：

- 找到 `pi.cmd` 且在相邻 `node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js` 存在时，改用当前 Node 可执行文件启动该 CLI 入口；
- 找到 `pi.exe` 时直接启动；
- 否则退回到 `cmd.exe /d /s /c pi ...`。

非 Windows 平台默认直接 `pi`。需要自定义安装布局时设置 `AGENT_HUB_PI_CMD` 与 `AGENT_HUB_PI_CMD_ARGS`。

### SSE 与自动认领

- 连接 `GET /api/events?client=pi_bridge`，重连时带 `Last-Event-ID` 游标；每次连接前执行一次全量对账（状态、工作包、需求单、席位状态）。
- 抢单前读取 `GET /api/harness/status`：`seats.tech_leads` 为数组时，必须包含 `pi_agent` 才抢单；数组为空或不包含则不抢。只有旧字段 `seats.tech_lead` 时按它是否等于 `pi_agent` 判断；字段都不存在（旧 Hub）保持向后兼容，允许抢单。
- 只对 `READY_FOR_DEV` 且 `claimed_harness` 为空或 `pi_agent` 的工作包调用 `POST /api/work-packages/:id/claim`，请求体 `{ "harness": "pi_agent" }`。
- 对账与 SSE 续推都跳过 `claimed_harness` 非空且不是 `pi_agent` 的工作包（例如 `dsh_desktop`）。
- 认领前同样按需求单 `ACTIVE`、`max_concurrency` 与占用槽位（`IN_DEV`/`GATE_CHECKING`/`IN_REVIEW`/`MERGING`，以及对应来源的 `PAUSED`/`BLOCKED_ON_HUMAN`）做客户端预检；服务端仍会做最终校验。

### 启动 Pi RPC

对每个 `IN_DEV` 且归属本 Worker 的工作包：

1. 读取 `GET /api/work-packages/:id/sessions`；若有 ACTIVE 的 lead 会话且 harness 非 Pi 则跳过；若已有 Pi 会话则复用其 `session_id` 重新拉起子进程（保留已有用量基线）。
2. 无 ACTIVE 会话时生成新会话 id（`pi-<wpId>-<uuid>`），注册 `POST /api/work-packages/:id/sessions`（`action: "register"`, `harness: "pi"`, `seat: "lead"`, `status: "ACTIVE"`）。
3. 在 `worktree_path` 作为 cwd 启动：

```text
pi --mode rpc --extension <pi-hub-bridge>/index.js --session-id <sid> --approve
```

配置了模型/思考深度时追加 `--provider <provider>`、`--model <model>`、`--thinking <level>`。

子进程环境变量包含 `AGENT_HUB_WORK_PACKAGE_ID`、`AGENT_HUB_INITIATIVE_ID`、`AGENT_HUB_SESSION_ID`、`AGENT_HUB_BASE_URL`、`AGENT_HUB_WORKTREE_PATH`，用于扩展自动绑定与上报。

4. 首次或接力会话发送 `prompt`：包含工作包目标/scope/non_goals/验收命令、只读蓝图提示、最新接力单（若有）、审阅/门禁/冲突/裁决反馈摘要。

### RPC 协议实现

- **严格 LF 帧**：`lib/rpc-client.js` 的 `JsonlDecoder` 只按字节 `0x0A` 切分记录，去掉可选的尾部 `0x0D` 以兼容 CRLF；多字节 UTF-8 字符可以跨 chunk；JSON 字符串内的 `U+2028` / `U+2029` 永不当作帧边界，不使用 Node `readline`。
- stdout 只解析 JSONL 协议记录；stderr 仅作为日志与退出诊断，不当作协议数据。
- 每条 stdin 命令带递增 `id`，通过 `id` 关联 stdout 的 `type: "response"`；支持超时、子进程退出时拒绝所有在途请求。
- 写入遵守 stdin 背压（`write()` 返回 false 时等待 `drain`）。
- 收到 `extension_ui_request` 的阻塞式对话框（`select`/`confirm`/`input`/`editor`）时自动回复 `{ type: "extension_ui_response", id, cancelled: true }`，无人值守模式不会悬挂。
- 进程生命周期以 `agent_start` / `message_end` / `turn_end` / `agent_settled` 跟踪忙碌与空闲。

### 续推与最新裁决置顶

Worker 响应 SSE 中的 `review_rejected`、`gate_failed`、`merge_conflict`、`decision_resolved`：

- 仅当工作包当前状态为 `IN_DEV` 且归属本 Worker 才续推；用触发事件 id 去重，重连对账时补投未处理的触发。
- 每次续推重新拉取时间线生成任务文本：若最新事件是 `decision_resolved` 且带非空 `payload.comment`，把 `【最新裁决指令（必须优先执行）】` 与裁决意见放在整段提示的最顶部，并列出裁决单号/动作/目标状态；其余反馈按时间顺序摘要显示在下方，不截断裁决指令。
- 会话正忙时用 `prompt` + `streamingBehavior: "followUp"` 排队；空闲时直接 `prompt`，若响应提示忙碌则回退为 `followUp`。
- `gate_failed` 回声抑制：`hub_submit` 工具已把失败证据作为工具结果返回给当前模型回合。若 `gate_failed` SSE 在会话忙碌期间或刚恢复空闲的 15 秒窗口内到达，Worker 只消费事件 id 并检查水位，不再重复投递；空闲超过窗口或恢复已有会话时发现的未处理 `gate_failed` 会正常续推。

### 水位轮转接力

1. Pi 扩展在 `turn_end` 上报精确 Token；Worker 同时从 RPC `message_end`（以及无 `message_end` 时的 `turn_end`）折叠同一份 4 桶用量。
2. 在 `agent_settled`、`gate_passed`、`gate_failed` 等边界，Worker 以 `POST /api/work-packages/:id/sessions` 的 `action: "update_usage"` 写入 `token_used`（已有会话基线 + 本进程累计），然后读取 `GET /api/work-packages/:id/sessions` 返回的 `should_rotate` —— 是否轮转以服务端判断为唯一依据。
3. 需要轮转且当前状态不在 `BLOCKED_ON_HUMAN` / `PAUSED` / `DONE` / `CANCELLED` 时，向当前会话发送 `[Agent Hub 水位轮转]` 提示（同一会话只发一次），要求模型立即调用 `hub_save_handoff`。
4. `hub_save_handoff` 成功写出接力单后服务端在同一事务中把当前会话置为 `ROTATED`，扩展调用 `ctx.shutdown()`；Worker 收到 `handoff_saved` / `session_rotated` 事件后会关闭该子进程 stdin 并等待退出，再对账发现没有 ACTIVE lead 会话，于是创建继任会话、注册并把最新接力单注入初始提示。
5. 达到 `DONE` / `CANCELLED`（`work_package_state_changed`、`work_package_completed`、`work_package_cancelled`、`merge_succeeded`、取消型 `decision_resolved`）时关闭 stdin 请求 Pi 有序退出；超过宽限期才依次升级为 SIGTERM、SIGKILL，并清理该工作包的会话记录。

## 验收与测试

```sh
node --check pi-hub-bridge/index.js
node --check pi-hub-bridge/worker.mjs
node --test pi-hub-bridge/test/*.test.mjs
```

测试使用真实回环 HTTP/SSE 的 mock hub 与 fake RPC 子进程（`test/fixtures/fake-pi-child.mjs`）：

- `extension.test.mjs`：普通会话静默只挂 `/hub`；托管模式 4 个工具 Schema 不含可伪造 id、绑定路径正确；工具调用 `hub_get_context` / `hub_submit` / `hub_save_handoff` / `hub_escalate` 为真实 HTTP 闭环；`before_agent_start` 约束注入；`turn_end` 4 桶精确折叠与幂等 upsert。
- `worker.test.mjs`：fake Pi 子进程**真实加载 `index.js` 扩展**，跑完 SSE 连接、席位门控认领（含旧字段兼容）、RPC 启动参数与 worktree cwd、工具调用、机械门禁提交、裁决置顶续推、审阅打回续推、`gate_failed` 恢复、水位轮转接力、DONE/CANCELLED 优雅退出、跨端 `claimed_harness` 跳过。
- `lib.test.mjs`：LF/CRLF/U+2028 分帧、配置归一化、提示文本、4 桶折叠、SSE URL 与解析。

测试不访问真实远程 LLM，也不读写真实 Pi 用户配置目录；所有工作目录与日志都在系统临时目录中创建并清理。

## 已知边界

- 会话链 `harness` 字段写入 `"pi"`（与 `dsh-hub-bridge` 写 `"dsh"` 同构）；Token 账本与认领归属使用 `"pi_agent"`，SSE 客户端标识使用 `"pi_bridge"`。
- Worker 进程重启后会复用 ACTIVE Pi 会话并以其 `token_used` 作为用量基线；但扩展进程内的按模型折叠表从零开始，极端情况下同一会话跨 Worker 重启的账本行会只反映重启后的模型调用，待 Hub 提供按会话读取账本的接口后可补齐。
- Windows 自动发现 `pi.cmd` 依赖 npm 全局布局；非标准安装请显式设置 `AGENT_HUB_PI_CMD` 与 `AGENT_HUB_PI_CMD_ARGS`。
