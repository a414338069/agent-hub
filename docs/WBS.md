# Agent Hub 分阶段 WBS 与派发路线图

> 权威依据：[SPEC.md](./SPEC.md) · [GLOSSARY.md](../GLOSSARY.md) · [ADR 0001~0003](./adr/)
>
> 协作模式：由**审阅席**按依赖阶段逐包下发指令给编码**执行端**（DSH），每完成一个**工作包**经真实测试验收通过后再解锁下游。

---

## 一、WBS 依赖图（DAG）

```text
  Phase 1               Phase 2                 Phase 3               Phase 4
┌─────────┐           ┌─────────┐             ┌─────────┐
│  WP-01  │──────────▶│  WP-02  │─────────────┼─────────┼──────────┐
│ 核心内核 │           │ Git与   │             │         │          │
│ SQLite  │           │ 机械门禁 │             │         │          ▼
└────┬────┘           └─────────┘             │  WP-04  │     ┌─────────┐
     │                                   ┌───▶│ 内嵌Web │────▶│  WP-06  │
     │                ┌─────────┐        │    │  看板   │     │ Skills  │
     └───────────────▶│  WP-03  │────────┤    └─────────┘     │ 与真机  │
                      │ HTTP/SSE│        │    ┌─────────┐     │ 端到端  │
                      │ CLI/MCP │        └───▶│  WP-05  │────▶│  联调   │
                      └─────────┘             │ DSH插件 │     └─────────┘
                                              └─────────┘
```

- **可并行区间**：`WP-01` 验收后，`WP-02` 与 `WP-03` 可并行；`WP-03` 验收后，`WP-04` 与 `WP-05` 可并行。

---

## 二、工作包清单

| 编号 | 阶段 | 名称 | 前置依赖 | 交付边界（Scope） | 确定性验收判据 |
|---|---|---|---|---|---|
| **WP-01** | Phase 1 | Rust 工程骨架 + SQLite WAL + 领域状态机 + WBS DAG 内核 | 无 | 初始化 `agent-hub/` Cargo 工程与配置结构；SQLite schema 与 WAL 迁移；7 组逻辑表 CRUD；**工作包**状态机与转移守卫；DAG 无环校验、依赖解锁与 `max_concurrency` 槽位调度；**蓝图**只读守卫；5 类**裁决单**状态逻辑；预留 `Notifier` trait。 | `cargo test` 全绿，覆盖非法状态转移拦截、DAG 成环拒绝、并行解锁顺序、并发上限、蓝图只读、5 类裁决单与急停恢复；不含 HTTP/Git 真实执行逻辑。 |
| **WP-02** | Phase 2 | Git Worktree 隔离 + 集成分支合入清理 + 机械门禁 | WP-01 | 管理**集成分支**（`hub/<req-id>`）与每**工作包**独立 worktree/临时分支；单包合入冲突检测（首次退回、二次升级）；两级自动清理（单包合入即清 + 需求收口/取消兜底清零 + 手动 `cleanup`）；交工前置机械门禁（干净工作区、新 commit、真实 `git diff --stat`、实跑 `verify_cmd` 退出码校验）。 | 基于真实临时 Git 仓库的 `cargo test` 全绿，含并发 worktree 不串味、合并冲突重试、两级清理后 `git worktree list` 与临时分支 0 残留、`verify_cmd` 失败拦截 3 次熔断。 |
| **WP-03** | Phase 2 | HTTP/SSE 服务 + CLI + MCP Server | WP-01 | 基于 Axum 暴露 SPEC 定义的全量 REST API 与带单调事件 ID 的 SSE 流（仅绑定 `127.0.0.1`）；集成 `agent-hub` CLI（`serve / mcp / wait / status / pause / resume / cleanup`）；实现 stdio `agent-hub mcp` 薄代理工具集；接通 `WP-02` Git/门禁接口（先可用 trait 注入，待 `WP-02` 合入后接线）。 | 针对真实本地 `serve` 进程的集成测试 `cargo test` 全绿，含 HTTP 状态流转、SSE 断线补拉、`agent-hub wait` 阻塞唤醒与退出码、`agent-hub mcp` stdio 调用往返。 |
| **WP-04** | Phase 3 | 内嵌单页 Web 看板 | WP-03 | 使用 `rust-embed` 内嵌轻量单页 Web 看板：5 列看板（待开发/开发中/待审阅/待裁决/已完成）、「待裁决收件箱」**裁决单**批复、**工作包**详情（只读**蓝图** + 时间轴 + **会话链** + **接力单**）、手动录入需求与工作包、单包/全局急停开关。 | `cargo build --release` 单二进制启动后访问看板零外部静态资源依赖，所有核心交互直连真实 API 通过冒烟验证。 |
| **WP-05** | Phase 3 | `dsh-hub-bridge` Cordis Host 插件 | WP-03 | 在独立插件目录实现 DSH 0.4.0-alpha.1 Host 插件：基于 `fetch` + `ReadableStream` 的 SSE 消费与重连；`create` + 显式 `mount('standard')` + `sessionTitle.rename` + `workspace.attachSession` + `followup`；`hub_get_context / hub_submit / hub_save_handoff / hub_escalate` 原生 Host Tool（绑定 `exec.agent?.id`）；交工边界 `400,000 tokens` / `3 轮` 自动**接力单**轮转；`turn/end`、`agent/error` 与 `pendingInput` 看门狗上报。 | Fake Cordis `ctx` + Mock `agent-hub` HTTP/SSE 自动化测试全绿（覆盖全部关键路径）；并完成本机 DSH `link:` 安装加载冒烟。 |
| **WP-06** | Phase 4 | 通用角色 Skills 与真机端到端联调 | WP-02, WP-04, WP-05 | 编写 `hub-architect` 与 `hub-tech-lead` 两份 `SKILL.md`；在测试小仓库上跑通「Antigravity 审阅席建需求锁蓝图 → `agent-hub wait` 休眠 → DSH 插件拉原生会话实现 → 机械门禁 → 审阅打回/通过 → 合入**集成分支** → 收口 0 残留 worktree」完整闭环。 | 留存完整联调验收记录（看板截图/状态日志、DSH 会话链记录、触发过至少一次机械门禁或打回/轮转、`git worktree list` 0 残留）。 |

---

## 三、Phase 1（`WP-01`）编码派发指令卡

> 以下内容可直接复制发给编码**执行端**（DSH）。

```markdown
你现在入驻 **交付席**，执行 **Agent Hub 的 WP-01（Phase 1：Rust 工程骨架 + SQLite WAL + 领域状态机 + WBS DAG 内核）**。

### 1. 必读权威文档（动手前先读完）
- `<repo-root>\GLOSSARY.md`（严格使用统一领域术语）
- `<repo-root>\docs\SPEC.md`
- `<repo-root>\docs\adr\0001-rust-single-binary-and-dual-tool-surface.md`
- `<repo-root>\docs\adr\0002-worktree-isolation-and-mechanical-gate.md`
- `<repo-root>\docs\adr\0003-event-driven-wakeup-and-400k-handoff-rotation.md`

### 2. 目标与改动边界（Scope）
- 工作目录：`<repo-root>\`
- 搭建清晰的 Rust 工程骨架（推荐单 crate 或轻量 workspace，确保后续 WP-02/WP-03/WP-04 可平滑接入）。
- 实现配置模型（默认值严格对齐 SPEC：`max_concurrency=3`、`max_review_rounds=3`、`max_gate_retries=3`、`max_conflict_retries=1`、`handoff_token_threshold=400_000`、`handoff_round_threshold=3`、`stall_timeout_minutes=25`、`architect_rotate_hint_rounds=10`）。
- 实现 SQLite（WAL 模式 + 外键约束）持久层与自动建表迁移，覆盖 SPEC 定义的 7 组核心表：`initiatives`、`work_packages`、`work_package_deps`、`timeline_events`、`session_chain`、`handoffs`、`decisions`。
- 实现核心领域服务与状态机：
  - **工作包**状态机完整转移与非法转移拒绝；
  - **需求单**与**蓝图**只读保护（锁定后非主人裁定禁止改写）；
  - WBS DAG 批量创建事务校验（环检测、跨需求单引用拒绝）、前置依赖全部 `DONE` 才从 `BLOCKED_BY_DEP` 解锁到 `READY_FOR_DEV`、并发上限 `max_concurrency` 认领控制；
  - **推进轮**、机械门禁失败次数、冲突重试次数的计数与熔断转 `BLOCKED_ON_HUMAN` + 创建对应**裁决单**；
  - 5 类**裁决单**红线的枚举、生成与批复恢复状态流转；
  - 单**工作包**与全局 `PAUSED` 急停及恢复原状态；
  - **会话链**登记、轮转归档（`ROTATED`）与**接力单**保存/读取；
  - 预留 `Notifier` trait 与默认 Noop 实现。

### 3. 禁止触碰项（Non-Goals）
- 不要实现真实的 `git worktree` / merge / `verify_cmd` 执行（留给 WP-02）。
- 不要启动 Axum HTTP/SSE 服务、CLI 子命令、MCP Server 或 Web 看板（留给 WP-03 / WP-04）。
- 不要修改 `agent-hub/docs/` 下的权威文档或 `agent-hub/GLOSSARY.md`，也不要修改仓库内其他子项目。
- 不要引入 IM 推送（QQ/企业微信）SDK。

### 4. 验收命令（必须全部通过）
在 `<repo-root>\` 下执行：
- `cargo test`
- `cargo clippy --all-targets -- -D warnings`（如无异常阻断）

### 5. 测试要求（只测外部行为）
使用临时 SQLite 文件/内存隔离，至少覆盖：
1. 完整正常流转：`DRAFT → READY_FOR_DEV → IN_DEV → GATE_CHECKING → IN_REVIEW → MERGING → DONE` 及非法跃迁报错；
2. DAG 环检测（自环、二元环、三元环）、上游未全部 `DONE` 时下游保持 `BLOCKED_BY_DEP`、全部 `DONE` 后自动解锁；
3. `max_concurrency` 上限拦截与释放后补位；
4. 锁定**蓝图**后**交付席**改写被拒绝，经主人**裁决单**放行后可更新版本；
5. 机械门禁连败 3 次、审阅打回满 3 次、合入冲突第 2 次、异常/阻塞/超时、高风险标记均正确转入 `BLOCKED_ON_HUMAN` 并生成对应类型**裁决单**，批复后正确恢复；
6. 单包急停与全局急停冻结认领/推进，恢复后精确还原原状态；
7. **会话链**顺序登记、`ROTATED` 归档与最新**接力单**存取。

### 6. 交工汇报格式
完成后请按以下结构汇报（保持精简）：
1. 新增/修改的文件清单与模块职责；
2. `cargo test`（与 `clippy`）真实执行结果摘要；
3. 设计取舍或与 SPEC 存在的任何偏差/疑问（无则写「无」）。
```
