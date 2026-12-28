mod support;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use agent_hub::config::{CONFIG_PATH_ENV, ENV_NAMES};
use agent_hub::server::{ServerOptions, SharedGitEngine};
use agent_hub::{HubConfig, LocalGitEngine, server};
use reqwest::StatusCode;
use serde_json::json;
use support::*;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

struct InProcessServer {
    http: TestHttp,
    handle: JoinHandle<()>,
}

impl InProcessServer {
    async fn start(db_path: PathBuf, worktree_root: PathBuf, config: HubConfig) -> Self {
        let git: SharedGitEngine = Arc::new(LocalGitEngine::new(worktree_root));
        let options = ServerOptions {
            event_capacity: 128,
            keep_alive_interval: Duration::from_millis(60),
            hub_config: Some(config),
            ..ServerOptions::default()
        };
        let router = server::app(db_path, git, options).expect("build configured router");
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let address = listener.local_addr().expect("read test listener address");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self {
            http: TestHttp::new(format!("http://127.0.0.1:{}", address.port())),
            handle,
        }
    }
}

impl Drop for InProcessServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_responses_and_status_report_persistent_architect_rotation_hint() {
    let directory = tempfile::tempdir().expect("tempdir");
    let db_path = directory.path().join("hub.sqlite3");
    let worktree_root = directory.path().join("worktrees");
    let config = HubConfig {
        architect_rotate_hint_rounds: 2,
        ..HubConfig::default()
    };
    let server =
        InProcessServer::start(db_path.clone(), worktree_root.clone(), config.clone()).await;
    let http = server.http.clone();

    let (status, initial) = http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK, "{initial}");
    assert_eq!(initial["architect_review_count"], 0);
    assert_eq!(initial["architect_rotate_hint"], false);

    let repo = GitRepo::new();
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(&http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().expect("initiative id");
    let package = add_work_package(&http, initiative_id, "CFG-REVIEW-1").await;
    let package_id = package["id"].as_i64().expect("package id");
    let claimed = claim_and_commit(&http, &repo, &package).await;
    let submitted = submit_for_review(&http, package_id).await;
    assert_eq!(submitted["review_round"], 1);

    let (status, rejected) = http
        .post(
            &format!("/api/work-packages/{package_id}/review"),
            Some(json!({"decision": "reject", "comment": "请补充可核验的回归证据"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{rejected}");
    assert_eq!(rejected["action"], "rejected");
    assert_eq!(rejected["status"], "IN_DEV");
    assert_eq!(rejected["architect_review_count"], 1);
    assert_eq!(rejected["architect_rotate_hint"], false);

    let (status, after_first) = http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK, "{after_first}");
    assert_eq!(after_first["architect_review_count"], 1);
    assert_eq!(after_first["architect_rotate_hint"], false);

    let worktree = worktree_path(&claimed);
    repo.write_file(&worktree, "CFG-REVIEW-1.txt", "second iteration\n");
    repo.commit_all(&worktree, "address review comment");
    let resubmitted = submit_for_review(&http, package_id).await;
    assert_eq!(resubmitted["review_round"], 2);

    let (status, approved) = http
        .post(
            &format!("/api/work-packages/{package_id}/review"),
            Some(json!({"decision": "approve", "comment": "证据齐全，通过"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["action"], "approved");
    assert_eq!(approved["status"], "DONE");
    assert_eq!(approved["architect_review_count"], 2);
    assert_eq!(
        approved["architect_rotate_hint"], true,
        "threshold 2 reached"
    );

    let (status, at_threshold) = http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK, "{at_threshold}");
    assert_eq!(at_threshold["architect_review_count"], 2);
    assert_eq!(at_threshold["architect_rotate_hint"], true);

    // A fresh server over the same database must see the persisted counter.
    drop(server);
    sleep(Duration::from_millis(100)).await;
    let restarted = InProcessServer::start(db_path, worktree_root, config).await;
    let (status, after_restart) = restarted.http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK, "{after_restart}");
    assert_eq!(after_restart["architect_review_count"], 2);
    assert_eq!(after_restart["architect_rotate_hint"], true);
}

struct CliServer {
    http: TestHttp,
    child: Child,
}

impl CliServer {
    async fn stop(mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

impl Drop for CliServer {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

fn clean_command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agent-hub"));
    command.env_remove(CONFIG_PATH_ENV);
    for (env_name, _) in ENV_NAMES {
        command.env_remove(env_name);
    }
    command
}

async fn spawn_cli_server(
    db: &Path,
    worktree_root: &Path,
    extra_args: &[&str],
    envs: &[(&str, &str)],
) -> CliServer {
    let mut command = clean_command();
    command
        .arg("serve")
        .arg("--host")
        .arg("127.0.0.1")
        .arg("--port")
        .arg("0")
        .arg("--db")
        .arg(db)
        .arg("--worktree-root")
        .arg(worktree_root)
        .args(extra_args)
        .envs(envs.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    let mut child = command.spawn().expect("spawn agent-hub serve");
    let stdout = child.stdout.take().expect("piped server stdout");
    let mut lines = BufReader::new(stdout).lines();
    let line = timeout(Duration::from_secs(20), lines.next_line())
        .await
        .expect("configured serve startup timed out")
        .expect("read configured serve startup line")
        .expect("configured serve closed stdout before listening");
    let startup: serde_json::Value =
        serde_json::from_str(&line).expect("startup line must be JSON");
    let base = startup["listening"]
        .as_str()
        .expect("startup line must include listening URL")
        .to_owned();
    drop(lines);
    CliServer {
        http: TestHttp::new(base),
        child,
    }
}

async fn create_initiative_default_concurrency(http: &TestHttp, repo_path: &Path) -> u64 {
    let (status, created) = http
        .post(
            "/api/initiatives",
            Some(json!({
                "title": "threshold wiring fixture",
                "repo_path": repo_path.to_string_lossy(),
                "base_branch": "main",
                "blueprint_markdown": "# threshold wiring fixture\n",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    created["max_concurrency"]
        .as_u64()
        .expect("initiative max_concurrency")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_resolves_thresholds_from_file_env_and_cli_with_documented_precedence() {
    let directory = tempfile::tempdir().expect("tempdir");
    let repo_path = directory.path().join("repo");
    std::fs::create_dir_all(&repo_path).expect("create repo dir");
    let worktree_root = directory.path().join("worktrees");
    let config_path = directory.path().join("hub.toml");
    std::fs::write(
        &config_path,
        "max_concurrency = 5\narchitect_rotate_hint_rounds = 2\n",
    )
    .expect("write config file");
    let config_arg = config_path.to_string_lossy().into_owned();
    let config_env = config_arg.clone();

    // 1. Config file only.
    let db = directory.path().join("file.sqlite3");
    let server = spawn_cli_server(&db, &worktree_root, &["--config", &config_arg], &[]).await;
    assert_eq!(
        create_initiative_default_concurrency(&server.http, &repo_path).await,
        5
    );
    server.stop().await;

    // 2. Environment variable overrides the file.
    let db = directory.path().join("env.sqlite3");
    let server = spawn_cli_server(
        &db,
        &worktree_root,
        &[],
        &[
            ("AGENT_HUB_CONFIG", &config_env),
            ("AGENT_HUB_MAX_CONCURRENCY", "6"),
        ],
    )
    .await;
    assert_eq!(
        create_initiative_default_concurrency(&server.http, &repo_path).await,
        6
    );
    server.stop().await;

    // 3. CLI flag overrides both the environment and the config file.
    let db = directory.path().join("cli.sqlite3");
    let server = spawn_cli_server(
        &db,
        &worktree_root,
        &["--config", &config_arg, "--max-concurrency", "7"],
        &[("AGENT_HUB_MAX_CONCURRENCY", "6")],
    )
    .await;
    assert_eq!(
        create_initiative_default_concurrency(&server.http, &repo_path).await,
        7
    );
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_rejects_zero_or_invalid_configuration_before_startup() {
    let directory = tempfile::tempdir().expect("tempdir");
    let worktree_root = directory.path().join("worktrees");
    let db = directory.path().join("invalid.sqlite3");

    let run = |extra_args: Vec<String>, envs: Vec<(&'static str, &'static str)>| {
        let mut command = clean_command();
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
            .args(extra_args)
            .envs(envs)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        async move {
            timeout(Duration::from_secs(20), command.output())
                .await
                .expect("serve should exit promptly on invalid config")
                .expect("run serve")
        }
    };

    let output = run(Vec::new(), vec![("AGENT_HUB_MAX_REVIEW_ROUNDS", "0")]).await;
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("invalid hub configuration"), "{stderr}");
    assert!(
        stderr.contains("max_review_rounds must be greater than zero"),
        "{stderr}"
    );

    let output = run(vec!["--max-concurrency".into(), "0".into()], Vec::new()).await;
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("invalid hub configuration"), "{stderr}");
    assert!(
        stderr.contains("max_concurrency must be greater than zero"),
        "{stderr}"
    );

    let zero_config = directory.path().join("zero.toml");
    std::fs::write(&zero_config, "stall_timeout_minutes = 0\n").expect("write zero config");
    let output = run(
        vec![
            "--config".into(),
            zero_config.to_string_lossy().into_owned(),
        ],
        Vec::new(),
    )
    .await;
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("invalid hub configuration"), "{stderr}");
    assert!(
        stderr.contains("stall_timeout_minutes must be greater than zero"),
        "{stderr}"
    );

    let missing = directory.path().join("does-not-exist.toml");
    let output = run(
        vec!["--config".into(), missing.to_string_lossy().into_owned()],
        Vec::new(),
    )
    .await;
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("invalid hub configuration"), "{stderr}");
    assert!(stderr.contains("cannot read config file"), "{stderr}");
}

#[test]
fn bridge_escalation_wording_names_the_delivery_seat_and_docs_describe_new_contracts() {
    let tools = include_str!("../dsh-hub-bridge/lib/tools.js");
    assert!(
        !tools.contains("Blueprint-boundary recommendation from the architect seat."),
        "stale hub_escalate wording remains"
    );
    assert!(
        tools.contains("from the delivery seat (lead) submitting the escalation"),
        "hub_escalate architect_advice must describe the calling delivery seat"
    );

    let skill = include_str!("../skills/hub-architect/SKILL.md");
    assert!(
        skill.contains("全局唯一"),
        "skill must explain work_packages.code global uniqueness"
    );
    assert!(skill.contains("architect_review_count") && skill.contains("architect_rotate_hint"));
    assert!(
        skill.contains("409"),
        "skill must mention duplicate-code conflict"
    );

    let spec = include_str!("../docs/SPEC.md");
    assert!(spec.contains("锁蓝图后追加工作包策略"));
    assert!(spec.contains("AGENT_HUB_MAX_CONCURRENCY"));
    assert!(spec.contains("architect_review_count"));
    assert!(spec.contains("全局唯一"));
}
