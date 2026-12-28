# Agent Hub

Agent Hub 是本地优先的多执行端研发协同中台：把“定蓝图、拍板、验收”留给主人，把拆解、实现、门禁、审阅与接力交给审阅席和交付席自动闭环。默认只监听 `http://127.0.0.1:7788`，**永不自动 `git push`，也不替你合并主干**。

## 产品定位与双席架构

Agent Hub 把**席位**和**执行端**解耦：席位规定职责，执行端只是入驻席位的客户端。核心是 Rust 单二进制、SQLite WAL、内嵌 Web 看板、桌面托盘端与可选的 DSH 桥接插件。

| 角色 | 默认执行端与入口 | 职责 |
|---|---|---|
| 主人（你） | 看板 / 悬浮窗 / DSH 会话 | 起点定蓝图，红线点拍板，终点验收合主干 |
| 审阅席（Architect） | Antigravity + `hub-architect` Skill + 11 个 `hub_*` MCP 工具 | 拆 WBS、锁蓝图、低 Token `wait` 休眠、审阅 `approve / reject`、升级裁决单 |
| 交付席（Lead） | DSH Desktop + `dsh-hub-bridge` + `hub-tech-lead` Skill + 4 个原生工具 | 自动认领、独立 worktree 实现与自测、交工过机械门禁、按水位保存接力单 |
| Agent Hub 中台 | `agent-hub.exe` / 桌面端 | 需求单与 WBS DAG 调度、持久化、SSE 推送、Git 隔离与清理、机械门禁、MCP 代理 |

主链路：`需求单 → 只读蓝图 → 工作包（独立 worktree）→ hub_submit 机械门禁 → 审阅 approve → 集成分支 hub/<REQ> → 人工最终验收`。工作包卡住或遇到蓝图未覆盖的分叉时，会生成结构化裁决单进入「待裁决收件箱」等待主人拍板。

## Windows 安装指南

**运行要求**：Windows 10/11 x64，Microsoft Edge WebView2 Runtime。DSH 插件随包提供，无需手工搬文件；仓库开发与测试另需 Rust 工具链（见 `rust-toolchain.toml`）与 Node 24。

### 安装版（推荐）

1. 双击 `AgentHub-Setup-win-x64.exe`（0.3.0；由 `scripts\build-installer.ps1` 默认生成到 `%LOCALAPPDATA%\agent-hub-dist\`；直接编译 `scripts\agent-hub.iss` 时输出到 `dist\`）。
2. 按向导完成安装：按当前用户安装，不需要管理员权限，默认目录为 `%LOCALAPPDATA%\Programs\agent-hub`；可按需勾选桌面图标与安装后启动。
3. 启动后确认右下角系统托盘图标已出现。数据默认存放在 `%LOCALAPPDATA%\agent-hub\`（`agent-hub.db`、`worktrees\`、`webview2\`、`desktop.log`）。

### 便携版

1. 将 `AgentHub-portable-win-x64.zip` 解压到普通目录，例如 `%LOCALAPPDATA%\Programs\agent-hub`（压缩包内为 `agent-hub\` 目录，含 `agent-hub-desktop.exe`、`WebView2Loader.dll`、`agent-hub.exe`、`skills\`、纯净的 `dsh-hub-bridge\` 及 `SHA256SUMS.txt`）。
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
- **实时桥接徽标**：主看板与悬浮窗顶部显示 `● DSH 桥接在线` / `● DSH 桥接离线`（服务端未返回按端统计时为「未知」）。桥接连接或断开后无需刷新页面即可切换；桌面端内置监控计入 `desktop` 分类，不冒充桥接连接。
- **0.3 看板体验**：侧边栏默认筛选「进行中」（`ACTIVE` + `PAUSED`），不把已收口历史单灌满看板；窄屏（`< 960px`）自动退化为抽屉遮罩。右侧工具栏提供 `看板 | 列表` 切换：切到「已结束」或点选 `COMPLETED` / `CANCELLED` 需求单时自动切到列表视图并给出轻量提示，切回「进行中」或 `ACTIVE` / `PAUSED` 需求单时自动切回看板视图，也可随时手动覆盖。看板 5 列固定在视口高度内、每列独立滚动；「已完成」列改为紧凑单行卡片，默认只展示最新 5 条并可展开其余，也可一键折叠为右侧窄条。列表视图按需求单折叠分组，组内工作包一行一个，点击任意行滑出右侧详情抽屉。

## 一键「执行端装配」

在桌面端主窗口顶栏点击**「执行端装配」**，无需手改 JSON / TOML、寻找 Skill 文件或手动安装 DSH 插件：

1. 选择审阅席（默认 Antigravity）与交付席（默认 DSH Desktop），首批支持 Antigravity、DSH Desktop、Claude Code、Codex CLI。
2. 查看 4 张执行端卡片的只读探测结果，点「预览改动」核对文件路径、配置片段与 DSH 插件安装动作。
3. 点「确认写入配置」：写入前自动生成 `.bak-<时间戳>` 备份；也可用「卸载配置」精确移除 `agent-hub` 项（DSH 开发态链接会保留）。

各执行端自动处理范围：

- **Antigravity / Claude Code**：保序合并 JSON MCP 配置并写入角色 `SKILL.md`。
- **Codex CLI**：无损合并 `[mcp_servers.agent-hub]` 并写入角色 `SKILL.md`。
- **DSH Desktop**：写入 `<DSH_HOME>\skills\`，把 16 个内嵌运行期 `dsh-hub-bridge` 文件释放到 `%LOCALAPPDATA%\agent-hub\dsh-hub-bridge\`（按当前端口刷新 `baseUrl`），随后通过 **DSH 官方桌面 CLI**（`<InstallLocation>\resources\runtime\cli\bin\dsh.cmd`，由注册表只读探测，绝不使用全局 npm `dsh.cmd`）静默执行 `dsh.cmd plugin --profile desktop add link:<bridge_dir>` 自动安装插件，并回读 `profiles/desktop/package.json` 校验安装/启用状态。卡片补齐「插件已安装」「桥接在线」徽标、官方 CLI 探测路径、当前插件来源与「开发态已保护」提示。
  - **开发态保护**：检测到 `is_dev_link` 时保留本机开发源码链接，不执行覆盖安装，并在预览与装配结果中明确提示「开发态已保护」。
  - **重启提示**：安装后若插件未自动启用或 DSH 正在运行，会提示重启 DSH Desktop 并在 Plugins 页面确认 `dsh-hub-bridge` 已启用。
  - **优雅降级**：找不到官方 CLI 或命令失败时保留已释放的桥接目录与 Skill，并在结果中给出可复制目录与手动安装指引（`Plugins → Add plugin` 或 `plugin_manager(action="install_bundle", target="...")`）。
  - **只读探查**：仅只读解析 DSH profile 的 `package.json`，不直接手改 `package.json` / `cordis.patch.yml`，也不修改 `app.asar`。

写入配置只在桌面端主窗口内嵌模式下放行（随机桌面令牌 + 同源校验，防 CSRF）；在普通浏览器或附着模式下仍可只读探测、预览改动和复制配置。

装配完成后，DSH Desktop 卡片应显示「插件已安装」与「桥接在线」徽标；按结果提示重启 DSH Desktop 并在 **Plugins** 页面确认 `dsh-hub-bridge` 已启用（降级场景按给出的手动步骤安装）。新会话确认出现 `hub_get_context`、`hub_submit`、`hub_save_handoff`、`hub_escalate` 4 个原生工具，并看主看板/悬浮窗顶部徽标变为 `● DSH 桥接在线`。

## DSH 设置 → Agent Hub 桥接

安装并启用 `dsh-hub-bridge` 后，打开 **DSH 设置 → Agent Hub 桥接**。该设置页由 `dsh-hub-bridge/client.js` 注册，保存后热生效，**无需重启 DSH**：

- **交付席执行模型（独立选模型）**：首项为「跟随 DSH 全局默认（当前：`<provider>/<model>`）」，其后按 Provider 分组列出模型目录；可为交付席单独选择 `provider / model / reasoningEffort`，支持思考强度的模型会联动显示思考强度下拉。模型目录为空或不可用时，可手填 Provider、Model 与思考强度。
- **Agent Hub 服务地址与连通性测试**：填写 `baseUrl`（默认 `http://127.0.0.1:7788`），点「测试连接」探测 `<baseUrl>/api/status` 并显示 HTTP 状态码与耗时；同时显示桥接自身的「已连接 / 连接中 / 已断开」状态。
- **接力轮转阈值**：设置 `handoffTokenThreshold`（默认 `400000`）与 `handoffRoundThreshold`（默认 `3`），只接受正整数。
- **生效范围**：模型覆盖对后续认领/恢复的会话立即生效，已运行的会话不受影响；`baseUrl` 变化会立即中止旧 SSE 连接并按新地址重连。若运行环境无法持久化，设置页会提示仅内存生效。
- **插件运行期资产**：`dsh-hub-bridge` 共 16 个运行期文件（根目录 5 个 + `lib\` 11 个），`test\` 与 `test-kit\` 不随包发布；插件零外部 npm 运行时依赖，使用 Node 内置模块即可运行。

> 本地 `link:` 源码改动不会自动热重载；如需加载新源码，按 DSH 返回的提示重新启用/recomposition，必要时重启 DSH。重复安装同一个 bundle 不会重新加载。不要手改 DSH profile 的 `package.json` / `cordis.patch.yml`、不要把插件拷进 `node_modules`、不要改 `app.asar`。

## 日常 5 步工作流

1. **起点：聊清需求与蓝图（主人 + 审阅席）** — 在审阅席执行端说明目标仓库、基准分支和需求背景，先澄清边界、架构约束与可检查的验收准则，再产出蓝图与 WBS 拆分建议。
2. **拍板并放行（审阅席 → 中台 → 交付席）** — 确认各工作包的 `scope`、`non_goals`、`verify_cmd` 与依赖后，审阅席创建需求单、原子创建工作包、锁定蓝图，并启动 `agent-hub wait --initiative <ID> --until IN_REVIEW,BLOCKED_ON_HUMAN --format markdown` 进入 0 Token 休眠。交付席在并发上限内自动认领，在独立 `git worktree` 实现、自测并 `hub_submit` 过机械门禁；门禁失败由原会话自修；达到 400,000 tokens 或 3 轮时提示保存接力单并轮转。
3. **过程围观** — 左键点托盘图标看悬浮小窗，或打开主看板。查看默认「进行中」需求单、工作包 5 阶段、并发占用、移交证据；用左侧常驻需求单侧边栏的搜索与状态分段快速定位，切到「已结束 / 全部」查看历史，并在看板 / 列表双视图间切换（已结束需求单自动进入列表视图）。点开工作包卡片可看只读蓝图、时间轴、会话链与接力单；点开 DSH 会话标题可看完整实现过程。
4. **红线拍板与急停** — 五类红线（连续门禁失败/审阅打回、蓝图越界、合入冲突、执行异常、高风险）会生成裁决单并置顶到「待裁决收件箱」，支持采纳建议、指令批示、重置重试、取消工作包或放行高风险。看板顶栏支持全局急停/恢复，工作包卡片支持单包暂停/恢复。
5. **终点：最终验收与合入主干（主人）** — 审阅席 `approve` 后工作包合入集成分支 `hub/<REQ>` 并解锁下游；全部收口后中台清空临时 worktree 与 `hub-wp/` 分支，但保留集成分支。由你检查后再自行合并/推送：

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
# 核心回归：DSH 桥接 Node 测试 + Rust 核心/HTTP/桌面资产测试
node --test dsh-hub-bridge/test/*.test.js
cargo test --lib
cargo test --test ux01_subscribers_sse
cargo test --test web_assets
cargo test --test harness_adapters
cargo test --test harness_api
cargo test --test http_api
```

## 文档导航

- [macOS 打包与制品构建指南](docs/MACOS-PACKAGING.md) — macOS `.app` / `.dmg` / `.tar.gz` 一键构建、签名公证与首次真机验证清单
- [Agent Hub 使用指南（HTML）](docs/agent-hub-使用指南.html) — 图文心智模型、首次装配、日常 5 步、试飞与排障 FAQ
- [全局规格说明 SPEC](docs/SPEC.md) — 产品问题、解决方案、用户故事与系统规格
- [领域术语表 GLOSSARY](GLOSSARY.md) — 需求单、蓝图、工作包、席位、执行端、接力单等标准用语
- [端到端试飞 Runbook](docs/E2E-RUNBOOK.md) — 临时测试仓上的微型闭环与验收步骤
- [DSH 桥接插件说明](dsh-hub-bridge/README.md) — 插件配置、设置 API、运行行为与本地测试
- [WBS 与交付拆分](docs/WBS.md) — 需求与工作包组织说明
- 架构决策记录：[ADR 0001 单二进制与双工具面](docs/adr/0001-rust-single-binary-and-dual-tool-surface.md) · [ADR 0002 worktree 隔离与机械门禁](docs/adr/0002-worktree-isolation-and-mechanical-gate.md) · [ADR 0003 事件唤醒与 400K 轮转](docs/adr/0003-event-driven-wakeup-and-400k-handoff-rotation.md)

## 开源许可

本项目以 [MIT License](LICENSE) 开源发布。

边界：Agent Hub 只在本机 `127.0.0.1` 提供服务和 MCP 代理；蓝图只读、变更走裁决单；不自动 push、不自动合入主干；不修改 DSH `app.asar` 或 DSH profile。
