//! End-to-end tests for the managed local CLI runner supervisor.
//!
//! Every test runs fake Node worker scripts in temp directories against a
//! loopback hub. No real Pi/Codex/Claude CLI, LLM, or host harness directory
//! is touched: `HarnessEnv` paths all live below the fixture tempdir.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agent_hub::harness::adapters::save_prefs;
use agent_hub::harness::{HarnessEnv, HarnessId, RunnerConfig, SeatPrefs};
use agent_hub::runner::{
    RunnerInfo, RunnerLogsPayload, RunnerSettings, RunnerState, RunnersStatusPayload,
};
use agent_hub::server::{self, AppState, ServerOptions, SharedGitEngine};
use agent_hub::LocalGitEngine;
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio::time::sleep;

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const DISABLED_MESSAGE: &str = "托管器在当前模式下已禁用（--smoke 或未启用桌面托管）。";

fn find_node() -> PathBuf {
    let clis = HarnessEnv::probe_clis(std::env::var_os("PATH"), &[], &[], &|path| path.exists());
    clis.node
        .expect("node executable must be available on PATH to run runner tests")
}

fn write_script(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create script parent");
    }
    fs::write(path, contents).expect("write script");
}

fn js_path(path: &Path) -> String {
    serde_json::to_string(&path.to_string_lossy().into_owned()).expect("encode js path")
}

/// A worker that records its pid/argv/env, keeps running and exits cleanly
/// when its stdin lifeline receives EOF or when the Unix group gets SIGTERM.
fn stay_script(info_log: &Path) -> String {
    format!(
        r#"import {{ appendFileSync }} from 'node:fs'
const info = {{
  pid: process.pid,
  argv: process.argv.slice(2),
  cwd: process.cwd(),
  env: {{
    base: process.env.AGENT_HUB_BASE_URL ?? null,
    managed: process.env.AGENT_HUB_MANAGED_BY_HUB ?? null,
    runner: process.env.AGENT_HUB_RUNNER_ID ?? null,
    model: process.env.AGENT_HUB_PI_MODEL ?? null,
    thinking: process.env.AGENT_HUB_PI_THINKING ?? null,
    permission: process.env.AGENT_HUB_PERMISSION_MODE ?? null,
    piCmd: process.env.AGENT_HUB_PI_CMD ?? null,
    path: process.env.PATH ?? '',
    workPackage: process.env.AGENT_HUB_WORK_PACKAGE_ID ?? null,
  }},
}}
appendFileSync({log}, JSON.stringify(info) + '\n')
console.log('fake worker ready')
console.error('fake worker stderr line')
process.stdin.resume()
process.stdin.on('end', () => process.exit(0))
setInterval(() => {{}}, 1000)
"#,
        log = js_path(info_log),
    )
}

/// A worker that crashes immediately after recording its pid.
fn crash_script(marker_log: &Path) -> String {
    format!(
        r#"import {{ appendFileSync }} from 'node:fs'
appendFileSync({log}, `${{process.pid}}\n`)
console.error('fake crash boom')
process.exit(3)
"#,
        log = js_path(marker_log),
    )
}

/// A worker that fills the log ring buffer with 120 ordered stdout lines.
/// A single stream keeps the cross-line order deterministic.
fn ring_log_script() -> String {
    r#"for (let i = 0; i < 120; i += 1) console.log(`stdout-${i}`)
process.stdin.resume()
process.stdin.on('end', () => process.exit(0))
setInterval(() => {}, 1000)
"#
    .to_owned()
}

/// A worker tree that ignores SIGTERM and stdin EOF, forcing the supervisor
/// to escalate to SIGKILL / Job Object termination and still reclaim both the
/// worker and its grandchild.
fn stubborn_tree_script(pid_log: &Path) -> String {
    format!(
        r#"import {{ spawn }} from 'node:child_process'
import {{ writeFileSync }} from 'node:fs'
process.on('SIGTERM', () => {{}})
const child = spawn(
  process.execPath,
  ['-e', 'process.on("SIGTERM", () => {{}}); setInterval(() => {{}}, 1000)'],
  {{ stdio: 'ignore' }},
)
writeFileSync({log}, JSON.stringify({{ worker: process.pid, child: child.pid }}))
console.log('stubborn worker ready')
setInterval(() => {{}}, 1000)
"#,
        log = js_path(pid_log),
    )
}

struct FixtureSpec {
    prefs: SeatPrefs,
    script: Option<String>,
    enable_runners: bool,
    settings: RunnerSettings,
    node_available: bool,
    pi_cli_available: bool,
}

impl FixtureSpec {
    fn with_prefs(prefs: SeatPrefs, script: String) -> Self {
        Self {
            prefs,
            script: Some(script),
            enable_runners: true,
            settings: fast_settings(),
            node_available: true,
            pi_cli_available: true,
        }
    }
}

fn fast_settings() -> RunnerSettings {
    RunnerSettings {
        backoff: [
            Duration::from_millis(60),
            Duration::from_millis(120),
            Duration::from_millis(200),
        ],
        stable_after: Duration::from_secs(5),
        max_failures: 5,
        stop_grace: Duration::from_millis(400),
        force_kill_wait: Duration::from_millis(400),
        log_capacity: 100,
    }
}

struct RunnerFixture {
    _temp: TempDir,
    root: PathBuf,
    env: HarnessEnv,
    node: PathBuf,
    fake_pi: PathBuf,
    bridge_worker: PathBuf,
    http: TestHttpClient,
    hub_url: String,
    state: AppState,
    handle: JoinHandle<()>,
}

struct TestHttpClient {
    base: String,
    client: Client,
}

impl TestHttpClient {
    fn new(base: String) -> Self {
        Self {
            base,
            client: Client::builder()
                .no_proxy()
                .build()
                .expect("build test client"),
        }
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        origin: Option<&str>,
        token: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut request = self.client.request(method, format!("{}{path}", self.base));
        if let Some(origin) = origin {
            request = request.header("Origin", origin);
        }
        if let Some(token) = token {
            request = request.header("X-Agent-Hub-Desktop-Token", token);
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request
            .send()
            .await
            .unwrap_or_else(|error| panic!("HTTP request to {path} failed: {error}"));
        let status = response.status();
        let text = response.text().await.expect("read response body");
        let value = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }));
        (status, value)
    }
}

impl RunnerFixture {
    async fn start(spec: FixtureSpec) -> Self {
        let temp = tempfile::tempdir().expect("create fixture tempdir");
        let root = temp.path().to_path_buf();
        fs::create_dir_all(root.join("db")).expect("create db dir");
        fs::create_dir_all(root.join("bin")).expect("create bin dir");
        fs::create_dir_all(root.join("home")).expect("create home dir");
        fs::create_dir_all(root.join("local")).expect("create local dir");
        fs::create_dir_all(root.join("dsh")).expect("create dsh dir");
        fs::create_dir_all(root.join("cli")).expect("create cli dir");

        let node = find_node();
        let pi_name = if cfg!(windows) { "pi.cmd" } else { "pi" };
        let fake_pi = root.join("bin").join(pi_name);
        let codex_name = if cfg!(windows) { "codex.cmd" } else { "codex" };
        let claude_name = if cfg!(windows) { "claude.cmd" } else { "claude" };
        let fake_codex = root.join("bin").join(codex_name);
        let fake_claude = root.join("bin").join(claude_name);
        fs::write(&fake_pi, "@echo off\r\n").expect("write fake pi cli");
        fs::write(&fake_codex, "@echo off\r\n").expect("write fake codex cli");
        fs::write(&fake_claude, "@echo off\r\n").expect("write fake claude cli");

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fixture listener");
        let port = listener.local_addr().expect("listener addr").port();
        let hub_url = format!("http://127.0.0.1:{port}");

        let mut env = HarnessEnv::new(
            root.join("home"),
            root.join("local"),
            Some(root.join("dsh")),
            root.join("cli").join("agent-hub.exe"),
            &hub_url,
            root.join("db").join("harness-prefs.json"),
        );
        env.node_path = spec.node_available.then(|| node.clone());
        env.pi_cli_path = spec.pi_cli_available.then(|| fake_pi.clone());
        env.codex_cli_path = Some(fake_codex.clone());
        env.claude_cli_path = Some(fake_claude.clone());

        let bridge_worker = env
            .pi_agent_dir
            .join("extensions")
            .join("pi-hub-bridge")
            .join("worker.mjs");
        if let Some(script) = spec.script.as_ref() {
            write_script(&bridge_worker, script);
        }

        save_prefs(&env.prefs_path, &spec.prefs).expect("write initial seat prefs");

        let git: SharedGitEngine = Arc::new(LocalGitEngine::new(root.join("worktrees")));
        let options = ServerOptions {
            event_capacity: 128,
            keep_alive_interval: Duration::from_millis(60),
            hub_url: hub_url.clone(),
            desktop_write_token: Some(TOKEN.to_owned()),
            harness_env: Some(env.clone()),
            hub_config: None,
            antigravity_brain_dir: None,
        };
        let state = AppState::open(root.join("hub.sqlite3"), git, options).expect("open app state");
        if spec.enable_runners {
            assert!(
                state.start_runners_with(spec.settings),
                "runner supervisor must become enabled inside the test runtime"
            );
        }
        let router = server::router(state.clone());
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let http = TestHttpClient::new(hub_url.clone());
        Self {
            _temp: temp,
            root,
            env,
            node,
            fake_pi,
            bridge_worker,
            http,
            hub_url,
            state,
            handle,
        }
    }

    async fn get(&self, path: &str) -> (StatusCode, Value) {
        self.http
            .request(Method::GET, path, None, None, None)
            .await
    }

    async fn post_auth(&self, path: &str) -> (StatusCode, Value) {
        self.http
            .request(
                Method::POST,
                path,
                None,
                Some(&self.hub_url),
                Some(TOKEN),
            )
            .await
    }

    async fn post_auth_json(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.http
            .request(
                Method::POST,
                path,
                Some(&body),
                Some(&self.hub_url),
                Some(TOKEN),
            )
            .await
    }

    async fn put_seats(&self, body: Value) -> (StatusCode, Value) {
        self.http
            .request(
                Method::PUT,
                "/api/harness/seats",
                Some(&body),
                Some(&self.hub_url),
                Some(TOKEN),
            )
            .await
    }

    async fn status(&self) -> RunnersStatusPayload {
        let (status, value) = self.get("/api/runners/status").await;
        assert_eq!(status, StatusCode::OK, "GET /api/runners/status: {value}");
        serde_json::from_value(value).expect("parse runners status payload")
    }

    async fn runner(&self, id: HarnessId) -> RunnerInfo {
        self.status()
            .await
            .runners
            .into_iter()
            .find(|runner| runner.id == id)
            .expect("runner listed")
    }

    async fn logs(&self, id: HarnessId) -> RunnerLogsPayload {
        let path = format!("/api/runners/{}/logs", id.as_str());
        let (status, value) = self.get(&path).await;
        assert_eq!(status, StatusCode::OK, "GET {path}: {value}");
        serde_json::from_value(value).expect("parse runner logs payload")
    }

    async fn wait_running(&self, id: HarnessId) -> RunnerInfo {
        wait_until(
            || async {
                let runner = self.runner(id).await;
                (runner.status == RunnerState::Running && runner.pid.is_some()).then_some(runner)
            },
            "runner to be running",
        )
        .await
    }

    fn prefs_json(&self) -> Value {
        let text = fs::read_to_string(&self.env.prefs_path).expect("read harness-prefs.json");
        serde_json::from_str(&text).expect("parse harness-prefs.json")
    }

    async fn shutdown(self) {
        self.state.shutdown_runners().await;
        self.handle.abort();
    }
}

impl Drop for RunnerFixture {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn wait_until<T, F, Fut>(mut probe: F, message: &str) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(value) = probe().await {
            return value;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for {message}");
        }
        sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_until_true<F>(mut predicate: F, message: &str)
where
    F: FnMut() -> bool,
{
    wait_until(
        || {
            let value = predicate();
            async move { value.then_some(()) }
        },
        message,
    )
    .await;
}

/// Negative assertions ("nothing must be spawned") have no positive condition
/// to poll for, so watch for the *unexpected* spawn across a bounded window
/// instead of sleeping blindly: a buggy spawn fails immediately, while a
/// correctly silent supervisor is observed for the whole window even under
/// parallel test load.
async fn assert_no_spawn_for(path: &Path, window: Duration, message: &str) {
    let deadline = Instant::now() + window;
    loop {
        let lines = read_json_lines(path);
        assert!(
            lines.is_empty(),
            "{message}: unexpected spawn log line(s): {lines:?}"
        );
        if Instant::now() >= deadline {
            return;
        }
        sleep(Duration::from_millis(20)).await;
    }
}

fn read_json_lines(path: &Path) -> Vec<Value> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

fn waiting_script_lines(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .map(|text| {
            text.lines()
                .filter(|line| !line.trim().is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    let output = std::process::Command::new("tasklist")
        .args([
            "/FI",
            &format!("PID eq {pid}"),
            "/NH",
            "/FO",
            "CSV",
        ])
        .output();
    let Ok(output) = output else {
        return false;
    };
    let pid_text = pid.to_string();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| {
            line.split(',')
                .any(|cell| cell.trim().trim_matches('"') == pid_text.as_str())
        })
}

async fn wait_process_dead(pid: u32, message: &str) {
    wait_until_true(|| !process_alive(pid), message).await;
}

fn selected_pi_prefs(model: Option<&str>, thinking: Option<&str>, permission: Option<&str>) -> SeatPrefs {
    let mut prefs = SeatPrefs::with_tech_leads(
        HarnessId::Antigravity,
        vec![HarnessId::PiAgent],
        None,
        None,
    )
    .expect("build prefs");
    prefs.runner_configs.insert(
        HarnessId::PiAgent,
        RunnerConfig {
            model: model.map(str::to_owned),
            thinking_effort: thinking.map(str::to_owned),
            permission_mode: permission.map(str::to_owned),
            paused: false,
        },
    );
    prefs
}

fn unselected_prefs() -> SeatPrefs {
    SeatPrefs::default()
}

fn runner_info<'a>(payload: &'a RunnersStatusPayload, id: HarnessId) -> &'a RunnerInfo {
    payload
        .runners
        .iter()
        .find(|runner| runner.id == id)
        .expect("runner present")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_starts_pi_agent_with_managed_env_and_exposes_status_and_logs() {
    let scratch = tempfile::tempdir().expect("scratch dir");
    let info_path = scratch.path().join("info.jsonl");
    let prefs = selected_pi_prefs(Some("fake/model-x"), Some("high"), Some("workspace-write"));
    let spec = FixtureSpec::with_prefs(prefs, stay_script(&info_path));
    let fixture = RunnerFixture::start(spec).await;

    let status = fixture.status().await;
    assert!(status.enabled);
    assert_eq!(status.hub_url, fixture.hub_url);
    assert_eq!(status.runners.len(), 3);
    let ids: Vec<HarnessId> = status.runners.iter().map(|runner| runner.id).collect();
    assert_eq!(
        ids,
        vec![HarnessId::PiAgent, HarnessId::CodexCli, HarnessId::ClaudeCode]
    );
    // Codex and Claude are not in tech_leads here, so they stay stopped;
    // their missing_bridge state is covered when they are selected.
    assert_eq!(
        runner_info(&status, HarnessId::CodexCli).status,
        RunnerState::Stopped
    );
    assert_eq!(
        runner_info(&status, HarnessId::ClaudeCode).status,
        RunnerState::Stopped
    );
    assert!(runner_info(&status, HarnessId::CodexCli).pid.is_none());

    let running = fixture.wait_running(HarnessId::PiAgent).await;
    let pid = running.pid.expect("running worker pid");
    assert_eq!(running.restart_count, 0);
    assert_eq!(running.last_error, None);
    let config = &running.effective_config;
    assert_eq!(config.hub_url, fixture.hub_url);
    assert_eq!(config.model.as_deref(), Some("fake/model-x"));
    assert_eq!(config.thinking_effort.as_deref(), Some("high"));
    assert_eq!(config.permission_mode.as_deref(), Some("workspace-write"));
    assert!(!config.paused);
    assert!(config.selected);
    assert_eq!(config.node_path.as_deref(), Some(fixture.node.as_path()));
    assert_eq!(config.cli_path.as_deref(), Some(fixture.fake_pi.as_path()));
    assert_eq!(
        config.bridge_worker.as_deref(),
        Some(fixture.bridge_worker.as_path())
    );
    let exported_path = config.path.as_deref().expect("effective PATH exported");
    assert!(
        exported_path.contains(fixture.root.join("bin").to_string_lossy().as_ref()),
        "effective PATH must include the detected CLI directory: {exported_path}"
    );

    wait_until_true(|| !read_json_lines(&info_path).is_empty(), "fake worker info log").await;
    let info = &read_json_lines(&info_path)[0];
    assert_eq!(info["pid"].as_u64(), Some(u64::from(pid)));
    let argv: Vec<String> = info["argv"]
        .as_array()
        .expect("argv array")
        .iter()
        .map(|value| value.as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(
        argv,
        vec![
            "--base-url".to_owned(),
            fixture.hub_url.clone()
        ]
    );
    assert_eq!(
        info["cwd"].as_str(),
        fixture.env.home_dir.to_str()
    );
    assert_eq!(info["env"]["base"].as_str(), Some(fixture.hub_url.as_str()));
    assert_eq!(info["env"]["managed"].as_str(), Some("1"));
    assert_eq!(info["env"]["runner"].as_str(), Some("pi_agent"));
    assert_eq!(info["env"]["model"].as_str(), Some("fake/model-x"));
    assert_eq!(info["env"]["thinking"].as_str(), Some("high"));
    assert_eq!(info["env"]["permission"].as_str(), Some("workspace-write"));
    assert_eq!(
        info["env"]["piCmd"].as_str(),
        fixture.fake_pi.to_str()
    );
    assert_eq!(info["env"]["workPackage"], Value::Null);
    let child_path = info["env"]["path"].as_str().expect("child PATH");
    assert!(
        child_path.contains(fixture.root.join("bin").to_string_lossy().as_ref()),
        "worker PATH must include detected tool dirs: {child_path}"
    );

    wait_until(
        || async {
            let status = fixture.status().await;
            let captured = status.runners.iter().any(|runner| {
                runner.id == HarnessId::PiAgent && runner.recent_logs_count >= 2
            });
            captured.then_some(())
        },
        "worker stdout/stderr captured",
    )
    .await;
    let logs = fixture.logs(HarnessId::PiAgent).await;
    assert_eq!(logs.id, HarnessId::PiAgent);
    assert_eq!(logs.status, RunnerState::Running);
    assert_eq!(logs.capacity, 100);
    assert_eq!(logs.count, logs.logs.len());
    assert!(
        logs.logs
            .iter()
            .any(|entry| entry.stream == "stdout" && entry.line.contains("fake worker ready")),
        "stdout line captured: {:?}",
        logs.logs
    );
    assert!(
        logs.logs
            .iter()
            .any(|entry| entry.stream == "stderr" && entry.line.contains("fake worker stderr line")),
        "stderr line captured: {:?}",
        logs.logs
    );

    let (status_code, value) = fixture.get("/api/runners/dsh_desktop/logs").await;
    assert_eq!(status_code, StatusCode::NOT_FOUND, "{value}");
    let (status_code, value) = fixture.get("/api/runners/unknown/logs").await;
    assert_eq!(status_code, StatusCode::NOT_FOUND, "{value}");

    fixture.shutdown().await;
    assert!(!process_alive(pid), "worker must be gone after shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seat_preference_changes_and_parameter_edits_start_stop_and_restart_the_runner() {
    let scratch = tempfile::tempdir().expect("scratch dir");
    let info_path = scratch.path().join("info.jsonl");
    let spec = FixtureSpec::with_prefs(unselected_prefs(), stay_script(&info_path));
    let fixture = RunnerFixture::start(spec).await;

    let initial = fixture.status().await;
    assert_eq!(
        runner_info(&initial, HarnessId::PiAgent).status,
        RunnerState::Stopped
    );
    assert!(runner_info(&initial, HarnessId::PiAgent).pid.is_none());
    assert_no_spawn_for(
        &info_path,
        Duration::from_millis(300),
        "unselected pi_agent",
    )
    .await;

    // PUT /api/harness/seats adds pi_agent to the delivery pool and sets the
    // runtime parameters; reconcile happens before the response returns.
    let (code, value) = fixture
        .put_seats(json!({
            "architect": "antigravity",
            "tech_leads": ["dsh_desktop", "pi_agent"],
            "runner_configs": {
                "pi_agent": {
                    "model": "m1",
                    "thinking_effort": "medium",
                    "permission_mode": "acceptEdits"
                }
            }
        }))
        .await;
    assert_eq!(code, StatusCode::OK, "{value}");
    let running1 = fixture.wait_running(HarnessId::PiAgent).await;
    let pid1 = running1.pid.expect("pid1");
    assert_eq!(running1.restart_count, 0);
    assert_eq!(running1.effective_config.model.as_deref(), Some("m1"));
    assert_eq!(
        running1.effective_config.thinking_effort.as_deref(),
        Some("medium")
    );
    assert_eq!(
        running1.effective_config.permission_mode.as_deref(),
        Some("acceptEdits")
    );
    wait_until_true(|| read_json_lines(&info_path).len() == 1, "first spawn info").await;
    let first = read_json_lines(&info_path)[0].clone();
    assert_eq!(first["pid"].as_u64(), Some(u64::from(pid1)));
    assert_eq!(first["env"]["model"].as_str(), Some("m1"));
    assert_eq!(first["env"]["thinking"].as_str(), Some("medium"));
    assert_eq!(first["env"]["permission"].as_str(), Some("acceptEdits"));

    // Editing the runtime parameters smoothly restarts the worker with the
    // new environment.
    let (code, value) = fixture
        .put_seats(json!({
            "architect": "antigravity",
            "tech_leads": ["dsh_desktop", "pi_agent"],
            "runner_configs": {
                "pi_agent": {
                    "model": "m2",
                    "thinking_effort": "high",
                    "permission_mode": "workspace-write"
                }
            }
        }))
        .await;
    assert_eq!(code, StatusCode::OK, "{value}");
    let running2 = wait_until(
        || async {
            let runner = fixture.runner(HarnessId::PiAgent).await;
            if runner.status == RunnerState::Running
                && runner.pid.is_some()
                && runner.pid != Some(pid1)
            {
                Some(runner)
            } else {
                None
            }
        },
        "runner restart with new parameters",
    )
    .await;
    let pid2 = running2.pid.expect("pid2");
    assert_ne!(pid1, pid2);
    assert_eq!(running2.restart_count, 1);
    assert_eq!(running2.effective_config.model.as_deref(), Some("m2"));
    wait_until_true(
        || waiting_script_lines(&info_path).len() == 2,
        "second spawn info",
    )
    .await;
    let second = read_json_lines(&info_path)[1].clone();
    assert_eq!(second["pid"].as_u64(), Some(u64::from(pid2)));
    assert_eq!(second["env"]["model"].as_str(), Some("m2"));
    assert_eq!(second["env"]["thinking"].as_str(), Some("high"));
    assert_eq!(second["env"]["permission"].as_str(), Some("workspace-write"));
    wait_process_dead(pid1, "pid1 recycled after parameter restart").await;

    // Removing pi_agent from tech_leads gracefully stops the worker.
    let (code, value) = fixture
        .put_seats(json!({
            "architect": "antigravity",
            "tech_leads": ["dsh_desktop"]
        }))
        .await;
    assert_eq!(code, StatusCode::OK, "{value}");
    let stopped = fixture.runner(HarnessId::PiAgent).await;
    assert_eq!(stopped.status, RunnerState::Stopped);
    assert!(stopped.pid.is_none());
    wait_process_dead(pid2, "pid2 stopped after removal from tech_leads").await;

    // Re-adding it starts a fresh worker.
    let (code, value) = fixture
        .put_seats(json!({
            "architect": "antigravity",
            "tech_leads": ["pi_agent"],
            "runner_configs": {
                "pi_agent": {
                    "model": "m2",
                    "thinking_effort": "high",
                    "permission_mode": "workspace-write"
                }
            }
        }))
        .await;
    assert_eq!(code, StatusCode::OK, "{value}");
    let running3 = fixture.wait_running(HarnessId::PiAgent).await;
    let pid3 = running3.pid.expect("pid3");
    assert_eq!(running3.restart_count, 2);
    wait_until_true(|| read_json_lines(&info_path).len() == 3, "third spawn info").await;

    // Manual pause persists `paused: true` and stops the worker.
    let (code, value) = fixture.post_auth("/api/runners/pi_agent/toggle").await;
    assert_eq!(code, StatusCode::OK, "{value}");
    let paused: RunnersStatusPayload =
        serde_json::from_value(value).expect("toggle returns runner status payload");
    assert_eq!(
        runner_info(&paused, HarnessId::PiAgent).status,
        RunnerState::Paused
    );
    assert!(runner_info(&paused, HarnessId::PiAgent).pid.is_none());
    assert_eq!(
        fixture.prefs_json()["runner_configs"]["pi_agent"]["paused"],
        json!(true)
    );
    wait_process_dead(pid3, "pid3 stopped on manual pause").await;

    // Restarting a paused runner must not bypass the pause.
    let (code, value) = fixture.post_auth("/api/runners/pi_agent/restart").await;
    assert_eq!(code, StatusCode::OK, "{value}");
    let still_paused: RunnersStatusPayload =
        serde_json::from_value(value).expect("restart returns runner status payload");
    assert_eq!(
        runner_info(&still_paused, HarnessId::PiAgent).status,
        RunnerState::Paused
    );
    assert_eq!(read_json_lines(&info_path).len(), 3);

    // Resuming starts the worker again and clears the persisted pause flag.
    let (code, value) = fixture.post_auth("/api/runners/pi_agent/toggle").await;
    assert_eq!(code, StatusCode::OK, "{value}");
    let resumed: RunnersStatusPayload =
        serde_json::from_value(value).expect("toggle returns runner status payload");
    let resumed_pi = runner_info(&resumed, HarnessId::PiAgent);
    assert_eq!(resumed_pi.status, RunnerState::Running);
    let pid4 = resumed_pi.pid.expect("pid4");
    assert_eq!(
        fixture.prefs_json()["runner_configs"]["pi_agent"]["paused"],
        json!(false)
    );
    assert_eq!(resumed_pi.restart_count, 3);
    wait_until_true(|| read_json_lines(&info_path).len() == 4, "fourth spawn info").await;

    // Manual restart replaces the process.
    let (code, value) = fixture.post_auth("/api/runners/pi_agent/restart").await;
    assert_eq!(code, StatusCode::OK, "{value}");
    let restarted: RunnersStatusPayload =
        serde_json::from_value(value).expect("restart returns runner status payload");
    let restarted_pi = runner_info(&restarted, HarnessId::PiAgent);
    assert_eq!(restarted_pi.status, RunnerState::Running);
    let pid5 = restarted_pi.pid.expect("pid5");
    assert_ne!(pid4, pid5);
    assert_eq!(restarted_pi.restart_count, 4);
    wait_until_true(|| read_json_lines(&info_path).len() == 5, "fifth spawn info").await;
    wait_process_dead(pid4, "pid4 replaced by manual restart").await;

    // Write gate: missing token or mismatched Origin is rejected without
    // touching the running worker.
    let (code, value) = fixture
        .http
        .request(Method::POST, "/api/runners/pi_agent/restart", None, Some(&fixture.hub_url), None)
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{value}");
    let (code, value) = fixture
        .http
        .request(
            Method::POST,
            "/api/runners/pi_agent/toggle",
            None,
            Some("http://evil.example"),
            Some(TOKEN),
        )
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{value}");
    assert_eq!(fixture.runner(HarnessId::PiAgent).await.pid, Some(pid5));

    // Unknown runner ids are 404, never a silent success.
    let (code, value) = fixture.post_auth("/api/runners/unknown/restart").await;
    assert_eq!(code, StatusCode::NOT_FOUND, "{value}");
    let (code, value) = fixture.post_auth("/api/runners/dsh_desktop/toggle").await;
    assert_eq!(code, StatusCode::NOT_FOUND, "{value}");

    fixture.shutdown().await;
    wait_process_dead(pid5, "pid5 stopped on shutdown").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_loop_backs_off_then_trips_the_breaker_after_five_failures() {
    let scratch = tempfile::tempdir().expect("scratch dir");
    let marker = scratch.path().join("crash-count.log");
    let spec = FixtureSpec::with_prefs(unselected_prefs(), crash_script(&marker));
    let fixture = RunnerFixture::start(spec).await;

    let (code, value) = fixture
        .put_seats(json!({
            "architect": "antigravity",
            "tech_leads": ["pi_agent"]
        }))
        .await;
    assert_eq!(code, StatusCode::OK, "{value}");

    let crashed = wait_until(
        || async {
            let runner = fixture.runner(HarnessId::PiAgent).await;
            (runner.status == RunnerState::Crashed).then_some(runner)
        },
        "breaker to trip after five crashes",
    )
    .await;
    assert!(crashed.pid.is_none());
    assert_eq!(crashed.restart_count, 4, "four backoff restarts then breaker");
    let last_error = crashed.last_error.as_deref().expect("last_error set");
    assert!(
        last_error.contains("circuit breaker tripped after 5 consecutive failures"),
        "last_error must explain the breaker: {last_error}"
    );
    assert!(
        last_error.contains("exit code 3"),
        "last_error must retain the exit reason: {last_error}"
    );
    assert_eq!(waiting_script_lines(&marker).len(), 5);
    assert_eq!(crashed.recent_logs_count, 5);

    let logs = fixture.logs(HarnessId::PiAgent).await;
    assert_eq!(logs.status, RunnerState::Crashed);
    assert_eq!(logs.count, 5);
    assert!(
        logs.logs
            .iter()
            .all(|entry| entry.stream == "stderr" && entry.line == "fake crash boom"),
        "crash stderr lines kept in ring buffer: {:?}",
        logs.logs
    );

    // The breaker must stay latched: no sixth automatic attempt appears.
    sleep(Duration::from_millis(600)).await;
    assert_eq!(waiting_script_lines(&marker).len(), 5);
    assert_eq!(
        fixture.runner(HarnessId::PiAgent).await.status,
        RunnerState::Crashed
    );

    // Manual restart clears the breaker and tries again.
    let (code, value) = fixture.post_auth("/api/runners/pi_agent/restart").await;
    assert_eq!(code, StatusCode::OK, "{value}");
    wait_until_true(
        || waiting_script_lines(&marker).len() >= 6,
        "manual restart to clear the breaker and spawn again",
    )
    .await;
    let restarted: RunnersStatusPayload =
        serde_json::from_value(value).expect("restart returns runner status payload");
    assert_ne!(
        runner_info(&restarted, HarnessId::PiAgent).status,
        RunnerState::Crashed,
        "manual restart resets the breaker before the next crash is counted"
    );

    fixture.shutdown().await;
    // Let any backoff timer expire before the runtime tears down; the
    // supervisor shutdown invalidates timers so no extra spawn may follow.
    let spawned_before_shutdown = waiting_script_lines(&marker).len();
    sleep(Duration::from_millis(350)).await;
    assert_eq!(
        waiting_script_lines(&marker).len(),
        spawned_before_shutdown,
        "no worker may spawn after supervisor shutdown"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn logs_endpoint_returns_the_most_recent_100_lines_of_the_ring_buffer() {
    let spec = FixtureSpec::with_prefs(unselected_prefs(), ring_log_script());
    let fixture = RunnerFixture::start(spec).await;
    let (code, value) = fixture
        .put_seats(json!({
            "architect": "antigravity",
            "tech_leads": ["pi_agent"]
        }))
        .await;
    assert_eq!(code, StatusCode::OK, "{value}");

    let logs = wait_until(
        || async {
            let logs = fixture.logs(HarnessId::PiAgent).await;
            let last_is_final = logs
                .logs
                .last()
                .is_some_and(|entry| entry.line == "stdout-119");
            (logs.count == 100 && last_is_final).then_some(logs)
        },
        "ring buffer to fill to 100 lines",
    )
    .await;
    let running = fixture.runner(HarnessId::PiAgent).await;
    assert_eq!(running.recent_logs_count, 100);
    assert_eq!(running.status, RunnerState::Running);
    assert_eq!(logs.count, 100);
    assert_eq!(logs.logs.len(), 100);
    assert_eq!(
        logs.logs.first().expect("first log").line,
        "stdout-20",
        "the oldest 20 lines were evicted"
    );
    assert_eq!(logs.logs[59].line, "stdout-79");
    assert_eq!(logs.logs[60].line, "stdout-80");
    assert_eq!(logs.logs.last().expect("last log").line, "stdout-119");
    assert!(logs.logs.iter().all(|entry| entry.stream == "stdout"));

    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_waits_for_graceful_workers_and_reaps_the_whole_tree() {
    // Graceful worker: exits on stdin EOF (Windows) or group SIGTERM (Unix).
    let scratch = tempfile::tempdir().expect("scratch dir");
    let info_path = scratch.path().join("info.jsonl");
    let spec = FixtureSpec::with_prefs(selected_pi_prefs(None, None, None), stay_script(&info_path));
    let fixture = RunnerFixture::start(spec).await;
    let running = fixture.wait_running(HarnessId::PiAgent).await;
    let graceful_pid = running.pid.expect("graceful pid");
    wait_until_true(|| !read_json_lines(&info_path).is_empty(), "worker info log").await;
    let started = Instant::now();
    let state = fixture.state.clone();
    state.shutdown_runners().await;
    let elapsed = started.elapsed();
    assert!(
        !process_alive(graceful_pid),
        "shutdown_runners must not return before the worker is gone"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "cooperative worker should stop quickly, took {elapsed:?}"
    );
    fixture.handle.abort();
    drop(fixture);

    // Stubborn worker tree: ignores SIGTERM and stdin EOF, so the supervisor
    // must escalate to SIGKILL / Job Object termination and still clean both
    // the worker and its grandchild before shutdown returns.
    let scratch2 = tempfile::tempdir().expect("scratch dir 2");
    let pid_path = scratch2.path().join("pids.json");
    let settings = RunnerSettings {
        stop_grace: Duration::from_millis(250),
        force_kill_wait: Duration::from_millis(500),
        ..fast_settings()
    };
    let spec = FixtureSpec {
        prefs: selected_pi_prefs(None, None, None),
        script: Some(stubborn_tree_script(&pid_path)),
        enable_runners: true,
        settings,
        node_available: true,
        pi_cli_available: true,
    };
    let fixture = RunnerFixture::start(spec).await;
    let running = fixture.wait_running(HarnessId::PiAgent).await;
    wait_until_true(
        || fs::read_to_string(&pid_path).is_ok_and(|t| !t.trim().is_empty()),
        "stubborn worker pid file",
    )
    .await;
    let pids: Value =
        serde_json::from_str(&fs::read_to_string(&pid_path).expect("read pids")).expect("parse pids");
    let worker_pid = pids["worker"].as_u64().expect("worker pid") as u32;
    let child_pid = pids["child"].as_u64().expect("child pid") as u32;
    assert_eq!(running.pid, Some(worker_pid));
    assert!(process_alive(worker_pid), "stubborn worker alive before shutdown");
    assert!(process_alive(child_pid), "grandchild alive before shutdown");

    let started = Instant::now();
    fixture.state.shutdown_runners().await;
    let elapsed = started.elapsed();
    assert!(
        !process_alive(worker_pid),
        "stubborn worker must be force-killed before shutdown returns"
    );
    assert!(
        !process_alive(child_pid),
        "grandchild must be reclaimed with the whole process tree"
    );
    assert!(
        elapsed >= Duration::from_millis(250),
        "supervisor should wait the grace period before escalating, took {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "escalation should be bounded, took {elapsed:?}"
    );
    fixture.handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_bridge_for_unreleased_codex_and_claude_is_reported_clearly() {
    let mut prefs = SeatPrefs::with_tech_leads(
        HarnessId::Antigravity,
        vec![
            HarnessId::PiAgent,
            HarnessId::CodexCli,
            HarnessId::ClaudeCode,
        ],
        None,
        None,
    )
    .expect("build prefs");
    prefs.runner_configs.insert(
        HarnessId::CodexCli,
        RunnerConfig {
            paused: false,
            ..RunnerConfig::default()
        },
    );
    let scratch = tempfile::tempdir().expect("scratch dir");
    let info_path = scratch.path().join("info.jsonl");
    // Write only the Pi bridge worker: codex/claude bridges are not released.
    let spec = FixtureSpec {
        prefs,
        script: Some(stay_script(&info_path)),
        enable_runners: true,
        settings: fast_settings(),
        node_available: true,
        pi_cli_available: true,
    };
    let fixture = RunnerFixture::start(spec).await;
    let status = fixture.status().await;
    for id in [HarnessId::CodexCli, HarnessId::ClaudeCode] {
        let runner = runner_info(&status, id);
        assert_eq!(
            runner.status,
            RunnerState::MissingBridge,
            "{id:?} must report missing_bridge until its bridge ships"
        );
        assert!(runner.pid.is_none());
        let error = runner.last_error.as_deref().expect("missing bridge reason");
        assert!(
            error.contains("bridge worker has not been released"),
            "{id:?}: {error}"
        );
        let expected = runner
            .effective_config
            .bridge_worker
            .as_ref()
            .expect("expected bridge path");
        assert!(
            expected.ends_with("worker.mjs"),
            "expected bridge worker path: {}",
            expected.display()
        );
        assert!(runner.effective_config.selected);
    }
    assert_eq!(
        runner_info(&status, HarnessId::PiAgent).status,
        RunnerState::Running
    );
    wait_until_true(
        || read_json_lines(&info_path).len() >= 1,
        "pi_agent spawn info log",
    )
    .await;
    // Keep watching for a bounded settle window: an unreleased codex_cli /
    // claude_code worker must never append a second spawn line.
    let observe_until = Instant::now() + Duration::from_millis(300);
    loop {
        let lines = read_json_lines(&info_path);
        assert_eq!(lines.len(), 1, "only pi_agent spawned: {lines:?}");
        assert!(
            lines.iter().all(|line| {
                line["env"]["runner"].as_str() != Some("codex_cli")
                    && line["env"]["runner"].as_str() != Some("claude_code")
            }),
            "codex_cli/claude_code must not spawn without their bridge: {lines:?}"
        );
        if Instant::now() >= observe_until {
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    fixture.shutdown().await;
    let lines = read_json_lines(&info_path);
    assert_eq!(
        lines.len(),
        1,
        "shutdown must not spawn codex/claude: {lines:?}"
    );
    assert!(lines.iter().all(|line| {
        line["env"]["runner"].as_str() != Some("codex_cli")
            && line["env"]["runner"].as_str() != Some("claude_code")
    }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn harness_apply_autostarts_the_released_pi_bridge_and_uninstall_stops_it() {
    let spec = FixtureSpec {
        prefs: selected_pi_prefs(None, None, None),
        // No bridge on disk yet: only the harness apply releases it.
        script: None,
        enable_runners: true,
        settings: fast_settings(),
        node_available: true,
        pi_cli_available: true,
    };
    let fixture = RunnerFixture::start(spec).await;
    let before = fixture.runner(HarnessId::PiAgent).await;
    assert_eq!(before.status, RunnerState::MissingBridge);
    assert!(before.pid.is_none());
    assert!(!fixture.bridge_worker.exists());

    let (code, value) = fixture
        .post_auth_json(
            "/api/harness/apply",
            json!({"harness": "pi_agent", "seat": "tech_lead"}),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{value}");
    assert!(
        fixture.bridge_worker.is_file(),
        "harness apply must release the embedded pi-hub-bridge worker"
    );
    let running = fixture.wait_running(HarnessId::PiAgent).await;
    let pid = running.pid.expect("released worker pid");
    assert!(
        fixture
            .http
            .base
            .starts_with(&running.effective_config.hub_url)
    );
    wait_until(
        || async {
            let logs = fixture.logs(HarnessId::PiAgent).await;
            let started = logs
                .logs
                .iter()
                .any(|entry| entry.line.contains("pi-hub-bridge: worker started"));
            started.then_some(())
        },
        "released pi-hub-bridge worker startup log",
    )
    .await;

    let (code, value) = fixture
        .post_auth_json(
            "/api/harness/uninstall",
            json!({"harness": "pi_agent", "seat": "tech_lead"}),
        )
        .await;
    assert_eq!(code, StatusCode::OK, "{value}");
    assert!(
        !fixture.bridge_worker.exists(),
        "harness uninstall must remove the released bridge worker"
    );
    let after = fixture.runner(HarnessId::PiAgent).await;
    assert_eq!(after.status, RunnerState::MissingBridge);
    assert!(after.pid.is_none());
    wait_process_dead(pid, "worker stopped after bridge uninstall").await;
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_prereqs_report_missing_node_or_cli_without_spawning() {
    // Pi bridge is released, node exists, but the Pi CLI was not detected.
    let scratch = tempfile::tempdir().expect("scratch dir");
    let info_path = scratch.path().join("info.jsonl");
    let spec = FixtureSpec {
        prefs: selected_pi_prefs(None, None, None),
        script: Some(stay_script(&info_path)),
        enable_runners: true,
        settings: fast_settings(),
        node_available: true,
        pi_cli_available: false,
    };
    let fixture = RunnerFixture::start(spec).await;
    let runner = fixture.runner(HarnessId::PiAgent).await;
    assert_eq!(runner.status, RunnerState::MissingPrereq);
    assert!(runner.pid.is_none());
    let error = runner.last_error.as_deref().expect("missing prereq reason");
    assert!(error.contains("pi CLI executable was not found"), "{error}");
    assert_no_spawn_for(
        &info_path,
        Duration::from_millis(300),
        "worker missing pi CLI",
    )
    .await;
    fixture.shutdown().await;

    // Node missing while the Pi CLI and bridge exist.
    let scratch2 = tempfile::tempdir().expect("scratch dir 2");
    let info_path2 = scratch2.path().join("info.jsonl");
    let spec = FixtureSpec {
        prefs: selected_pi_prefs(None, None, None),
        script: Some(stay_script(&info_path2)),
        enable_runners: true,
        settings: fast_settings(),
        node_available: false,
        pi_cli_available: true,
    };
    let fixture = RunnerFixture::start(spec).await;
    let runner = fixture.runner(HarnessId::PiAgent).await;
    assert_eq!(runner.status, RunnerState::MissingPrereq);
    assert!(runner.pid.is_none());
    let error = runner.last_error.as_deref().expect("missing prereq reason");
    assert!(error.contains("node executable was not found"), "{error}");
    assert_no_spawn_for(
        &info_path2,
        Duration::from_millis(300),
        "worker missing node",
    )
    .await;
    fixture.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disabled_supervisor_reports_status_but_never_spawns_or_accepts_writes() {
    let scratch = tempfile::tempdir().expect("scratch dir");
    let info_path = scratch.path().join("info.jsonl");
    let spec = FixtureSpec {
        prefs: selected_pi_prefs(Some("should-not-run"), Some("high"), None),
        script: Some(stay_script(&info_path)),
        enable_runners: false,
        settings: fast_settings(),
        node_available: true,
        pi_cli_available: true,
    };
    let fixture = RunnerFixture::start(spec).await;
    assert_no_spawn_for(
        &info_path,
        Duration::from_millis(300),
        "disabled supervisor",
    )
    .await;

    let status = fixture.status().await;
    assert!(!status.enabled, "supervisor disabled until explicitly started");
    assert_eq!(status.runners.len(), 3);
    assert!(status.runners.iter().all(|runner| {
        runner.status == RunnerState::Stopped
            && runner.pid.is_none()
            && runner.restart_count == 0
            && runner.recent_logs_count == 0
    }));

    let (code, value) = fixture.post_auth("/api/runners/pi_agent/restart").await;
    assert_eq!(code, StatusCode::CONFLICT, "{value}");
    assert_eq!(value["error"]["code"], json!("runners_disabled"));
    assert_eq!(value["error"]["message"], json!(DISABLED_MESSAGE));
    let (code, value) = fixture.post_auth("/api/runners/pi_agent/toggle").await;
    assert_eq!(code, StatusCode::CONFLICT, "{value}");
    assert_eq!(value["error"]["code"], json!("runners_disabled"));

    // The write gate still wins over the disabled check for unauthenticated
    // callers.
    let (code, _) = fixture
        .http
        .request(Method::POST, "/api/runners/pi_agent/restart", None, None, None)
        .await;
    assert_eq!(code, StatusCode::FORBIDDEN);

    let (code, value) = fixture.get("/api/runners/pi_agent/logs").await;
    assert_eq!(code, StatusCode::OK, "{value}");
    let logs: RunnerLogsPayload = serde_json::from_value(value).expect("disabled logs payload");
    assert_eq!(logs.count, 0);
    assert!(logs.logs.is_empty());
    assert_eq!(logs.status, RunnerState::Stopped);
    assert_no_spawn_for(
        &info_path,
        Duration::from_millis(300),
        "disabled supervisor must never launch an external worker",
    )
    .await;
    fixture.shutdown().await;
}
