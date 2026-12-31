#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use agent_hub::server::{ServerOptions, SharedGitEngine};
use agent_hub::{LocalGitEngine, server};
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use tokio::time::timeout;

pub struct GitRepo {
    _temp: TempDir,
    pub root: PathBuf,
    pub repo: PathBuf,
}

impl GitRepo {
    pub fn new() -> Self {
        let temp = tempfile::tempdir().expect("create git repo temp dir");
        let root = temp.path().to_path_buf();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).expect("create fixture repo");
        let fixture = Self {
            _temp: temp,
            root,
            repo,
        };
        std::fs::write(fixture.repo.join("README.md"), "# fixture repo\n").expect("write README");
        std::fs::write(fixture.repo.join(".gitignore"), "build/\n").expect("write gitignore");
        fixture.git(&fixture.repo, &["init", "-b", "main"]);
        fixture.git(
            &fixture.repo,
            &["config", "user.name", "Agent Hub WP-03 Test"],
        );
        fixture.git(
            &fixture.repo,
            &["config", "user.email", "agent-hub-wp03@example.invalid"],
        );
        fixture.git(&fixture.repo, &["config", "commit.gpgsign", "false"]);
        fixture.git(&fixture.repo, &["config", "core.autocrlf", "false"]);
        fixture.git(&fixture.repo, &["add", "-A"]);
        fixture.git(&fixture.repo, &["commit", "-m", "initial fixture"]);
        fixture
    }

    pub fn git_raw(&self, cwd: &Path, args: &[&str]) -> std::process::Output {
        std::process::Command::new("git")
            .current_dir(cwd)
            .arg("-c")
            .arg("core.quotepath=false")
            .arg("--no-pager")
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .unwrap_or_else(|error| {
                panic!("failed to start git {args:?} in {}: {error}", cwd.display())
            })
    }

    pub fn git(&self, cwd: &Path, args: &[&str]) -> String {
        let output = self.git_raw(cwd, args);
        assert!(
            output.status.success(),
            "git {args:?} failed in {}\nstdout: {}\nstderr: {}",
            cwd.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    pub fn write_file(&self, cwd: &Path, relative: &str, content: &str) {
        let path = cwd.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create fixture file parent");
        }
        std::fs::write(path, content).expect("write fixture file");
    }

    pub fn commit_all(&self, cwd: &Path, message: &str) -> String {
        self.git(cwd, &["add", "-A"]);
        self.git(cwd, &["commit", "-m", message]);
        self.git(cwd, &["rev-parse", "HEAD"]).trim().to_owned()
    }
}

#[derive(Clone)]
pub struct TestHttp {
    pub base: String,
    pub client: Client,
}

impl TestHttp {
    pub fn new(base: String) -> Self {
        let client = Client::builder()
            .no_proxy()
            .build()
            .expect("build test HTTP client");
        Self { base, client }
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    pub async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = self.client.request(method, self.url(path));
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .unwrap_or_else(|error| panic!("HTTP request to {path} failed: {error}"));
        let status = response.status();
        let text = response.text().await.expect("read test response body");
        let value = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }));
        (status, value)
    }

    pub async fn get(&self, path: &str) -> (StatusCode, Value) {
        self.request(Method::GET, path, None).await
    }

    pub async fn post(&self, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.request(Method::POST, path, body).await
    }

    pub async fn patch(&self, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.request(Method::PATCH, path, body).await
    }
}

pub struct TestServer {
    pub http: TestHttp,
    brain_dir: PathBuf,
    _temp: TempDir,
    handle: JoinHandle<()>,
}

impl TestServer {
    pub async fn start() -> Self {
        let temp = tempfile::tempdir().expect("create server temp dir");
        let worktree_root = temp.path().join("worktrees");
        std::fs::create_dir_all(&worktree_root).expect("create server worktree root");
        let git: SharedGitEngine = Arc::new(LocalGitEngine::new(worktree_root));
        Self::spawn(temp, git).await
    }

    pub async fn start_with_git(git: SharedGitEngine) -> Self {
        let temp = tempfile::tempdir().expect("create server temp dir");
        Self::spawn(temp, git).await
    }

    pub fn brain_dir(&self) -> &Path {
        &self.brain_dir
    }

    async fn spawn(temp: TempDir, git: SharedGitEngine) -> Self {
        let brain_dir = temp.path().join("antigravity-brain");
        let options = ServerOptions {
            event_capacity: 128,
            keep_alive_interval: Duration::from_millis(60),
            antigravity_brain_dir: Some(brain_dir.clone()),
            ..ServerOptions::default()
        };
        let router =
            server::app(temp.path().join("hub.sqlite3"), git, options).expect("build test router");
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let address = listener.local_addr().expect("read test listener address");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let http = TestHttp::new(format!("http://127.0.0.1:{}", address.port()));
        Self {
            http,
            brain_dir,
            _temp: temp,
            handle,
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

pub struct ChildServer {
    pub http: TestHttp,
    _temp: TempDir,
    child: Child,
}

impl ChildServer {
    pub async fn start() -> Self {
        let temp = tempfile::tempdir().expect("create child server temp dir");
        let db = temp.path().join("hub.sqlite3");
        let worktree_root = temp.path().join("worktrees");
        let mut command = Command::new(env!("CARGO_BIN_EXE_agent-hub"));
        command
            .arg("serve")
            .arg("--host")
            .arg("127.0.0.1")
            .arg("--port")
            .arg("0")
            .arg("--db")
            .arg(&db)
            .arg("--worktree-root")
            .arg(&worktree_root)
            .env(
                "AGENT_HUB_ANTIGRAVITY_BRAIN_DIR",
                temp.path().join("antigravity-brain"),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        let mut child = command.spawn().expect("spawn agent-hub serve");
        let stdout = child.stdout.take().expect("piped server stdout");
        let mut lines = BufReader::new(stdout).lines();
        let line = timeout(Duration::from_secs(20), lines.next_line())
            .await
            .expect("agent-hub serve startup timed out")
            .expect("read agent-hub serve startup line")
            .expect("agent-hub serve closed stdout before listening");
        let startup: Value =
            serde_json::from_str(&line).expect("agent-hub serve startup line must be JSON");
        let base = startup["listening"]
            .as_str()
            .expect("startup line must include listening URL")
            .to_owned();
        drop(lines);
        Self {
            http: TestHttp::new(base),
            _temp: temp,
            child,
        }
    }

    pub async fn stop(mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

impl Drop for ChildServer {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

pub struct SseReader {
    response: reqwest::Response,
    buffer: Vec<u8>,
}

impl SseReader {
    pub fn new(response: reqwest::Response) -> Self {
        Self {
            response,
            buffer: Vec::new(),
        }
    }

    pub async fn next_event(&mut self, wait: Duration) -> Value {
        loop {
            if let Some(value) = self.take_event() {
                return value;
            }
            let chunk = timeout(wait, self.response.chunk())
                .await
                .expect("timed out waiting for SSE event")
                .expect("read SSE chunk")
                .expect("SSE stream closed before expected event");
            self.buffer.extend_from_slice(&chunk);
        }
    }

    fn take_event(&mut self) -> Option<Value> {
        let position = self
            .buffer
            .windows(2)
            .position(|window| window == b"\n\n")?;
        let block: Vec<u8> = self.buffer.drain(..position + 2).collect();
        let text = std::str::from_utf8(&block[..position]).expect("SSE block UTF-8");
        let mut id = None;
        let mut data_lines = Vec::new();
        for line in text.lines() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if let Some(value) = line.strip_prefix("id:") {
                id = Some(
                    value
                        .trim()
                        .parse::<i64>()
                        .expect("SSE id line must be an integer"),
                );
            } else if let Some(value) = line.strip_prefix("data:") {
                data_lines.push(value.strip_prefix(' ').unwrap_or(value));
            }
        }
        if data_lines.is_empty() {
            return None;
        }
        let value: Value = serde_json::from_str(&data_lines.join("\n")).expect("SSE JSON data");
        assert_eq!(
            id,
            value["id"].as_i64(),
            "SSE id line must equal the TimelineEvent id"
        );
        Some(value)
    }

    pub async fn next_named_event(&mut self, wait: Duration) -> (String, Value) {
        loop {
            if let Some(pair) = self.take_named_event() {
                return pair;
            }
            let chunk = timeout(wait, self.response.chunk())
                .await
                .expect("timed out waiting for named SSE event")
                .expect("read SSE chunk")
                .expect("SSE stream closed before expected named event");
            self.buffer.extend_from_slice(&chunk);
        }
    }

    fn take_named_event(&mut self) -> Option<(String, Value)> {
        let position = self
            .buffer
            .windows(2)
            .position(|window| window == b"\n\n")?;
        let block: Vec<u8> = self.buffer.drain(..position + 2).collect();
        let text = std::str::from_utf8(&block[..position]).expect("SSE block UTF-8");
        let mut event_name = String::new();
        let mut data_lines = Vec::new();
        for line in text.lines() {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if let Some(value) = line.strip_prefix("event:") {
                event_name = value.strip_prefix(' ').unwrap_or(value).to_owned();
            } else if let Some(value) = line.strip_prefix("data:") {
                data_lines.push(value.strip_prefix(' ').unwrap_or(value));
            }
        }
        if data_lines.is_empty() {
            return None;
        }
        let value: Value = serde_json::from_str(&data_lines.join("\n")).expect("SSE JSON data");
        Some((event_name, value))
    }

    pub async fn wait_for_keepalive(&mut self, wait: Duration) -> String {
        let started = tokio::time::Instant::now();
        loop {
            if let Some(position) = self
                .buffer
                .windows(b": keep-alive".len())
                .position(|window| window == b": keep-alive")
            {
                return String::from_utf8_lossy(&self.buffer[..position + 12]).into_owned();
            }
            let remaining = wait
                .checked_sub(started.elapsed())
                .unwrap_or(Duration::ZERO);
            assert!(!remaining.is_zero(), "timed out waiting for SSE keep-alive");
            let chunk = timeout(remaining, self.response.chunk())
                .await
                .expect("timed out waiting for SSE keep-alive chunk")
                .expect("read SSE keep-alive chunk")
                .expect("SSE stream closed before keep-alive");
            self.buffer.extend_from_slice(&chunk);
        }
    }
}

pub async fn open_sse(
    http: &TestHttp,
    path_and_query: &str,
    last_event_id: Option<i64>,
) -> SseReader {
    let mut request = http.client.get(http.url(path_and_query));
    if let Some(id) = last_event_id {
        request = request.header("Last-Event-ID", id.to_string());
    }
    let response = timeout(Duration::from_secs(3), request.send())
        .await
        .expect("timed out opening SSE response")
        .expect("open SSE response");
    assert_eq!(response.status(), StatusCode::OK, "SSE open must succeed");
    SseReader::new(response)
}

pub async fn create_locked_initiative(http: &TestHttp, repo_path: &str) -> Value {
    let (status, initiative) = http
        .post(
            "/api/initiatives",
            Some(json!({
                "title": "WP-03 HTTP integration",
                "repo_path": repo_path,
                "base_branch": "main",
                "blueprint_markdown": "# Blueprint\nShip WP-03 with real Git integration.",
            })),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "create initiative failed: {initiative}"
    );
    let id = initiative["id"].as_i64().expect("initiative id");
    let (status, locked) = http
        .post(&format!("/api/initiatives/{id}/lock-blueprint"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "lock blueprint failed: {locked}");
    locked
}

pub async fn add_work_package(http: &TestHttp, initiative_id: i64, code: &str) -> Value {
    let (status, packages) = http
        .post(
            &format!("/api/initiatives/{initiative_id}/work-packages"),
            Some(json!({
                "work_packages": [{
                    "code": code,
                    "title": format!("Work package {code}"),
                    "description": "Exercise the HTTP and Git seams",
                    "scope": "agent-hub/src",
                    "non_goals": "WP-04 web board",
                }]
            })),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "create work package failed: {packages}"
    );
    packages[0].clone()
}

pub fn worktree_path(work_package: &Value) -> PathBuf {
    PathBuf::from(
        work_package["worktree_path"]
            .as_str()
            .expect("work package must have a worktree path"),
    )
}

pub async fn claim_and_commit(http: &TestHttp, repo: &GitRepo, work_package: &Value) -> Value {
    let id = work_package["id"].as_i64().expect("work package id");
    let (status, claimed) = http
        .post(&format!("/api/work-packages/{id}/claim"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "claim failed: {claimed}");
    let path = worktree_path(&claimed);
    let filename = format!("{}.txt", work_package["code"].as_str().unwrap_or("work"));
    repo.write_file(&path, &filename, &format!("implementation for {id}\n"));
    repo.commit_all(&path, "implement work package");
    claimed
}

pub async fn submit_for_review(http: &TestHttp, work_package_id: i64) -> Value {
    let (status, submitted) = http
        .post(
            &format!("/api/work-packages/{work_package_id}/submit"),
            Some(json!({ "summary": "ready for architect review" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "submit failed: {submitted}");
    assert_eq!(
        submitted["status"], "IN_REVIEW",
        "real Git gate must pass: {submitted}"
    );
    submitted
}

pub async fn review_approve(http: &TestHttp, work_package_id: i64) -> Value {
    let (status, reviewed) = http
        .post(
            &format!("/api/work-packages/{work_package_id}/review"),
            Some(json!({ "decision": "approve", "comment": "LGTM" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "review failed: {reviewed}");
    reviewed
}
