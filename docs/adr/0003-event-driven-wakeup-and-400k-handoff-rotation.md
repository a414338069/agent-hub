# 零 Token 事件唤醒与 400K / 3 轮接力单轮转

放弃「每 5 分钟定时唤醒 LLM 轮询看板」和「第二个定时任务异步扫描会话长度」，改用零 Token 事件驱动唤醒：**审阅席**（如 Antigravity）在后台运行 `agent-hub wait` 阻塞消费 SSE 事件，事件到达时退出唤醒原桌面会话；**交付席**（DSH）由纯代码 Cordis 插件 `dsh-hub-bridge` 监听 SSE，按需调用 `ctx.agents.create()`（含显式 `mount('standard')`、标题重命名与 workspace 归组）或 `agent.followup()`。上下文防爆采用**交工边界同步水位轮转**：每当某**推进轮**交工完成时，若 `tokenMeter.measure(session).totalTokens >= 400,000` **或** 同一会话在当前**工作包**内已推进满 **3 轮**（先到先触发，均配置化），趁模型头脑清醒触发写入**接力单**并归档旧会话，下一轮自动拉起新会话接力并追加进**会话链**。

## Considered Options

- **双 LLM 定时任务轮询（5 分钟查状态 + 异步扫长度）**：空转轮询会持续烧掉高阶额度并让调度会话自身膨胀；异步扫描还会在工具执行途中引入写**接力单**竞态，且临近上下文极限时交接质量骤降。
- **将轮转阈值设在 60% 窗口（600K tokens）**：实测本机 DSH 0.4.0-alpha.1 在 `heading/deepseek-flash`（`contextWindow = 1,000,000`、`maxTokens = 384,000`、`headroomTokens = 65,536`）下，内置 `dsh-compaction-basic` 会在 **550,464 tokens** 触发自动压缩。600K 阈值晚于内置压缩，无法在压缩前产出无损结构化**接力单**。

## Consequences

- 等待期间双方均消耗 0 Token，轮转只在安静的**推进轮**边界发生，零竞态且早于 550K 内置压缩线完成高质量交接。
- 因 DSH 0.4.0-alpha.1 Host 运行时（Node 24 / Electron 44）不含全局 `EventSource`，`dsh-hub-bridge` 必须基于 `fetch` + `ReadableStream` 解析 SSE 流并自行实现断线重连。
