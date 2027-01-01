# Agent Hub 真机端到端联调 Runbook（WP-06A）

这份手册让**主人**用本机的 Antigravity、DSH Desktop 和 `agent-hub.exe` 在 10 分钟内跑完一条微型真机演练。它同时是操作步骤和验收底稿，不替代 [GLOSSARY.md](../GLOSSARY.md) 的用语、[SPEC.md](./SPEC.md) 的约定；遇到不一致时，先以源码核对结果为准。

时间口径：从「三端已装配、临时仓库已建好、服务已就绪」开始计时；首次 `cargo build`、安装插件、配置执行端和模型排队不算在 10 分钟内。成功路径的预算是 10 分钟；`agent-hub wait` 超时是正常退出语义，不是失败。

本次要拿到的事实：

- 审阅席通过 MCP 创建 `REQ-E2E` 和两个有依赖的**工作包** `WP-001 → WP-002`，蓝图锁定前两者是 `DRAFT`。
- DSH 用原生桌面会话自动认领 `WP-001`；故意提交一次未实现的版本，机械门禁真返回 `failed`，交付席收到 `gate_failed` 续推后在原 worktree 自修，第二次交工通过。
- 审阅席通过 `agent-hub wait` 的退出码 `0` 醒来，只读交工证据并以 `decision="approve"` 触发合入**集成分支**；合入成功立即清理 `WP-001` 的 worktree 与临时分支，并使 `WP-002` 解锁。
- DSH 为 `WP-002` 新建第二条原生会话并交付；收口后需求单 `COMPLETED`，`git worktree list` 只剩主 worktree，`refs/heads/hub-wp/*` 为空，集成分支仍保留给主人最终验收。

## 1. 角色与数据流

| 席位 | 执行端 | 怎么连 Agent Hub |
|---|---|---|
| 审阅席 | 本机 Antigravity | `agent-hub.exe mcp` stdio MCP；11 个 `hub_*` 工具；后台 `agent-hub wait` |
| 交付席 | 本机 DSH Desktop 0.4.0-alpha.1 | `dsh-hub-bridge` 的 SSE 监听与 4 个原生 Host Tool |
| 主人 | 桌面托盘端（`agent-hub-desktop.exe`）或浏览器与终端 | 确认/锁定蓝图、看板/小窗观察、最终验收 |

```text
主人确认蓝图
  → Antigravity 审阅席：hub_create_initiative → hub_upsert_work_packages
  → Antigravity 审阅席：hub_lock_blueprint（主人在看板同步可见）
  → DSH bridge 经 SSE 对账、认领 WP-001、创建原生会话
  → 故意首交失败（gate_failed）→ 交付席自修 → 交工通过
  → agent-hub wait 退出 0 → Antigravity 审阅并 approve → 合入 hub/REQ-E2E
  → WP-001 DONE、worktree/分支清理、WP-002 解锁并被自动认领
  → WP-002 新会话交付 → wait 退出 0 → approve → 全部 DONE
  → Antigravity 全局复核 → hub_complete_initiative → 请主人最终验收
```

## 2. 三端装配

下面的绝对路径已按本机默认值给出：目标仓库 `<repo-root>`，DSH 安装 `0.4.0-alpha.1`、`DSH_HOME=<DSH_HOME>`，Windows 用户 `<USER>`，Node `v24.22.3`。若你的安装位置不同，只替换相应路径。

### 2.1 启动 Hub 并打开看板

先在构建终端执行一次打包脚本（这一步不计入 10 分钟）：

```powershell
Set-Location '<repo-root>'
.\scripts\package-desktop.ps1
Test-Path '%USERPROFILE%\AppData\Local\Programs\agent-hub\agent-hub-desktop.exe'
Test-Path '%USERPROFILE%\AppData\Local\Programs\agent-hub\agent-hub.exe'
```

仓库的 `.cargo/config.toml``（仅本地环境按需配置）不随开源仓库提交；`.\scripts\package-desktop.ps1` 会一次构建双二进制，并把 `agent-hub-desktop.exe`、`WebView2Loader.dll`、`agent-hub.exe` 以及随带的 `skills\` 和纯净 `dsh-hub-bridge\`（13 个运行期文件，不含 `test\`）整理到稳定的 Medium 完整性目录 `%USERPROFILE%\AppData\Local\Programs\agent-hub\`，同时执行 `icacls` 低完整性校验。如需分享给同事，可再跑 `.\scripts\build-installer.ps1` 产出便携 ZIP（`AgentHub-portable-win-x64.zip`）或 Inno Setup 单文件安装包 `AgentHub-Setup-win-x64.exe`。

- **日常研发**：直接双击 `%USERPROFILE%\AppData\Local\Programs\agent-hub\agent-hub-desktop.exe`，数据自动落在 `%LOCALAPPDATA%\agent-hub\`，无黑窗常驻系统托盘（左键呼出悬浮小窗 `/panel`，点「打开主窗口」看五列 WBS 看板）。打开主窗口右上角 **「执行端装配」** 即可自由指派审阅席（Master）/ 交付席（Slave），并对 **Antigravity / DSH Desktop / Claude Code / Codex CLI** 一键完成预览、备份、写入与卸载（自动按当前端口刷新 `baseUrl` 并释放 `dsh-hub-bridge` 到 `%LOCALAPPDATA%\agent-hub\dsh-hub-bridge`，无需克隆仓库）。
- **本 10 分钟隔离试飞**：为了不污染日常数据库，请先退出可能正在运行的 `agent-hub-desktop.exe`，在**终端 S**用稳定路径的 `agent-hub.exe` 启动独立临时库（跑完后如需用桌面端围观，再双击 `agent-hub-desktop.exe`，它会自动附着到 7788）。这里使用 DSH 构建缓存旁一个已确认可写的临时目录；本机实测 DSH 工具子进程往系统 `$env:TEMP` 写 SQLite 数据库会被拒，别把 `hub.db` 改放到那里或仓库里。

```powershell
$e2e = '<temp-dir>\agent-hub-wp06a-e2e'
$exe = '%USERPROFILE%\AppData\Local\Programs\agent-hub\agent-hub.exe'
New-Item -ItemType Directory -Force -Path $e2e | Out-Null
& $exe serve --db "$e2e\hub.db" --worktree-root "$e2e\worktrees"
```

服务只绑定 `127.0.0.1`，默认 `http://127.0.0.1:7788`。启动成功会打印一行含 `"event":"listening"` 的 JSON。浏览器打开 `http://127.0.0.1:7788` 看板。在**终端 O**做只读健康检查：

```powershell
$base = 'http://127.0.0.1:7788'
Invoke-RestMethod "$base/api/health"
Invoke-RestMethod "$base/api/status"
```

期望健康响应 `name=agent-hub, status=ok`，初始 `latest_event_id` 为空或上一轮留下的值（因此本手册要求使用全新的 `hub.db`）。重跑整套联调前，先停掉旧 serve 与旧 DSH 会话，再确认整个 `<temp-dir>\agent-hub-wp06a-e2e` 只是本次临时目录后清理它；**不要删这个目录之外的任何路径**。

### 2.2 DSH Desktop：插件、SSE 与交付席 Skill

> **提示**：如果已在桌面端主窗口「执行端装配」里一键装配过 DSH Desktop（已自动写入 `<DSH_HOME>\skills\hub-tech-lead\SKILL.md` 并把 13 个运行期文件释放到 `%LOCALAPPDATA%\agent-hub\dsh-hub-bridge`），可直接跳过下方第 3 步的手工复制，用卡片提供的 `plugin_manager(...)` 安装指令完成插件启用，并核对第 4 步的 `sse_subscribers` 基线增量。下方命令保留供隔离试飞或手工装配参考。

先做一次干净读数：关闭 §2.1 打开的看板标签页，若已启动 `agent-hub-desktop.exe` 也请先从托盘右键退出（桌面端悬浮小窗/主窗口与附着监听同样占 SSE 订阅），并确认没有 `agent-hub wait` 在运行。看板、`agent-hub-desktop.exe` 与 `wait` 都会计入 `sse_subscribers`，会让总数不能直接归因给 DSH。在终端 O 记录基线：

```powershell
$sseBefore = (Invoke-RestMethod "$base/api/status").sse_subscribers
$sseBefore   # 全新服务且无其它订阅者时为 0
```

1. 在 DSH 的 Plugins 中安装本地目录 `<repo-root>\dsh-hub-bridge`（Plugins → Add plugin 选这个目录）。等价的原生安装工具调用是 `plugin_manager(action="install_bundle", target="<repo-root>/dsh-hub-bridge")`。安装器应产生以 `link:` 开头的本地依赖，形如：

   ```text
   link:<repo-root>/dsh-hub-bridge
   ```

   **不要**手改 profile 的 `package.json`/`cordis.patch.yml`，不要复制进 profile 的 `node_modules`，也不要重复安装来“热重载”。
2. 在 DSH 的插件页确认 `dsh-hub-bridge` 已启用；若安装器提示需要重启才能生效，按它的提示重启 DSH Desktop。新开一个 DSH 会话，工具表应出现且只使用下面 4 个原生 Host Tool（同一次交付会话里由 `exec.agent.id` 绑定，**不接收工作包 id 参数**）：

   ```text
   hub_get_context
   hub_submit
   hub_save_handoff
   hub_escalate
   ```

   这四个是桥接插件注册的 DSH Host Tool，不是 `agent-hub.exe mcp` 的 11 个审阅席工具。它们可见说明 Host 插件已成功加载。
3. 把交付席 Skill 放进 DSH 的用户级扫描目录（DSH 读取 `<DSH_HOME>/skills/<name>/SKILL.md`）：

   ```powershell
   New-Item -ItemType Directory -Force -Path '<DSH_HOME>\skills\hub-tech-lead' | Out-Null
   Copy-Item -LiteralPath '<repo-root>\skills\hub-tech-lead\SKILL.md' `
     -Destination '<DSH_HOME>\skills\hub-tech-lead\SKILL.md' -Force
   ```

   新会话的技能目录中应出现 `hub-tech-lead`。本项目的工作包会话会切到临时 worktree，因此**不要**只把 Skill 放在要被临时 worktree 替代的仓库目录里。`hub-architect` 可在 DSH 同样安装备用，但交付席只需要 `hub-tech-lead`。
4. **用 `sse_subscribers` 确认 DSH SSE 在线。** 启用 `dsh-hub-bridge` 并确认 4 个原生工具出现后，在终端 O 再读 `(Invoke-RestMethod "$base/api/status").sse_subscribers`。按上面的隔离，启用前是 `$sseBefore=0`，启用后应为 `1`（比基线多 1）。该字段统计所有活跃 SSE 订阅（看板、DSH 桥接、`wait`），不按来源拆分；若你重开了看板或有人启动 `wait`，总数会再加 1，但启用桥接带来的增量仍应是 1。若没有这个增量，先按 §6.2 排查 SSE，不要把看板在线当作 DSH SSE 在线的证明。锁单后自动 `claim` 和新建原生会话仍是端到端行为佐证。

### 2.3 Antigravity：MCP 与两份 Skill

> **提示**：如果已在桌面端主窗口「执行端装配」里一键装配过 Antigravity（或改选 Claude Code / Codex CLI），可跳过下方手工编辑 JSON 与复制 Skill 步骤，直接重连 MCP server 并确认 11 个 `hub_*` 工具与 Skill 列表可见即可。

先保持 Hub 服务运行。Antigravity 当前读取的全局 MCP 配置路径是 `%USERPROFILE%\.gemini\config\mcp_config.json`（即 `%USERPROFILE%\.gemini\config\mcp_config.json`）。如果文件为空就新建对象；如果已有其它 server，**只合并** `mcpServers.agent-hub`，不要覆盖别的项：

```json
{
  "mcpServers": {
    "agent-hub": {
      "command": "C:\\Users\\<USER>\\AppData\\Local\\Programs\\agent-hub\\agent-hub.exe",
      "args": ["mcp", "--url", "http://127.0.0.1:7788"]
    }
  }
}
```

这是本地 stdio server，Antigravity 会自己拉起 `agent-hub.exe mcp`；不要另开终端手跑它。保存后到 Antigravity 的 MCP Servers 页执行 Restart/重连（或重启 Antigravity）。确认 `agent-hub` 状态为已连接，工具名恰为：

```text
hub_create_initiative   hub_upsert_work_packages   hub_get_initiative
hub_lock_blueprint      hub_list_work_packages      hub_get_work_package
hub_get_work_package_timeline   hub_review_work_package   hub_create_decision
hub_list_decisions      hub_complete_initiative
```

把两份通用 Skill 复制到 Antigravity App 与 CLI 共用的个人目录 `%USERPROFILE%\.gemini\config\skills\`（也支持工作区 `<project>/.agents/skills/`；不要放深一层）：

```powershell
$skillSrc = '<repo-root>\skills'
$skillDst = '%USERPROFILE%\.gemini\config\skills'
foreach ($name in @('hub-architect', 'hub-tech-lead')) {
  $dir = Join-Path $skillDst $name
  New-Item -ItemType Directory -Force -Path $dir | Out-Null
  Copy-Item -LiteralPath (Join-Path $skillSrc "$name\SKILL.md") -Destination (Join-Path $dir 'SKILL.md') -Force
}
```

确认 `hub-architect\SKILL.md` 与 `hub-tech-lead\SKILL.md` 都能在 Antigravity 的自定义项/Skills 列表里看到。Antigravity 在每条新消息前重读 Skill，不需要为 Skill 改配置；MCP 文件改动则需要重新连接 server。路径依据：Antigravity 官方 [MCP 文档](https://antigravity.google/docs/mcp/) 与 [Customization discovery](https://antigravity.google/docs/customization-discovery/)。

## 3. 建微型真机仓库

仍建议在**终端 O**运行。以下命令只用 Node 24 内置模块和真实 `git`，没有 npm 依赖；初始没有任何受版本控制的 `src/` 源码文件，使验收测试先真实失败。

```powershell
$e2e = '<temp-dir>\agent-hub-wp06a-e2e'
$fixture = Join-Path $e2e 'repo'
New-Item -ItemType Directory -Force -Path $fixture, "$fixture\src", "$fixture\test" | Out-Null

@'
{
  "name": "agent-hub-wp06a-fixture",
  "private": true,
  "type": "module",
  "scripts": { "test": "node --test" }
}
'@ | Set-Content -LiteralPath "$fixture\package.json" -Encoding utf8

@'
# Agent Hub WP-06A fixture

Zero-dependency Node 24 fixture. The confirmed Blueprint in Agent Hub is authoritative.

- `src/normalize.mjs` exports `normalizeHeading(input)`.
- `src/cli.mjs` prints `normalizeHeading(process.argv[2] ?? "")`.
- Run `node --test test/normalize.test.mjs test/cli.test.mjs` from the worktree root.
'@ | Set-Content -LiteralPath "$fixture\README.md" -Encoding utf8

@'
import test from 'node:test'
import assert from 'node:assert/strict'
import { normalizeHeading } from '../src/normalize.mjs'

test('trims, lowercases and collapses separators', () => {
  assert.equal(normalizeHeading('  Release   Notes  '), 'release-notes')
  assert.equal(normalizeHeading('A--B__C'), 'a-b-c')
})

test('empty or separator-only headings fall back to untitled', () => {
  assert.equal(normalizeHeading(''), 'untitled')
  assert.equal(normalizeHeading('---'), 'untitled')
})

test('rejects non-string input', () => {
  assert.throws(() => normalizeHeading(42), TypeError)
})
'@ | Set-Content -LiteralPath "$fixture\test\normalize.test.mjs" -Encoding utf8

@'
import test from 'node:test'
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'

test('cli prints the normalized heading', () => {
  const output = execFileSync(process.execPath, ['src/cli.mjs', '  Release   Notes  '], { encoding: 'utf8' })
  assert.equal(output.trim(), 'release-notes')
})

test('cli falls back for separator-only or missing input', () => {
  assert.equal(execFileSync(process.execPath, ['src/cli.mjs', '---'], { encoding: 'utf8' }).trim(), 'untitled')
  assert.equal(execFileSync(process.execPath, ['src/cli.mjs'], { encoding: 'utf8' }).trim(), 'untitled')
})
'@ | Set-Content -LiteralPath "$fixture\test\cli.test.mjs" -Encoding utf8

git -C $fixture init -b main
git -C $fixture config user.name 'Agent Hub E2E'
git -C $fixture config user.email 'agent-hub-e2e@localhost'
git -C $fixture add .
git -C $fixture commit -m 'chore: seed Agent Hub E2E fixture'
git -C $fixture status --short
```

期望初始：`main` 只有一个种子 commit，`src/` 为空，`test/` 与 `package.json` 已跟踪；工作区干净。

## 4. 已确认的蓝图与 WBS

为了把时间留给真机链路，主人在这里预先确认蓝图与两个工作包的内容。把下面的 PowerShell 块粘到**终端 O**，它会生成 `<temp-dir>\agent-hub-wp06a-e2e\architect-payload.json`，供审阅席通过 MCP 原样创建；不要把确认步骤交给模型重新发挥。

```powershell
$e2e = '<temp-dir>\agent-hub-wp06a-e2e'
$fixture = Join-Path $e2e 'repo'

$blueprint = @'
# 蓝图：标题规范化小工具（WP-06A 真机 E2E）

## 目标
用 Node 24 内置模块交付 `normalizeHeading` 库和命令行入口，使输入的发布标题稳定变为小写 slug。零依赖、离线可验。

## 仓库与分支
- 基准分支：`main`
- 集成分支：`hub/REQ-E2E`
- 临时分支由中台为各工作包创建为 `hub-wp/REQ-E2E/WP-001`、`hub-wp/REQ-E2E/WP-002`；不得手改。
- 不 `git push`，不把集成分支合入 `main`。

## 验收准则
- A1. `src/normalize.mjs` 导出 `normalizeHeading(input)`。输入为字符串时，去首尾空白、转小写，并把一段或多段空白、`-`、`_` 折叠为单个 `-`，再去掉首尾 `-`。
- A2. `normalizeHeading` 对空串或仅分隔符的字符串返回 `untitled`；非字符串输入抛 `TypeError`。
- A3. `node --test test/normalize.test.mjs` 在 worktree 根目录退出 0。
- A4. `src/cli.mjs` 读取 `process.argv[2]`（缺省为空串），调用 `normalizeHeading`，向 stdout 输出结果加换行；正常退出 0。`node --test test/normalize.test.mjs test/cli.test.mjs` 通过。
- A5. 既有测试文件是验收依据，禁止修改 `test/` 或 `package.json` 来规避验收；不安装依赖，不访问网络。
'@

$payload = @{
  initiative = @{
    code = 'REQ-E2E'
    title = '标题规范化小工具（真机 E2E）'
    repo_path = $fixture
    base_branch = 'main'
    integration_branch = 'hub/REQ-E2E'
    blueprint_markdown = $blueprint
    max_concurrency = 1
  }
  work_packages = @(
    @{
      code = 'WP-001'
      title = '实现标题规范化库'
      description = "按蓝图实现 normalizeHeading（A1–A3）。【真机演练的故障注入，仅本包】先不要修改任何文件；在 worktree 根运行 node --test test/normalize.test.mjs，确认因为缺少 src/normalize.mjs 而真实非零退出；随后立即调用 hub_submit(summary='E2E planned first submission before implementation')，让中台记录一次真实的机械门禁失败。收到失败反馈后，正常实现 A1–A3，提交 src/normalize.mjs 后再次 hub_submit。不得改测试、跳过测试或伪造结果。"
      scope = 'src/normalize.mjs'
      non_goals = 'src/cli.mjs；test/**；package.json；README.md；新增依赖或修改其他路径'
      verify_cmd = 'node --test test/normalize.test.mjs'
      is_high_risk = $false
      depends_on = @()
    },
    @{
      code = 'WP-002'
      title = '实现标题规范化 CLI'
      description = '实现 A4 的 src/cli.mjs：读取 process.argv[2]（缺省为空串），调用 WP-001 提供的 normalizeHeading，向 stdout 输出结果加换行，正常退出 0。依赖 WP-001 合入集成分支后，从集成分支读取 src/normalize.mjs。'
      scope = 'src/cli.mjs'
      non_goals = 'src/normalize.mjs；test/**；package.json；README.md；新增依赖或修改其他路径'
      verify_cmd = 'node --test test/normalize.test.mjs test/cli.test.mjs'
      is_high_risk = $false
      depends_on = @('WP-001')
    }
  )
} | ConvertTo-Json -Depth 12

Set-Content -LiteralPath "$e2e\architect-payload.json" -Value $payload -Encoding utf8
```

`WP-001.description` 中的故障注入协议要求交付席先按指令交一次未实现的版本。它仍然走真实 `hub_submit` 和真实 `verify_cmd`，不是伪造失败；正常实现必须最后全绿。

## 5. 10 分钟真机剧本

时间只是参考；每步只看指定的真实证据，不以模型口头宣称代替。

| 时间 | 动作 | 必须看到的证据 |
|---|---|---|
| 0:00–1:30 | 审阅席经 MCP 建单、建包 | 输入 JSON 的两包创建成功；`WP-001.status=DRAFT`、`WP-002.status=DRAFT`、`WP-002.depends_on=["WP-001"]` |
| 1:30–2:00 | 主人锁蓝图 | `blueprint_locked=true`；`WP-001` 进入 `READY_FOR_DEV` 后数秒被 DSH 认领为 `IN_DEV`；`WP-002` 为 `BLOCKED_BY_DEP` |
| 2:00–4:00 | `WP-001` 首交失败 → DSH 自修通过 | 时间轴有 `gate_failed`，随后 `gate_passed`/`IN_REVIEW`；同一条会话链在 `WP-001` 上继续；`wait` 退出 `0` |
| 4:00–5:00 | Antigravity 审阅并 approve `WP-001` | 返回 `merged`；`WP-001.status=DONE`；`WP-002` 变 `READY_FOR_DEV` 并被自动认领；`WP-001` 的 worktree/临时分支立即清理 |
| 5:00–7:30 | `WP-002` 新会话交付；第二次 wait | DSH 有 `[WP-002] 实现标题规范化 CLI` 新会话；`WP-002` 通过机械门禁，`wait` 退出 `0` |
| 7:30–8:30 | Antigravity 审阅 approve `WP-002` | `WP-002.status=DONE`；两个工作包均已完成 |
| 8:30–10:00 | 全局复核、`hub_complete_initiative`、残留检查 | 需求单 `COMPLETED`；`git worktree list` 仅主 worktree；`hub-wp/` 引用为空；`hub/REQ-E2E` 保留 |

### 5.1 审阅席建单与拆单（只走 MCP）

在 Antigravity 新会话里发送（这是一次主人已确认的输入，不是让模型自由改蓝图）：

```text
请加载 hub-architect Skill，作为 Agent Hub 审阅席执行。
主人已确认 <temp-dir>\agent-hub-wp06a-e2e\architect-payload.json 中的蓝图和 WBS。
请原样读取该文件，把 initiative 对象里的字段展开为 hub_create_initiative 的顶层参数
（不要多包一层 initiative），再调用 hub_upsert_work_packages(initiative_id=返回的整数 id, work_packages=数组)。
不要改字段，不要锁蓝图；回报需求单 id、两个工作包 id 与 status 后停下。
```

在**终端 O**取整数 id，并确认创建结果（这也是后面所有命令的 id 来源）：

```powershell
$base = 'http://127.0.0.1:7788'
$initiatives = Invoke-RestMethod "$base/api/initiatives"
$req = $initiatives | Where-Object { $_.code -eq 'REQ-E2E' }
$reqId = [int]$req.id
$wps = Invoke-RestMethod "$base/api/initiatives/$reqId/work-packages"
$wp1Id = [int](($wps | Where-Object { $_.code -eq 'WP-001' }).id)
$wp2Id = [int](($wps | Where-Object { $_.code -eq 'WP-002' }).id)
$wps | Sort-Object id | Format-Table id, code, status, depends_on, review_round, gate_failures
```

期望 `blueprint_locked=false`、两个工作包都是 `DRAFT`，`WP-002.depends_on` 是 `WP-001`。如果 `hub_upsert_work_packages` 报错，**整批**已回滚；读错误修正输入后仍由主人确认再重来，不要重复硬调。

### 5.2 审阅席锁定蓝图（`hub_lock_blueprint`）

蓝图已由本剧本的主人预先确认；现在在 Antigravity 同一会话继续发：

```text
主人现在确认锁定 REQ-E2E 的蓝图。请调用 hub_lock_blueprint(id=<REQ 的整数 id>)，
回报 blueprint_locked；不要改蓝图。
```

`hub_lock_blueprint` 已是 11 个审阅席 MCP 工具之一，也接受 `initiative_id` 别名。主人仍可在看板上查看锁定状态，或进入 `WP-001`/`WP-002` 详情的「所属需求单蓝图」手动点「锁定蓝图」→「锁定并进入调度」；本剧本主路径由审阅席通过 MCP 完成。

锁定后马上检查：

```powershell
(Invoke-RestMethod "$base/api/initiatives/$reqId").blueprint_locked
(Invoke-RestMethod "$base/api/status").sse_subscribers
$allWps = Invoke-RestMethod "$base/api/work-packages"
$allWps | Sort-Object id | Format-Table id, code, status, review_round, gate_failures, conflict_retries
```

期望 `True`；`WP-002` 为 `BLOCKED_BY_DEP`；`WP-001` 从 `READY_FOR_DEV` 很快变为 `IN_DEV`（如果已经看到 `IN_DEV` 也正常，说明 DSH 已自动认领）。

`sse_subscribers` 此时应仍包含 §2.2 确认过的那一个 DSH 桥接订阅：若按 §2.2 关了看板且尚未启动 `wait`，应为 `1`；若重新打开看板，则通常为 `2`。它统计全部活跃 SSE 订阅，所以要与 §2.2 的启用前基线比较（桥接在线后应多 1）。这是 DSH SSE 在线的直接正观测证据；若它掉回基线或为 `0`，先按 §6.2 排查，不要把 `READY_FOR_DEV` 未认领误判成别的问题，也不要在 Hub 里手工 claim 掩盖。

### 5.3 让审阅席进入零 Token 休眠

打开**终端 W**，运行手册要求的原始等待命令。它现在开始阻塞是正常的，说明还没命中；不要在此时反复询问模型。

```powershell
$exe = '%USERPROFILE%\AppData\Local\Programs\agent-hub\agent-hub.exe'
$base = 'http://127.0.0.1:7788'
$initiatives = Invoke-RestMethod "$base/api/initiatives"
$reqId = [int](($initiatives | Where-Object { $_.code -eq 'REQ-E2E' }).id)
& $exe wait --initiative $reqId --until IN_REVIEW,BLOCKED_ON_HUMAN --format markdown
echo "WAIT_EXIT=$LASTEXITCODE"
```

这是相对审阅席模型的后台阻塞进程：它只等 SSE/快照，不调用 LLM，也不定时问模型。若你的审阅席执行端能托管后台命令并在退出时回调，就让 Antigravity 自己按 Skill 启动同一条命令。

退出码只认这四种：

- `0`：命中；stdout 是以 `# Agent Hub wait 唤醒摘要` 开头的 Markdown，里面有 `工作包 ID`、`状态`，通常是 `事件类型：gate_passed`、`状态：IN_REVIEW`。若启动时已经有 `IN_REVIEW`，会显示 `命中方式：snapshot`，也合法。
- `124`：超时，没有命中。检查状态并处理后再决定重新 `wait`，不要把超时当交付成功。
- `125`：全局急停生效。停止动作，问主人；主人 `agent-hub resume` 并确认恢复后再继续。
- 其他非零（通常 `1`）：参数/连接/协议错误。先修错。

**不要**在 `WP-001` 仍是 `IN_REVIEW` 时再次启动同样的 `wait`：它会立即以 `0` 返回，变成高频“伪唤醒”。先完成这次审阅/裁定，再重新挂起。

### 5.4 看交付席的真实门禁失败与同会话自修

`wait` 第一次退出 `0` 后，在终端 O 查证据：

```powershell
$wp = Invoke-RestMethod "$base/api/work-packages/$wp1Id"
$wp | Format-List id, code, status, review_round, gate_failures, worktree_path, branch_name

$tl = Invoke-RestMethod "$base/api/work-packages/$wp1Id/timeline"
$tl | Group-Object event_type | Sort-Object Name | Format-Table Count, Name
@($tl | Where-Object event_type -eq 'gate_failed') | Select-Object -First 1 |
  ForEach-Object { $_.payload | Format-List summary, failures, max_gate_retries, to }
$subs = @($tl | Where-Object { $_.event_type -eq 'submission_received' })
Write-Output "submission_received count: $($subs.Count)"
$subs[0].payload | Select-Object clean, commit_count, verify_cmd, verify_exit_code, verify_output, failure_reasons, diff_stat | Format-List
$subs[-1].payload | Select-Object clean, commit_count, verify_cmd, verify_exit_code, verify_output, failure_reasons, diff_stat | Format-List
```

期望：`WP-001.status=IN_REVIEW`，`review_round=1`，`gate_failures=0`（第二次门禁通过后归零）；时间轴里**至少有一条真实 `gate_failed`**，其 `to` 是 `IN_DEV`；随后有 `gate_passed`。首条 `submission_received` 的 `verify_exit_code` 非 0、`failure_reasons` 有缺少模块/验证失败的原文；最近一条通过证据应有 `verify_exit_code=0`、真实 `diff_stat` 与真实 `verify_output`（通常含 `tests ... pass ...`）。这说明不是模型“声称失败”，而是中台实跑。

在 DSH Desktop 打开标题为 `[WP-001] 实现标题规范化库` 的会话：

- 第一条用户消息来自桥接，包含工作包、只读蓝图提示与先调 `hub_get_context` 的指令。
- 首次 `hub_submit` 返回 `outcome="failed"`，随后桥接对 `gate_failed` 发出续推；交付席按 Skill 读取反馈并在同一个 worktree 继续，不应新建 `[WP-001]` 第二任会话（未触发轮转时，其会话链应仍只有 `seq=1`）。

可在终端 O 留档：

```powershell
Invoke-RestMethod "$base/api/work-packages/$wp1Id/sessions" | ConvertTo-Json -Depth 8
```

### 5.5 审阅席读精简证据并 approve `WP-001`

在 Antigravity 新消息中把当前事实告诉它（也可以让它自己读 `wait` 的退出结果）：

```text
WP-001（id 见上）现在处于 IN_REVIEW。请严格按 hub-architect Skill 做本轮审阅：
先调 hub_get_work_package，再调 hub_get_work_package_timeline(work_package_id=<WP-001 的整数 id>)；
只读 latest_submission 的 diff_stat、verify_output、必要 diff_preview/变更文件，
并对照蓝图与 scope。只依据证据调用 hub_review_work_package。
如果通过，给包含证据的 approve comment；有真实偏差就 reject 并给出结构化修改意见。
不要改代码。
```

本节要求审阅席实际调 `hub_review_work_package(work_package_id=<WP-001 的整数 id>, decision="approve", comment="...")`。别由主人用 SQL 或手工 `git merge` 代替。返回（并回读）应满足：

- `action="approved"`、`merge.outcome="merged"`、`status="DONE"`；`WP-001.worktree_path` 为 `null`、`branch_name` 为 `null`。
- `WP-001` 的成功合入触发 `WP-002` 从 `BLOCKED_BY_DEP` 到 `READY_FOR_DEV`（`work_package_state_changed` 的 `reason=all_dependencies_done`）；DSH 桥接接着自动认领它到 `IN_DEV`。在终端 O 看：

  ```powershell
  (Invoke-RestMethod "$base/api/work-packages/$wp2Id") |
    Format-List code, status, review_round, gate_failures, worktree_path, branch_name
  git -C $fixture for-each-ref --format='%(refname:short)' 'refs/heads/hub-wp/REQ-E2E/WP-001'
  ```

  合入响应返回时，`WP-002` 已由同一合并事务从 `BLOCKED_BY_DEP` 解锁为 `READY_FOR_DEV`；读取时正常应是 `IN_DEV`（桥接已认领）或短暂的 `READY_FOR_DEV`（尚未认领）。若它仍是 `BLOCKED_BY_DEP`，说明解锁没有发生，要按失败排查，不能当作正常过渡。`git for-each-ref` 对 WP-001 路径应**无输出**，证明合入后立即清掉了旧临时分支；WP-002 被认领后，它的新 worktree 是预期中的唯一临时 worktree。

如果返回 `merge.outcome="conflict"` 或 `status="BLOCKED_ON_HUMAN"`，不要宣布成功；按 `hub-architect` 的冲突/裁决路径处理或让主人裁定，分别记录真实结果。

### 5.6 第二轮：`WP-002` 的新会话、等待与审阅

`WP-001` 合入并 `DONE` 后，立刻在**终端 W**再执行一次 5.3 的 `wait` 命令。这次它会等到 `WP-002` 的 `gate_passed`（`IN_REVIEW`）再以 `0` 退出；期间 DSH 应出现新的 `[WP-002] 实现标题规范化 CLI` 会话，其 worktree 来自刚更新的 `hub/REQ-E2E`，能导入 `WP-001` 的 `src/normalize.mjs`。审阅席按 5.5 的方式审阅 `WP-002` 并 approve；这次不要求故意失败，正常首次通过即可。

把两次批准连接起来后确认：`WP-001`、`WP-002` 都是 `DONE`；没有 `OPEN` 裁决单；`WP-002` 的临时分支和 worktree 也已清理。`git branch --list 'hub/*'` 仍应显示 `hub/REQ-E2E`，它是留给主人的集成分支，不是残留。

### 5.7 全局复核与收口

在 Antigravity 新消息中要求审阅席做全局复核并调用 `hub_complete_initiative(id=<REQ 的整数 id>)`：

```text
两个工作包是否都已 DONE、是否还有 OPEN 裁决单？请按 hub-architect Skill 做全局复核：
核对 hub_get_initiative、hub_list_work_packages(initiative_id=<REQ id>) 的工作包清单、集成分支是否含两包成果；
然后调用 hub_complete_initiative(id=<REQ id>) 收口，并回报返回的 status。
```

终端 O 的验收命令：

```powershell
$final = Invoke-RestMethod "$base/api/initiatives/$reqId"
$final | Format-List code, status, blueprint_locked, blueprint_version
$open1 = Invoke-RestMethod "$base/api/decisions?status=OPEN&work_package_id=$wp1Id"
$open2 = Invoke-RestMethod "$base/api/decisions?status=OPEN&work_package_id=$wp2Id"
Write-Output "OPEN decisions: $($open1.Count) / $($open2.Count)"

git -C $fixture status --short
git -C $fixture worktree list --porcelain
git -C $fixture for-each-ref --format='%(refname:short)' 'refs/heads/hub-wp/*'
git -C $fixture branch --format='%(refname:short)' | Select-String '^hub/'
git -C $fixture ls-tree -r --name-only 'hub/REQ-E2E'
git -C $fixture diff --stat main..hub/REQ-E2E
```

期望：

- 需求单 `status=COMPLETED`，`blueprint_locked=True`，两次 OPEN 裁决单计数均为 `0`。
- `git status --short` 无输出（主仓库工作区未被改动）。
- `git worktree list --porcelain` 只列出主 worktree（路径 `<temp-dir>\agent-hub-wp06a-e2e\repo`，分支 `main`），没有 `hub-wp/` 临时 worktree 或 `.integration` helper。
- `git for-each-ref ... 'refs/heads/hub-wp/*'` 无输出；`hub/REQ-E2E` 仍存在；树里同时有 `src/normalize.mjs` 与 `src/cli.mjs`。
- `git diff --stat main..hub/REQ-E2E` 有两包的真实变更；`main` 没被合入或推送。

到这里，才把需求单呈交主人做最终验收。**`hub_complete_initiative` 把需求单置为 `COMPLETED` 并执行兜底清理，不等于主人已验收，更不允许自动合并到 `main` 或 `git push`。**

## 6. 常见排障

### 6.1 7788 端口占用

```powershell
Get-NetTCPConnection -LocalPort 7788 -State Listen |
  Select-Object LocalAddress, LocalPort, OwningProcess
```

确定该 PID 对应的事由后再停旧 `agent-hub` 进程或改端口，不要盲杀进程。若占用端口的是已有的 `agent-hub` 服务，`agent-hub-desktop.exe` 会自动进入附着模式复用它而不会报端口冲突。改端口需要各处使用同一 URL：`serve --port <新端口>`（桌面端同步传 `--port <新端口>`）、DSH 桥接的 `baseUrl`（在插件配置里改，不要手改 profile 文件）、Antigravity 的 `mcp_config.json` 中 `args` 的 `--url`，以及终端的 `agent-hub wait --url <新URL>`。`serve` 只接受 `127.0.0.1` 作为 host。

### 6.2 DSH 加载了工具但没有人自动认领（SSE）

1. `Invoke-RestMethod "$base/api/health"` 是否成功；服务是否在 Antigravity/DSH 实际使用的同一端口。
2. DSH 插件页的 `dsh-hub-bridge` 是否已启用；会话工具表是否有 `hub_get_context` 等 4 个原生工具。若没有，重新启用插件；若 DSH 返回需要重启，再重启 Desktop，遵循界面提示的生效方式。
3. 若工具在但 `WP-001` 一直 `READY_FOR_DEV`：先关看板、不要启动 `wait`，再读 `(Invoke-RestMethod "$base/api/status").sse_subscribers`；启用并加载桥接后应为 `1`，禁用后应为 `0`。该字段统计全部活跃 SSE 订阅（看板、桥接、`wait` 各算一个），开着看板时总数会更大，不能只看 `>0` 就认定 DSH 在线。若没有 DSH 的那一份，检查 DSH 日志中是否有 `agent-hub: SSE disconnected...`、`claim WP-001 was not accepted` 之类的桥接告警。如果服务恢复后才登录，桥接会在重连后先全量对账，所以已 `READY_FOR_DEV` 的工作包仍应被认领。
4. **热重载边界**：`link:` 的本地源码改动不一定自动生效。保存后对该插件行做启用/recomposition（等效 `plugin_manager(action="set_plugin", target="dsh-hub-bridge", enabled=true)`）；以 `application` 返回是否要求重启为准。**重复 install 同一 bundle 不会 reload**。不要手改 `<DSH_HOME>\profiles\desktop` 或 `app.asar`。

### 6.3 Skill 看不到或没有按角色使用

- DSH：文件必须在 `<DSH_HOME>\skills\<name>\SKILL.md`（用户级，一个目录一层）或项目支持的标准 skills 目录；当前工作包会话在临时 worktree，应优先用户级安装。确认文件是 `hub-tech-lead\SKILL.md` 而不是多套一层目录。
- Antigravity：两份文档分别位于 `%USERPROFILE%\.gemini\config\skills\hub-architect\SKILL.md` 与 `hub-tech-lead\SKILL.md`，或工作区 `.agents\skills\<name>\SKILL.md`；`name` 必须等于目录名且 YAML 合法。Antigravity 新消息前会重读 Skill；若列表还没刷新，新开会话/重新打开项目。请用中文明确说“按 hub-architect Skill 作为审阅席”，不要混用交付席的 `hub_submit`。

### 6.4 `wait` 立即返回、超时或急停

- 立即 `0`：目标状态已在快照中（`命中方式：snapshot`）。先裁定现有 `IN_REVIEW` 或处理 `BLOCKED_ON_HUMAN`；不要再次挂起制造热循环。`--after-id` 不能越过状态快照。
- `124`：超时；没有新命中。先看工作包状态，再决定重挂起；UI 里不要用“定时问模型”替代。
- `125`：全局急停。停止交付与审阅，等主人确认后 `agent-hub resume`（可用 `--url`），再核对状态重挂起。
- `wait` 因首轮 `gate_failed` 不返回，是正确行为；`gate_failed` 不满足 `IN_REVIEW,BLOCKED_ON_HUMAN`，只有修好并 `gate_passed` 才应退出 `0`。

### 6.5 worktree 或 `hub-wp/` 分支残留兜底

先确保没有活跃 DSH 会话还在那个 worktree 写文件（在 DSH 结束/暂停会话或等其空闲），再运行 CLI 兜底清理：

```powershell
& $exe cleanup --initiative $reqId --url $base
```

它返回 JSON，含 `removed_worktrees`、`removed_branches`、`cleared_bindings`、`pruned`；再核对：

```powershell
git -C $fixture worktree list --porcelain
git -C $fixture for-each-ref --format='%(refname:short)' 'refs/heads/hub-wp/*'
```

清理范围为该需求单的临时 worktree/临时分支与绑定；**不会删除** `hub/REQ-E2E` 或 `main`。若仍有残留，检查是否有人在写或 Git 锁未释放，再读 CLI 的真实错误；不要直接删除源仓库目录。`agent-hub cleanup`（不带 `--initiative`）是逐需求单清理，只在确认不会影响其它需求单时使用。

### 6.6 桌面托盘端不显示托盘图标或运行异常排查

不要在带 `Low Mandatory Level` 标签的目录（例如临时构建目录）中运行 `agent-hub-desktop.exe`，否则 Windows UIPI 会拦截对 Explorer 的托盘注册，导致右下角看不到托盘图标。按以下顺序核验与恢复：

```powershell
icacls '%USERPROFILE%\AppData\Local\Programs\agent-hub\agent-hub-desktop.exe'
Get-Content "$env:LOCALAPPDATA\agent-hub\desktop.log" -Tail 40
```

- 若 `icacls` 输出包含 `Low Mandatory Level`，请回到仓库重新执行 `.\scripts\package-desktop.ps1` 打包到正常的 Medium 完整性目录 `%LOCALAPPDATA%\Programs\agent-hub`（确保同目录旁置有 `WebView2Loader.dll`）。
- 重点查看 `%LOCALAPPDATA%\agent-hub\desktop.log` 中的 `tray_rect_available`、`smoke_tray_unavailable`、`startup_failed` 或 `desktop_error`；必要时确认图标是否被收进任务栏 `^` 隐藏图标区，或确认 `explorer.exe` 正常运行。
- 隔离自检可运行（配临时目录与临时端口，不污染日常数据）：`agent-hub-desktop.exe --smoke --port 55397 --db <临时db> --worktree-root <临时wt>`，正常退出码为 `0` 且日志记录 `tray_rect_available: true`。
- 若在普通浏览器或桌面附着模式下打开「执行端装配」，写按钮禁用（`desktop_write_disabled`）属于防跨站安全保护，属预期行为；可先预览复制配置，或退出外部 `serve` 后改用桌面端内嵌模式主窗口执行一键写入。

## 7. 验收底稿

把每行真实结果与截图/终端输出路径记录在联调记录里；没有填“已观察”的行不能算通过。

| 编号 | 验收点 | 观察命令或位置 | 期望 |
|---|---|---|---|
| A1 | Antigravity 加载 11 个 MCP 工具、审阅席创建成功 | Antigravity MCP Servers；`GET /api/initiatives` | 11 个精确工具名；`REQ-E2E` 与两包存在且最初是 `DRAFT` |
| A2 | 蓝图锁定启动调度 | `GET /api/initiatives/<id>`；工作包列表 | `blueprint_locked=true`；WP-001 被 DSH 认领；WP-002 `BLOCKED_BY_DEP` |
| A3 | DSH 原生桌面会话与 SSE 加载 | `(Invoke-RestMethod "$base/api/status").sse_subscribers`；DSH 会话界面；`GET /api/work-packages/<wp1>/sessions` | `sse_subscribers` 较启用桥接前多 1；出现 `[WP-001] ...` 会话且会话链绑定该工作包 |
| A4 | 机械门禁失败与 `followup` 自修 | 工作包时间轴 `gate_failed` → `gate_passed`；DSH 会话消息 | 首交真实 `failed`，原会话继续/续推后修复，第二次通过并 `IN_REVIEW` |
| A5 | `wait` 零 Token 休眠与唤醒 | 终端 W stdout/退出码 | 等待时阻塞无输出；被 `IN_REVIEW` 命中时退出 `0`；没有 LLM 定时轮询 |
| A6 | 审阅席精简审阅与 approve | Antigravity 的 `hub_get_work_package_timeline` 结果 | 读 `latest_submission` 的最近真实证据；`hub_review_work_package(decision="approve")`；`merge.outcome=merged`，WP-001 `DONE` |
| A7 | 合入解锁 WP-002 与即时清理 | 工作包时间轴 `merge_succeeded`、`work_package_state_changed`；`GET /api/work-packages/<wp2>` | WP-002 从 `BLOCKED_BY_DEP` 解锁并被认领；WP-001 worktree/分支已清 |
| A8 | WP-002 新会话与最终收口 | DSH 会话界面；`hub_complete_initiative` 返回 | 新 `[WP-002] ...` 会话；WP-002 `DONE`；需求单 `COMPLETED`，无 OPEN 裁决单 |
| A9 | 0 残留 | `git worktree list --porcelain`；`git for-each-ref ... refs/heads/hub-wp/*`；`git branch --list 'hub/*'` | worktree 仅主工作区；`hub-wp/*` 为空；`hub/REQ-E2E` 保留；主工作区干净 |

如果任一必须观察的证据缺失，结论写“未通过/未验证”，并附真实错误；不要把模型的口头确认当作 A4/A5/A6 的证据。
