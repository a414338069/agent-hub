# Agent Hub macOS 打包与制品构建指南

本文档面向负责在 macOS 上构建 Agent Hub 桌面端制品（`.app` / `.dmg` / `.tar.gz`）的同事。

> [!IMPORTANT]
> **首次真机编译提示**：当前 macOS 跨平台适配层（`src/desktop/{app,autostart,config,layout,single_instance}.rs`、`src/harness/env.rs` 与 `scripts/package-macos.sh`）是在 Windows 主机上完成编写并经 Windows 回归验证的，尚未在真实 macOS 上做过首轮编译与 GUI 实测。请按文末「首次 macOS 实测清单」逐项核对；如遇小编译/行为差异，回传报错即可快速收口。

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
- **Node.js 24+**（仅运行 `dsh-hub-bridge` 单元测试时需要，打包本身不依赖 Node）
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
./scripts/package-macos.sh --arch arm64 --out-dir dist/macos --version 0.3.0

# 跳过 DMG，只生成 .app 与 .tar.gz
./scripts/package-macos.sh --skip-dmg

# 使用 Developer ID 证书正式签名
./scripts/package-macos.sh --arch universal --sign "Developer ID Application: Your Name (TEAMID)"
```

### 制品清单（默认输出到 `dist/macos/`）

| 文件 | 说明 |
|---|---|
| `Agent Hub.app` | 可直接运行的 macOS 应用包（含 `Contents/MacOS/agent-hub-desktop`、`agent-hub`、`AgentHub.icns`、`skills/`、纯净 16 文件版 `dsh-hub-bridge/`） |
| `AgentHub-<version>-macos-<arch>.dmg` | 拖拽安装镜像（内含 `Agent Hub.app` 与 `/Applications` 快捷方式） |
| `AgentHub-<version>-macos-<arch>.tar.gz` | 便携压缩包 |
| `SHA256SUMS.txt` | 归档制品的 SHA-256 校验值 |

> 脚本会显式排除 `dsh-hub-bridge/test/` 与 `dsh-hub-bridge/test-kit/`，不把测试代码打进制品。

---

## 4. 冒烟与运行验证

### 无头冒烟测试

```bash
"dist/macos/Agent Hub.app/Contents/MacOS/agent-hub-desktop" --smoke
```

预期进程在数秒内完成服务启动、WebView 就绪检查并正常退出（exit code 0）。

### 图形界面验证

1. 打开 `dist/macos/Agent Hub.app`（或拖拽到 `/Applications` 后启动）。
2. 检查默认数据目录是否创建在 `~/Library/Application Support/agent-hub/`（含 `agent-hub.db`、`worktrees/`、`webview2/`、`desktop.log`）。
3. 确认右上角菜单栏出现蜂巢图标，且顶栏与悬浮小窗均能正常打开。
4. 确认主窗口中 `Cmd+C` / `Cmd+V` / `Cmd+X` / `Cmd+A` / `Cmd+Q` 可用。

---

## 5. 分发、签名与 Gatekeeper

### 团队内测（默认 ad-hoc 签名 `-`）

默认打包使用 ad-hoc 签名。若同事从网盘/IM 下载 `.dmg` 并拖到 `/Applications` 后遇到“已损坏，无法打开”或 Gatekeeper 拦截，执行一次隔离属性移除即可：

```bash
xattr -dr com.apple.quarantine "/Applications/Agent Hub.app"
```

### 对外公开发布（Developer ID + 公证）

1. 使用 `--sign "Developer ID Application: ..."` 重新打包并加 hardened runtime（按需在脚本的 `codesign` 行加上 `--options runtime --timestamp`）。
2. 提交 Apple 公证并钉票据：
   ```bash
   xcrun notarytool submit dist/macos/AgentHub-0.3.0-macos-universal.dmg \
     --keychain-profile "<your-notary-profile>" --wait
   xcrun stapler staple dist/macos/AgentHub-0.3.0-macos-universal.dmg
   ```

---

## 6. macOS 上的 DSH Desktop 桥接说明

- **自动探测路径**：`src/harness/env.rs` 会按顺序探测：
  1. `/Applications/DeepSeek Harness.app/Contents/Resources/runtime/cli/bin/dsh`
  2. `~/Applications/DeepSeek Harness.app/Contents/Resources/runtime/cli/bin/dsh`
- 若本地 DSH Desktop 安装在其他目录或官方 CLI 路径不同，装配页会自动优雅降级，保留已释放的桥接目录与 `SKILL.md`，并给出手动安装步骤（在 DSH Desktop 的 **Plugins → Add plugin** 选择对应目录）。
- 永不修改 DSH 的 `app.asar` 或手改 `~/.dsh/profiles/desktop/package.json`。

---

## 7. 首次 macOS 实测清单

请在第一次真机打包时重点确认以下 4 项：

1. **`tao` / `wry` / `tray-icon` 编译**：确认 `cargo build --release --features desktop --bin agent-hub-desktop` 零错误通过，且 `Cargo.toml` 的 `[target.'cfg(windows)'.dependencies]` 未在 macOS 拉入 `windows-sys`。
2. **菜单栏点击与悬浮窗定位**：确认 `StartCause::Init` 中创建 `TrayIcon` 后不崩溃，左键点击菜单栏图标时悬浮窗落在图标**下方**且不超出屏幕左右边界。
3. **WKWebView 快捷键**：确认主窗口输入框中 `Cmd+C` / `Cmd+V` / `Cmd+X` / `Cmd+A` 正常，关闭主窗口只隐藏不退出，点 Dock 图标（`Event::Reopen`）能重新呼出主窗口。
4. **开机自启动（LaunchAgent）**：切换托盘菜单「开机自启动」，确认写入/删除 `~/Library/LaunchAgents/com.agenthub.desktop.plist`，且路径含空格时 XML 正常转义。
