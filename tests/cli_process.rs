mod support;

use std::process::Stdio;
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use serde_json::{Value, json};
use support::*;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};

fn wait_command(
    base_url: &str,
    work_package_id: i64,
    until: &str,
    timeout_secs: u64,
    extra_args: &[&str],
) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agent-hub"));
    command
        .arg("wait")
        .arg("--url")
        .arg(base_url)
        .arg("--work-package")
        .arg(work_package_id.to_string())
        .arg("--until")
        .arg(until)
        .arg("--timeout-secs")
        .arg(timeout_secs.to_string())
        .args(extra_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

async fn finish_wait(child: Child, budget: Duration) -> std::process::Output {
    timeout(budget, child.wait_with_output())
        .await
        .expect("wait subprocess did not exit within the test budget")
        .expect("collect wait subprocess output")
}

async fn run_cli(args: &[String]) -> std::process::Output {
    timeout(
        Duration::from_secs(15),
        Command::new(env!("CARGO_BIN_EXE_agent-hub"))
            .args(args)
            .output(),
    )
    .await
    .expect("CLI command timed out")
    .expect("run CLI command")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_blocks_then_wakes_on_real_http_state_change() {
    let repo = GitRepo::new();
    let server = ChildServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let package = add_work_package(http, initiative_id, "WAIT-WAKE").await;
    let package_id = package["id"].as_i64().unwrap();
    let claimed = claim_and_commit(http, &repo, &package).await;
    assert_eq!(claimed["status"], "IN_DEV");

    let spawned = Instant::now();
    let mut child = wait_command(
        &http.base,
        package_id,
        "IN_REVIEW,BLOCKED_ON_HUMAN",
        10,
        &[],
    )
    .spawn()
    .expect("spawn agent-hub wait");
    sleep(Duration::from_millis(500)).await;
    assert!(
        child.try_wait().expect("poll wait child").is_none(),
        "wait should block while the package is still IN_DEV"
    );

    let (status, submitted) = http
        .post(
            &format!("/api/work-packages/{package_id}/submit"),
            Some(json!({"summary": "ready for the architect"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{submitted}");
    assert_eq!(submitted["status"], "IN_REVIEW");
    assert_eq!(submitted["outcome"], "passed");

    let output = finish_wait(child, Duration::from_secs(5)).await;
    assert_eq!(
        output.status.code(),
        Some(0),
        "wait stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let summary: Value =
        serde_json::from_slice(&output.stdout).expect("wait must print one compact JSON summary");
    assert_eq!(summary["matched"], "event");
    assert_eq!(summary["status"], "IN_REVIEW");
    assert_eq!(summary["event_type"], "gate_passed");
    assert_eq!(summary["work_package_id"], package_id);
    assert_eq!(summary["initiative_id"], initiative_id);
    assert!(summary["event_id"].as_i64().unwrap() > 0);
    assert!(spawned.elapsed() < Duration::from_secs(9));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_snapshot_hit_returns_immediately_in_json_and_markdown() {
    let repo = GitRepo::new();
    let server = ChildServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();
    let package = add_work_package(http, initiative_id, "WAIT-SNAP").await;
    let package_id = package["id"].as_i64().unwrap();
    let _ = claim_and_commit(http, &repo, &package).await;
    let submitted = submit_for_review(http, package_id).await;
    assert_eq!(submitted["status"], "IN_REVIEW");

    let started = Instant::now();
    let child = wait_command(&http.base, package_id, "IN_REVIEW", 10, &[])
        .spawn()
        .expect("spawn immediate wait");
    let output = finish_wait(child, Duration::from_secs(3)).await;
    assert_eq!(
        output.status.code(),
        Some(0),
        "wait stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    let summary: Value =
        serde_json::from_slice(&output.stdout).expect("immediate wait must print JSON");
    assert_eq!(summary["matched"], "snapshot");
    assert_eq!(summary["status"], "IN_REVIEW");
    assert_eq!(summary["work_package_code"], "WAIT-SNAP");
    assert_eq!(summary["work_package_id"], package_id);
    assert!(summary["latest_event_id"].as_i64().unwrap() > 0);

    let markdown_child = wait_command(
        &http.base,
        package_id,
        "IN_REVIEW",
        10,
        &["--format", "markdown"],
    )
    .spawn()
    .expect("spawn markdown wait");
    let markdown = finish_wait(markdown_child, Duration::from_secs(3)).await;
    assert_eq!(markdown.status.code(), Some(0));
    let text = String::from_utf8(markdown.stdout).expect("markdown stdout UTF-8");
    assert!(text.contains("# Agent Hub wait 唤醒摘要"), "{text}");
    assert!(text.contains("IN_REVIEW"), "{text}");
    assert!(text.contains("命中方式"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_times_out_with_exit_code_124() {
    let repo = GitRepo::new();
    let server = ChildServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let package = add_work_package(http, initiative["id"].as_i64().unwrap(), "WAIT-TIMEOUT").await;
    let package_id = package["id"].as_i64().unwrap();

    let started = Instant::now();
    let child = wait_command(&http.base, package_id, "DONE", 1, &[])
        .spawn()
        .expect("spawn timeout wait");
    let output = finish_wait(child, Duration::from_secs(5)).await;
    assert_eq!(output.status.code(), Some(124));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("timeout"), "{stderr}");
    assert!(stderr.contains("124"), "{stderr}");
    assert!(
        output.stdout.is_empty(),
        "timeout must not print a wake summary"
    );
    assert!(started.elapsed() >= Duration::from_millis(850));
    assert!(started.elapsed() < Duration::from_secs(4));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_accepts_event_type_targets_and_after_id_replay() {
    let repo = GitRepo::new();
    let server = ChildServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let package = add_work_package(http, initiative["id"].as_i64().unwrap(), "WAIT-EVENT").await;
    let package_id = package["id"].as_i64().unwrap();
    let (_, snapshot) = http.get("/api/status").await;
    let cursor = snapshot["latest_event_id"].as_i64().unwrap();
    let (status, claimed) = http
        .post(&format!("/api/work-packages/{package_id}/claim"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    assert_eq!(claimed["status"], "IN_DEV");

    let child = wait_command(
        &http.base,
        package_id,
        "work_package_claimed",
        5,
        &["--after-id", &cursor.to_string()],
    )
    .spawn()
    .expect("spawn event-type wait");
    let output = finish_wait(child, Duration::from_secs(4)).await;
    assert_eq!(
        output.status.code(),
        Some(0),
        "wait stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let summary: Value =
        serde_json::from_slice(&output.stdout).expect("event-type wait must print JSON");
    assert_eq!(summary["matched"], "event");
    assert_eq!(summary["event_type"], "work_package_claimed");
    assert_eq!(summary["status"], "IN_DEV");
    assert_eq!(summary["work_package_id"], package_id);
    assert_eq!(
        summary["event_id"].as_i64().unwrap(),
        cursor + 1,
        "the explicit --after-id cursor must replay the already committed claim event"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_global_pause_exits_125_and_resume_restores_service() {
    let repo = GitRepo::new();
    let server = ChildServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let package = add_work_package(http, initiative["id"].as_i64().unwrap(), "WAIT-PAUSE").await;
    let package_id = package["id"].as_i64().unwrap();

    let mut child = wait_command(&http.base, package_id, "DONE", 10, &[])
        .spawn()
        .expect("spawn pause wait");
    sleep(Duration::from_millis(500)).await;
    assert!(child.try_wait().expect("poll pause wait").is_none());

    let (status, paused) = http.post("/api/control/pause", None).await;
    assert_eq!(status, StatusCode::OK, "{paused}");
    let output = finish_wait(child, Duration::from_secs(4)).await;
    assert_eq!(output.status.code(), Some(125));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("paused"), "{stderr}");
    assert!(stderr.contains("125"), "{stderr}");
    let (status, summary) = http.get("/api/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(summary["globally_paused"], true);

    let (status, resumed) = http.post("/api/control/resume", None).await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    assert_eq!(resumed["globally_paused"], false);
    let (_, summary) = http.get("/api/status").await;
    assert_eq!(summary["globally_paused"], false);
    assert_eq!(summary["initiatives"]["active"], 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_status_pause_resume_cleanup_and_strict_loopback_binding() {
    let repo = GitRepo::new();
    let server = ChildServer::start().await;
    let http = &server.http;
    let repo_path = repo.repo.to_string_lossy().into_owned();
    let initiative = create_locked_initiative(http, &repo_path).await;
    let initiative_id = initiative["id"].as_i64().unwrap();

    let base = http.base.clone();
    let status = run_cli(&["status".into(), "--url".into(), base.clone()]).await;
    assert_eq!(
        status.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let status_json: Value = serde_json::from_slice(&status.stdout).expect("status JSON");
    assert_eq!(status_json["globally_paused"], false);
    assert_eq!(status_json["initiatives"]["total"], 1);

    let pause = run_cli(&["pause".into(), "--url".into(), base.clone()]).await;
    assert_eq!(
        pause.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&pause.stderr)
    );
    let pause_json: Value = serde_json::from_slice(&pause.stdout).expect("pause JSON");
    assert_eq!(pause_json["globally_paused"], true);
    let paused_status = run_cli(&["status".into(), "--url".into(), base.clone()]).await;
    let paused_json: Value = serde_json::from_slice(&paused_status.stdout).expect("status JSON");
    assert_eq!(paused_json["globally_paused"], true);

    let resume = run_cli(&["resume".into(), "--url".into(), base.clone()]).await;
    assert_eq!(
        resume.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&resume.stderr)
    );
    let resume_json: Value = serde_json::from_slice(&resume.stdout).expect("resume JSON");
    assert_eq!(resume_json["globally_paused"], false);
    let resumed_status = run_cli(&["status".into(), "--url".into(), base.clone()]).await;
    let resumed_json: Value = serde_json::from_slice(&resumed_status.stdout).expect("status JSON");
    assert_eq!(resumed_json["globally_paused"], false);

    let cleanup = run_cli(&[
        "cleanup".into(),
        "--url".into(),
        base,
        "--initiative".into(),
        initiative_id.to_string(),
    ])
    .await;
    assert_eq!(
        cleanup.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&cleanup.stderr)
    );
    let cleanup_json: Value = serde_json::from_slice(&cleanup.stdout).expect("cleanup JSON");
    assert_eq!(cleanup_json["initiative_id"], initiative_id);
    assert_eq!(cleanup_json["removed_worktrees"], json!([]));
    assert_eq!(cleanup_json["pruned"], true);

    let temp = tempfile::tempdir().expect("temp dir for rejected host");
    let refused = timeout(
        Duration::from_secs(5),
        Command::new(env!("CARGO_BIN_EXE_agent-hub"))
            .args(["serve", "--host", "0.0.0.0", "--port", "0", "--db"])
            .arg(temp.path().join("hub.sqlite3"))
            .output(),
    )
    .await
    .expect("non-loopback serve should fail promptly")
    .expect("run refused serve");
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("127.0.0.1"), "{stderr}");
}
