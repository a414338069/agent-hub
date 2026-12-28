# Rust 单二进制与双工具接入面

`agent-hub` 采用 Rust + SQLite（WAL）编译为单个本地二进制，同时提供 `serve`（HTTP/SSE + 内嵌 Web 看板）、`mcp`（标准 stdio MCP Server）与 CLI 子命令，所有业务状态与校验逻辑收口在统一本地 HTTP/SSE API 之后。**执行端**接入分两面：DSH 侧由 Cordis 插件 `dsh-hub-bridge` 通过 `ctx.tools.register(defineTool(...))` 注册原生 Host Tool（直接用 `exec.agent?.id` 强绑定会话审计）；Antigravity 等其他**执行端**通过标准 MCP Server 或 CLI 薄代理接入。

## Considered Options

- **Python / Node 多进程服务**：开发上手快，但本地常驻依赖 runtime/venv 与多进程守护，内存占用和打包运维负担更重，且用户明确偏好 Rust。
- **DSH 侧也统一走全局 MCP Server**：协议形态最一致，但多了一层子进程握手、重连与工具发现故障面，且 DSH 实测 MCP 故障可能静默表现为工具缺失（`failOnStartupError: false`），同时拿不到原生 Host Tool 直接提供的 `exec.agent?.id` 会话身份。

## Consequences

- 单文件部署极轻、零外部运行依赖、常驻内存低；Web 看板通过编译期嵌入分发。
- 业务规则、状态机校验与审计只允许存在于 Rust HTTP API 一处，原生 Tool、MCP 与 CLI 都只是薄适配层，严禁分叉业务逻辑或重复暴露两套功能相同的工具给同一 DSH 会话。
