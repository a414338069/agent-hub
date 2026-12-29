# Agent Hub macOS 打包与制品构建指南

本文档面向负责在 macOS 上构建 Agent Hub 桌面端制品（`.app` / `.dmg` / `.tar.gz`）的同事。

> [!IMPORTANT]
> **首次真机编译提示**：当前 macOS 跨平台适配层（`src/desktop/{app,autostart,config,layout,single_instance}.rs`、`src/harness/env.rs`、`src/runner/` 与 `scripts/package-macos.sh`）是在 Windows 主机上完成编写并经 Windows 回归验证的，尚未在真实 macOS 上做过首轮编译与 GUI 实测。请按文末「首次 macOS 实测清单」逐项核对；如遇小编译/行为差异，回传报错即可快速收口。

---

## 1. 环境准备

- **系统**：macOS 13 (Ventura) 或更高版本（推荐 Apple Silicon Mac）
- **Xcode Command Line Tools**：
  ```bash
  xcode-select --install
  ```
- **Rust 工具链**（`rust-toolchain.toml` 已统一为 `stable`，包含 `clippy` / `rustfmt`）：
  ```bash
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
  # 若需打 Universal2（arm64 + x86_64 双架构通用包），额外安装目标：
  rustup target add aarch64-apple-darwin x86_64-apple-darwin
  ```
- **Node.js 24+**（运行四套桥接的 Node 单元测试时需要，打包本身不依赖 Node；但运行期托管 Pi / Codex / Claude Worker 需要 `node` 在 PATH 中，GUI `.app` 已自动补全 PATH，见 §5）
- **Python 3**（macOS 自带或 Xcode CLT 提供，用于解析 `cargo metadata`）

---

## 2. 拉取代码并运行基线测试

```bash
git clone https://github.com/a414338069/agent-hub.git
# 或使用 SSH：
# git clone git@github.com:a414338069/agent-hub.git
cd agent-hub

# Rust 核心与桌面端单元测试
cargo test --lib
cargo test --features desktop --lib desktop::

# 可选：DSH 桥接插件 Node 测试
node --test dsh-hub-bridge/test/*.test.js

# 四套桥接 Node 测试（v0.6.0）
node --test pi-hub-bridge/test/*.test.mjs
node --test codex-hub-bridge/test/*.test.mjs
node --test claude-hub-bridge/test/*.test.mjs

# 托管器与执行端装配 Rust 回归
cargo test --test runners
cargo test --test harness_adapters
```

---

## 3. 一键打包 macOS 制品

```bash
chmod +x scripts/package-macos.sh

# 默认：按当前机器原生架构打包（arm64 或 x86_64）
./scripts/package-macos.sh
```

常用参数：

```bash
# 指定目标架构（arm64 / x86_64 / universal）
./scripts/package-macos.sh --arch universal

# 自定义输出目录与版本号
./scripts/package-macos.sh --arch arm64 --out-dir dist/macos --version 0.6.0

# 跳过 DMG，只生成 .app 与 .tar.gz
./scripts/package-macos.sh --skip-dmg

# 使用 Developer ID 证书正式签名
./scripts/package-macos.sh --arch universal --sign "Developer ID Application: Your Name (TEAMID)"
```

### 制品清单（默认输出到 `dist/macos/`）

| 文件 | 说明 |
|---|---|
| `Agent Hub.app` | 可直接运行的 macOS 应用包（含 `Contents/MacOS/agent-hub-desktop`、`agent-hub`、`AgentHub.icns`、`skills/`，以及 `Contents/Resources/` 下 `dsh-hub-bridge/`（17 个文件）、`codex-hub-bridge/`（9 个文件）、`claude-hub-bridge/`（9 个文件）三套运行期桥接） |
| `AgentHub-<version>-macos-<arch>.dmg` | 拖拽安装镜像（内含 `Agent Hub.app` 与 `/Applications` 快捷方式） |
| `AgentHub-<version>-macos-<arch>.tar.gz` | 便携压缩包 |
| `SHA256SUMS.txt` | 归档制品的 SHA-256 校验值 |

> 脚本会显式排除三套桥接的 `test/` 与 `test-kit/`，并校验必需文件齐全，不把测试代码打进制品。
>
> **`pi-hub-bridge` 说明**：`.app` 不落盘 `pi-hub-bridge/` 目录，但 `scripts/package-macos.sh` 构建的 `agent-hub` 二进制通过 `rust-embed` 内嵌全部四套桥接（`dsh` 17、`pi` 10、`codex` 9、`claude` 9）。执行端装配会把 `pi-hub-bridge`（10 个文件）释放到 Pi Agent 扩展目录，并在交付席时把 `codex-hub-bridge` / `claude-hub-bridge` 释放到 `~/Library/Application Support/agent-hub/<bridge>/`（与 `.app` 内的三套散装目录互为兜底，运行期以二进制内嵌版本为准）。

---

## 4. 冒烟与运行验证

### 无头冒烟测试

```bash
"dist/macos/Agent Hub.app/Contents/MacOS/agent-hub-desktop" --smoke
```

预期进程在数秒内完成服务启动、WebView 就绪检查并正常退出（exit code 0）。`--smoke` 会禁用本地 Worker 托管器、不拉起任何外部 Worker，`/api/runners/status` 返回 `enabled: false`；同时使用隔离的 `smoke-harness` 目录，不读写真实用户配置。

### 图形界面验证

1. 打开 `dist/macos/Agent Hub.app`（或拖拽到 `/Applications` 后启动）。
2. 检查默认数据目录是否创建在 `~/Library/Application Support/agent-hub/`（含 `agent-hub.db`、`worktrees/`、`webview2/`、`desktop.log`）。
3. 确认右上角菜单栏出现蜂巢图标，且顶栏与悬浮小窗均能正常打开。
4. 确认主窗口中 `Cmd+C` / `Cmd+V` / `Cmd+X` / `Cmd+A` / `Cmd+Q` 可用。
5. 执行端装配里完成一次 Pi / Codex / Claude 交付席装配，确认桥接释放目录出现在 `~/Library/Application Support/agent-hub/{codex-hub-bridge,claude-hub-bridge}/`、`<pi_agent_dir>/extensions/pi-hub-bridge/`（`pi_agent_dir` 默认 `~/.pi/agent`），行内托管状态能变为「托管运行中」。

---

## 5. 跨平台托管器、PATH 补全与登录 shell（v0.6.0）

### 托管器

- **生命周期**：内嵌桌面端（非 `--smoke`）启动时调用 `AppState::start_runners()` 启动 `RunnerSupervisor`（Rust `src/runner/`），退出 / `Drop` 时优雅停止全部托管的 CLI 桥接 Worker。DSH Desktop 由自身插件宿主运行，不在托管器内。
- **受管执行端**：`pi_agent`、`codex_cli`、`claude_code`；只有对应执行端在交付席池 `tech_leads` 中、用户未暂停、桥接已释放、`node` 与对应 CLI 均已探测时才自动拉起 `node <bridge>/worker.mjs --base-url <hub_url>`。
- **状态与日志**：`running`（托管运行中）/ `paused`（已暂停）/ `stopped`（未启用）/ `missing_prereq`（缺少前置）/ `missing_bridge`（缺少前置，桥接未释放）/ `crashed`（启动异常）。异常退出按 `2s → 5s → 15s` 退避重启，连续失败 5 次熔断；stdout / stderr 最近 100 行环形日志供行内「查看托管日志」查看。暂停 / 恢复与重启通过 `/api/runners/:id/toggle`、`/api/runners/:id/restart` 完成（需桌面写入令牌 + 同源校验）。

### 进程组、stdin 生命线与退出

- **macOS / Unix**：`ManagedChild` 以 `Command::process_group(0)` 为每个 Worker 建独立进程组；停止时先向进程组发 `SIGTERM`，宽限 5 秒未退出则 `SIGKILL`（`kill(-pgid, ...)` 覆盖子孙进程）。`ManagedChild` 持有 Worker stdin 的匿名管道写端不关闭——Hub 正常退出会停止并回收进程树，Hub 崩溃时内核关闭写端，托管模式（`AGENT_HUB_MANAGED_BY_HUB=1`）下的 Worker 读到 EOF 即回收自己的 CLI 子进程并退出，不留孤儿。
- **Windows（对照）**：`CREATE_NO_WINDOW` 无黑框 + Job Object `KILL_ON_JOB_CLOSE`，关闭 Job 句柄即回收整棵进程树。
- **日志**：`src/runner/logbuf.rs` 按行缓存最近 100 行 stdout / stderr（单行最长 4000 字符），通过 `GET /api/runners/:id/logs` 返回；不会把日志写入 `desktop.log` 代替托管日志。

### macOS GUI `.app` 的 PATH 补全

- GUI `.app` 由 Finder / LaunchServices 启动时默认 PATH 很短。`src/runner/path.rs` 为托管 Worker 生成有效 PATH：先放探测到的 `node` 与已探测 CLI 所在目录，再合并**登录 shell PATH 缓存**（`$SHELL -ilc` 探测一次后进程内缓存；未设 `SHELL` 时回退 `/bin/zsh`）与已知工具目录兜底：`/opt/homebrew/bin`、`/usr/local/bin`、`~/.volta/bin`、`~/.local/bin` 以及所有 `~/.nvm/versions/node/*/bin`，去重后导出给 Worker。`src/harness/env.rs` 的 `macos_probe_path` 用同一套 `preferred / fallback` 探测 `node` / `pi` / `codex` / `claude`。
- 若登录 shell 的 PATH 配置在 dotfiles 中，请确认交互式登录 shell（`-ilc`）能输出完整 PATH；否则把 `node` 与对应 CLI 放到上述已知目录之一。
- 运行期资产由二进制内嵌并释放；`dsh-hub-bridge` 的插件安装仍走 DSH 官方 CLI（探测官方式 `.app` 内 `Contents/Resources/runtime/cli/bin/dsh`），失败时保留已释放文件并给出手动步骤。

---

## 6. 分发、签名与 Gatekeeper

### 团队内测（默认 ad-hoc 签名 `-`）

默认打包使用 ad-hoc 签名。若同事从网盘/IM 下载 `.dmg` 并拖到 `/Applications` 后遇到“已损坏，无法打开”或 Gatekeeper 拦截，执行一次隔离属性移除即可：

```bash
xattr -dr com.apple.quarantine "/Applications/Agent Hub.app"
```

### 对外公开发布（Developer ID + 公证）

1. 使用 `--sign "Developer ID Application: ..."` 重新打包并加 hardened runtime（按需在脚本的 `codesign` 行加上 `--options runtime --timestamp`）。
2. 提交 Apple 公证并钉票据：
   ```bash
   xcrun notarytool submit dist/macos/AgentHub-0.6.0-macos-universal.dmg \
     --keychain-profile "<your-notary-profile>" --wait
   xcrun stapler staple dist/macos/AgentHub-0.6.0-macos-universal.dmg
   ```

---

## 7. macOS 上的 DSH Desktop 桥接说明

- **自动探测路径**：`src/harness/env.rs` 会按顺序探测：
  1. `/Applications/DeepSeek Harness.app/Contents/Resources/runtime/cli/bin/dsh`
  2. `~/Applications/DeepSeek Harness.app/Contents/Resources/runtime/cli/bin/dsh`
- Codex / Claude 的目录探测优先级：`codex_home` / `claude_config_dir` 用户自定义 > 环境变量 `CODEX_HOME` / `CLAUDE_CONFIG_DIR` > `~/.codex` / `~/.claude`；Claude 配置文件在自定义配置目录时为 `<claude_config_dir>/.claude.json`，否则 `~/.claude.json`。执行端装配的 Codex / Claude 详情行会展示当前探测路径与自定义覆写输入。
- 若本地 DSH Desktop 安装在其他目录或官方 CLI 路径不同，装配页会自动优雅降级，保留已释放的桥接目录与 `SKILL.md`，并给出手动安装步骤（在 DSH Desktop 的 **Plugins → Add plugin** 选择对应目录）。
- 永不修改 DSH 的 `app.asar` 或手改 `~/.dsh/profiles/desktop/package.json`。

---

## 8. 首次 macOS 实测清单

请在第一次真机打包时重点确认以下 7 项：

1. **`tao` / `wry` / `tray-icon` 编译**：确认 `cargo build --release --features desktop --bin agent-hub-desktop` 零错误通过，且 `Cargo.toml` 的 `[target.'cfg(windows)'.dependencies]` 未在 macOS 拉入 `windows-sys`。
2. **菜单栏点击与悬浮窗定位**：确认 `StartCause::Init` 中创建 `TrayIcon` 后不崩溃，左键点击菜单栏图标时悬浮窗落在图标**下方**且不超出屏幕左右边界。
3. **WKWebView 快捷键**：确认主窗口输入框中 `Cmd+C` / `Cmd+V` / `Cmd+X` / `Cmd+A` 正常，关闭主窗口只隐藏不退出，点 Dock 图标（`Event::Reopen`）能重新呼出主窗口。
4. **开机自启动（LaunchAgent）**：切换托盘菜单「开机自启动」，确认写入/删除 `~/Library/LaunchAgents/com.agenthub.desktop.plist`，且路径含空格时 XML 正常转义。
5. **本地 Worker 托管器**：勾选 Pi / Codex / Claude 进入交付席池，确认 `GET /api/runners/status` 返回 `enabled:true` 且对应 runner 变为 `running`（PID 非空、`effective_config.node_path` / `cli_path` / `bridge_worker` / `path` 均有值）；退出 `.app` 后确认 `pgrep -f "worker.mjs"` 与对应 CLI 进程已全部消失、无孤儿；强制结束 Hub 进程模拟崩溃后确认 Worker 因 stdin EOF 自行退出。同步验证暂停/恢复、重启与 `GET /api/runners/:id/logs` 返回最近日志。
6. **PATH 补全与登录 shell**：从 Finder 启动 `.app`（而非终端里直接执行二进制），确认托管 Worker 的 `effective_config.path` 包含登录 shell PATH 与 `/opt/homebrew/bin`、`/usr/local/bin`、`~/.volta/bin`、`~/.local/bin`、`~/.nvm/versions/node/*/bin`，`node` / `pi` / `codex` / `claude` 可被探测；把某个 CLI 临时移出 PATH 时，行内状态应变为「缺少前置」而非崩溃。
7. **桥接资产与自动交付**：核对 `.app/Contents/Resources/` 下 `dsh-hub-bridge`（17 个文件）、`codex-hub-bridge`（9 个）、`claude-hub-bridge`（9 个）齐全且无 `test/` / `test-kit/`；执行端装配后确认释放目录位于 `~/Library/Application Support/agent-hub/`，Codex / Claude 行内显示桥接已释放与在线徽标；看板顶栏 / 悬浮窗四端徽标能读取 `sse_subscribers_by_client.{dsh_bridge,pi_bridge,codex_bridge,claude_bridge}`，跑一单 Codex 或 Claude 交付确认会话链 `harness` 与 Token 账本 4 桶上报正确。
