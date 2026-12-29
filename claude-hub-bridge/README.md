# claude-hub-bridge

零外部依赖的 Agent Hub Claude Code 交付席桥接 Worker。仅使用 Node.js 24 内置模块，不需要 `npm install`，也没有 `node_modules`。运行期文件由 Agent Hub 内嵌并通过一键装配释放到 `<local_appdata>/agent-hub/claude-hub-bridge`（macOS 为对应的平台数据目录）。

## 文件结构

- `worker.mjs`：SSE 连接、自动认领、会话链登记、受限 MCP 临时配置、Claude 执行与续推、水位轮转、DONE/CANCELLED 清理、stdin 生命线。
- `lib/config.js`：CLI 与环境变量配置规范化。
- `lib/http.js`：Hub JSON HTTP 客户端。
- `lib/sse.js`：`GET /api/events?client=claude_bridge` SSE 客户端（`Last-Event-ID` 断线重连，每次连接前全量对账）。
- `lib/messages.js`：任务提示、反馈摘要、最新裁决指令置顶、水位轮转提示、无人值守系统约束。
- `lib/claude-runner.js`：Claude Code 2.1.358 参数构造、单包受限 MCP JSON 文件、Windows 启动定位、`claude -p` 子进程、严格 LF JSONL 解码。
- `lib/usage.js`：Claude 4 桶 Token 账本（`modelUsage` 精确累计与 `result.usage` 降级累加）与幂等上报。

`test/` 仅用于开发验证，不会内嵌或进入发行包。

## 认领与会话契约

1. Worker 通过 SSE 连接 `GET /api/events?client=claude_bridge`；断线重连携带 `Last-Event-ID`，每次连接前都会全量对账 `/api/status`、`/api/work-packages`、`/api/initiatives`。
2. 抢单前读取 `GET /api/harness/status`，仅当 `seats.tech_leads` 包含 `claude_code`（或旧版 `seats.tech_lead == "claude_code"`）时认领。
3. 只认领 `READY_FOR_DEV` 且 `claimed_harness` 为空或为 `claude_code` 的工作包，调用 `POST /api/work-packages/:id/claim` 并写入 `{ "harness": "claude_code" }`。
4. 会话链登记 `POST /api/work-packages/:id/sessions` 使用 `harness: "claude"`、`seat: "lead"`；Token 账本上报使用 `harness: "claude_code"`、`seat: "lead"`、`source: "exact_events"`。
5. 跨执行端保护：`claimed_harness` 为其他执行端（如 `dsh_desktop`、`pi_agent`、`codex_cli`）的工作包既不会被认领，也不会在 `IN_DEV` 对账中被恢复；已有非 Claude 的 ACTIVE lead 会话同样保持不动。

## Claude Code 2.1.358 协议契约

每次执行（首次与续推）都会为当前工作包/会话在系统临时目录生成一个单包受限 MCP JSON 文件（`agent-hub-claude-bridge-*`），只包含一个硬绑定 `--role lead --work-package-id <wpId> --session-id <sid> --url <hubUrl>` 的 `agent-hub` 服务器。子进程退出、会话轮转/终止或 Worker 停止时立即删除临时文件与临时目录，绝不写入 worktree。

首次执行：

```text
claude -p --output-format stream-json --verbose --strict-mcp-config
  --mcp-config <tmpJson>
  --permission-mode <mode>
  --disallowedTools AskUserQuestion
  --append-system-prompt <无人值守交付席约束>
  [--model <model>] [--effort <effort>]
```

续推执行（cwd 为 worktree）：

```text
claude -p --output-format stream-json --verbose --strict-mcp-config
  --mcp-config <tmpJson>
  --permission-mode <mode>
  --disallowedTools AskUserQuestion
  --append-system-prompt <无人值守交付席约束>
  [--model <model>] [--effort <effort>]
  --resume <claude_session_id>
```

- `--permission-mode` 默认 `bypassPermissions`，UI 可切 `acceptEdits` / `auto` / `dontAsk`。
- Prompt 写入子进程 stdin 后**立即调用 `stdin.end()`**，避免实测中的 3 秒 stdin 空等告警与 Windows 命令行转义问题。
- `--strict-mcp-config` 使 Claude Code 只加载 `<tmpJson>`，用户级 MCP 服务器全部被隔离。

### JSONL 与 Token 账本

- 严格按 LF 解码 JSONL：兼容 CRLF（仅剥离行尾单个 CR），跨 chunk 的多字节 UTF-8 在完整行上解码，`U+2028` / `U+2029` 不当作行分隔符，文件末尾无换行的最后一行在 `end()` 时刷新。
- 从 `system` / `init` 事件的 `session_id` 提取 Claude CLI 会话 id，写入会话记录元数据并持久化到 `stateDir/sessions.json`（按 Hub `session_id` 索引，位于用户临时数据目录，不写 worktree）；后续续推使用 `--resume <claude_session_id>`。
- 忽略 `assistant.message.usage`（代理下可能全 0），只从 `type === "result"` 事件提取用量：
  - `result.modelUsage`：跨 `--resume` 累计的精确 4 桶——`inputTokens` → `input_tokens`，`outputTokens` → `output_tokens`（已含 `thinkingTokens`，绝不重复相加），`cacheReadInputTokens` → `cache_read_tokens`，`cacheCreationInputTokens` → `cache_write_tokens`。每次 result 用最新累计快照替换该模型账本行，重复上报幂等，续推不会重复累加；`turns_count` 按该会话收到的 result 事件数计。
  - `modelUsage` 缺失时降级使用 `result.usage` 按轮次累加（兼容 `input_tokens` / `output_tokens` / `cache_read_input_tokens` / `cache_creation_input_tokens`）；一旦该会话出现过 `modelUsage` 精确快照，后续缺失 `modelUsage` 的 result 不再叠加降级值。
- `context_peak_tokens` 取 `inputTokens + cacheReadInputTokens + cacheCreationInputTokens` 的历史峰值；每次 result 以累计折叠值幂等 `POST /api/usage/report`，并通过 `POST /api/work-packages/:id/sessions` 的 `update_usage` 同步 `token_used`（累计值 + 会话基线）。

### 续推、裁决置顶与水位轮转

- `review_rejected`、`gate_failed`、`merge_conflict`、`decision_resolved` 续推会重新拉起 `claude -p ... --resume <claude_session_id>`；若最新时间线事件是带 `comment` 的 `decision_resolved`，其裁决指令位于 Prompt 最顶部。
- `gate_failed` 在本次执行仍忙碌或刚结束的回声窗口内被抑制并推进触发水位，避免重复执行；外部失败仍会续推。
- 每个 result 的用量上报完成后，在运行退出边界读取 `/api/work-packages/:id/sessions` 的 `should_rotate`；达到水位时向模型发送 `[Agent Hub 水位轮转]` 指令，要求调用 `hub_save_handoff`。服务端将旧会话标记 `ROTATED` 并发出 `handoff_saved` / `session_rotated` 后，Worker 等待当前 Claude 子进程结束（超时兜底终止），以全新的 Claude 会话（不带 `--resume`、新的 MCP 临时文件）登记继任 Hub 会话，并把最新接力单注入首条 Prompt。
- `DONE` / `CANCELLED`（状态事件、`decision_resolved` 目标状态、完成/取消/合并事件）优雅终止正在运行的 Claude 子进程并清理会话记录、Claude 会话元数据、Token 账本与 MCP 临时文件；不会为终止工作包拉起继任会话。

### 生命周期

- 托管模式下（`AGENT_HUB_MANAGED_BY_HUB=1`），Hub 保持 Worker stdin 写端打开；Hub 退出或崩溃导致 stdin EOF 时，Worker 毫秒级停止子进程、清理临时文件并以 0 退出。手动运行不受 stdin EOF 影响，SIGINT / SIGTERM 触发清理退出。
- Unix 停止子进程先发 `SIGTERM`，宽限期后升级 `SIGKILL`；Windows 使用 `taskkill /PID <pid> /T /F` 回收进程树并回退 `child.kill()`。

## 启动与配置

```text
node worker.mjs --base-url http://127.0.0.1:7788
```

Windows 自动在 `PATH` 中定位 `claude.exe` / `claude.cmd`（优先真实 `claude.exe`；npm `claude.cmd` shim 会解析到同级 `node_modules/@anthropic-ai/claude-code/cli.js` 并用当前 Node 启动，避免 Node 24 直接 spawn `.cmd` 的限制；若 shim 无法解析则回退 `cmd.exe /d /s /c` 并按 Windows 参数规则原样传递全部参数）。`AGENT_HUB_CLAUDE_CMD` 可覆盖命令，`AGENT_HUB_CLAUDE_CMD_ARGS`（JSON 字符串数组）可附加命令前缀参数。

| 配置 | CLI | 环境变量 | 默认 |
| --- | --- | --- | --- |
| Hub 地址 | `--base-url` | `AGENT_HUB_BASE_URL` / `AGENT_HUB_URL` | `http://127.0.0.1:7788` |
| 模型 | `--model` | `AGENT_HUB_CLAUDE_MODEL` / `AGENT_HUB_MODEL` | 不传 `--model`，沿用 Claude Code 默认模型 |
| 思考深度 | `--effort` / `--thinking` | `AGENT_HUB_CLAUDE_EFFORT` / `AGENT_HUB_CLAUDE_THINKING` / `AGENT_HUB_THINKING_EFFORT` | 不传 `--effort` |
| 权限档位 | `--permission-mode` | `AGENT_HUB_CLAUDE_PERMISSION_MODE` / `AGENT_HUB_PERMISSION_MODE` | `bypassPermissions` |
| Claude 命令 | `--claude-command` | `AGENT_HUB_CLAUDE_CMD` | 自动定位 `claude.exe` / `claude.cmd` |
| MCP 的 agent-hub 命令 | `--agent-hub` | `AGENT_HUB_CLI_PATH` / `AGENT_HUB_CLI` | `agent-hub` |
| Claude 会话元数据目录 | `--state-dir` | `AGENT_HUB_CLAUDE_STATE_DIR` | 用户临时目录下 `agent-hub-claude-bridge` |
| MCP 临时文件基准目录 | `--temp-dir` | `AGENT_HUB_CLAUDE_TEMP_DIR` | 用户临时目录 |
| 水位阈值展示 | - | `AGENT_HUB_HANDOFF_TOKEN_THRESHOLD` / `AGENT_HUB_HANDOFF_ROUND_THRESHOLD` | `400000` / `3` |
| SSE 重连退避 | - | `AGENT_HUB_RECONNECT_BASE_MS` / `AGENT_HUB_RECONNECT_MAX_MS` | `500` / `30000` |
| 停机 / 轮转宽限 | - | `AGENT_HUB_SHUTDOWN_GRACE_MS` / `AGENT_HUB_ROTATION_GRACE_MS` | `5000` / `5000` |
| gate_failed 回声窗口 | - | `AGENT_HUB_GATE_ECHO_MS` | `15000` |

服务端 `should_rotate` 是水位轮转的唯一事实来源；Bridge 只负责在每轮结束后查询并执行轮转动作。

## 测试

```text
node --test claude-hub-bridge/test/*.test.mjs
```

测试使用真实回环 mock hub 与 fake-claude 子进程，不访问真实远程 LLM，也不读写宿主机真实 Claude 配置目录。
